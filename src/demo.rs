use std::path::PathBuf;

use crate::cli::{FaultArg, ProfileArg};
use crate::config::{ChannelProfile, Config, ResolvedFlavor};
use crate::hydraulics::{
    evaluate_snapshot, AlertStreaks, HydraulicSnapshot, RawCaseInputs, WallClockTracker,
};
use crate::openfoam::dict::ControlDictMeta;
use crate::openfoam::log_parser::LogMetrics;
use crate::openfoam::postproc::{ProbeSnapshot, TimeSeriesSample};
use crate::system::SystemHealth;

pub struct DemoEngine {
    pub cfg: Config,
    pub meta: ControlDictMeta,
    pub system: SystemHealth,
    fault: FaultArg,
    step: usize,
    sim_time: f64,
    inlet_hist: Vec<TimeSeriesSample>,
    outlet1_hist: Vec<TimeSeriesSample>,
    outlet2_hist: Vec<TimeSeriesSample>,
    atm_hist: Vec<TimeSeriesSample>,
    vol_hist: Vec<TimeSeriesSample>,
    co_hist: Vec<f64>,
    alpha_co_hist: Vec<f64>,
    tracker: WallClockTracker,
    streaks: AlertStreaks,
}

impl DemoEngine {
    pub fn new(profile_arg: ProfileArg, fault: FaultArg) -> Self {
        let profile = ChannelProfile::from_arg(profile_arg);
        let (inlets, outlets) = match profile {
            ChannelProfile::Derivacion => (
                vec!["bocatoma".to_string()],
                vec!["canal_principal".to_string(), "canal_derivacion".to_string()],
            ),
            ChannelProfile::RapidaPoza => (
                vec!["entrada_rapida".to_string()],
                vec!["salida_poza".to_string()],
            ),
            ChannelProfile::Curvo => (
                vec!["inlet_curva".to_string()],
                vec!["outlet_curva".to_string()],
            ),
            ChannelProfile::Canal => (vec!["inlet".to_string()], vec!["outlet".to_string()]),
        };

        let mut cfg = Config::default_for(
            profile,
            ResolvedFlavor::Esi,
            Some("alpha.water".to_string()),
            inlets,
            outlets,
            vec!["atmosphere".to_string()],
            true,
        );
        cfg.thresholds.alert_consecutive = 2;

        let meta = ControlDictMeta {
            application: Some("interFoam".to_string()),
            solver: None,
            start_time: Some(0.0),
            end_time: Some(50.0),
            delta_t: Some(0.004),
            adjust_time_step: Some(true),
            max_co: Some(0.8),
            max_alpha_co: Some(0.45),
            max_delta_t: Some(0.02),
            run_time_modifiable: Some(true),
            stop_at: Some("endTime".to_string()),
        };

        let system = SystemHealth {
            ram_used_gb: Some(9.8),
            ram_total_gb: Some(16.0),
            ram_pct: Some(61.2),
            swap_used_gb: Some(0.2),
            swap_total_gb: Some(4.0),
            disk_free_gb: Some(118.4),
            solver_pids: vec![42100],
            solver_name: Some("interFoam (demo)".to_string()),
            cores: Some(8),
            is_paused: false,
        };

        Self {
            cfg,
            meta,
            system,
            fault,
            step: 0,
            sim_time: 0.0,
            inlet_hist: Vec::new(),
            outlet1_hist: Vec::new(),
            outlet2_hist: Vec::new(),
            atm_hist: Vec::new(),
            vol_hist: Vec::new(),
            co_hist: Vec::new(),
            alpha_co_hist: Vec::new(),
            tracker: WallClockTracker::default(),
            streaks: AlertStreaks::default(),
        }
    }

    pub fn tick(&mut self) -> HydraulicSnapshot {
        self.step += 1;
        self.sim_time = (self.sim_time + 0.5).min(50.0);
        let t = self.sim_time;

        let q_in = 12.50_f64;
        // Curva de llenado en S desde t=0 hasta t~9s
        let fill_frac = if t < 2.0 {
            0.05 * t
        } else if t < 9.0 {
            0.1 + 0.9 * ((t - 2.0) / 7.0)
        } else {
            1.0
        }
        .clamp(0.0, 1.0);

        let pulsation = match self.cfg.profile {
            ChannelProfile::RapidaPoza => 0.18 * (t * 1.4).sin(),
            ChannelProfile::Curvo => 0.08 * (t * 0.9).sin(),
            _ => 0.03 * (t * 0.8).sin(),
        };

        let leak_active = self.fault == FaultArg::Leak && t >= 12.0;
        let overflow_active = self.fault == FaultArg::Overflow && t >= 12.0;
        let courant_active = self.fault == FaultArg::Courant && t >= 12.0;

        let mut q_out_total = q_in * fill_frac + pulsation * fill_frac;
        if leak_active {
            q_out_total *= 0.68;
        }
        q_out_total = q_out_total.max(0.0);

        let q_atm = if overflow_active { 0.42 } else { -0.015 };

        let prev_vol = self.vol_hist.last().map(|s| s.value).unwrap_or(5.0);
        let dv = if leak_active {
            0.0
        } else {
            (q_in - q_out_total) * 0.5
        };
        let new_vol = (prev_vol + dv).max(0.0);

        self.inlet_hist.push(TimeSeriesSample {
            time: t,
            value: -q_in,
        });
        if self.cfg.profile == ChannelProfile::Derivacion {
            let q1 = q_out_total * 0.684;
            let q2 = q_out_total * 0.316;
            self.outlet1_hist
                .push(TimeSeriesSample { time: t, value: q1 });
            self.outlet2_hist
                .push(TimeSeriesSample { time: t, value: q2 });
        } else {
            self.outlet1_hist.push(TimeSeriesSample {
                time: t,
                value: q_out_total,
            });
        }
        self.atm_hist.push(TimeSeriesSample {
            time: t,
            value: q_atm,
        });
        self.vol_hist.push(TimeSeriesSample {
            time: t,
            value: new_vol,
        });

        let co = if courant_active {
            1.42 + 0.08 * (t * 2.0).sin().abs()
        } else {
            0.41 + 0.06 * (t * 1.1).sin().abs()
        };
        let alpha_co = if courant_active { 0.78 } else { 0.24 };
        let dt = if courant_active { 1.2e-5 } else { 0.0038 };

        self.co_hist.push(co);
        self.alpha_co_hist.push(alpha_co);
        if self.co_hist.len() > 60 {
            self.co_hist.remove(0);
            self.alpha_co_hist.remove(0);
        }

        let outlet_series = if self.cfg.profile == ChannelProfile::Derivacion {
            vec![
                (
                    self.cfg.outlets[0].clone(),
                    Some(self.outlet1_hist.clone()),
                ),
                (
                    self.cfg.outlets[1].clone(),
                    Some(self.outlet2_hist.clone()),
                ),
            ]
        } else {
            vec![(
                self.cfg.outlets[0].clone(),
                Some(self.outlet1_hist.clone()),
            )]
        };

        let probes = Some((
            "p_rgh (Pa)".to_string(),
            ProbeSnapshot {
                time: t,
                values: vec![
                    9810.0 * (0.95 + 0.04 * (t * 0.7).sin()),
                    9810.0 * (1.28 + 0.03 * (t * 0.7).cos()),
                ],
            },
        ));

        let log_metrics = Some(LogMetrics {
            log_path: PathBuf::from("log.interFoam (simulado)"),
            time: Some(t),
            delta_t: Some(dt),
            initial_delta_t: Some(0.004),
            co_mean: Some(co * 0.12),
            co_max: Some(co),
            alpha_co_mean: Some(alpha_co * 0.1),
            alpha_co_max: Some(alpha_co),
            exec_time: Some((self.step as f64) * 1.8),
            prev_time: Some((t - 0.5).max(0.0)),
            prev_exec_time: Some(((self.step.saturating_sub(1)) as f64) * 1.8),
            co_history: self.co_hist.clone(),
            alpha_co_history: self.alpha_co_hist.clone(),
        });

        let raw = RawCaseInputs {
            inlet_series: vec![(
                self.cfg.inlets[0].clone(),
                Some(self.inlet_hist.clone()),
            )],
            outlet_series,
            atmosphere_series: vec![(
                self.cfg.atmosphere[0].clone(),
                Some(self.atm_hist.clone()),
            )],
            vol_series: Some(self.vol_hist.clone()),
            co_series: None,
            probes,
            log_metrics,
            meta: self.meta.clone(),
            warnings: vec![],
        };

        evaluate_snapshot(
            &self.cfg,
            raw,
            &self.system,
            &mut self.tracker,
            &mut self.streaks,
        )
    }
}
