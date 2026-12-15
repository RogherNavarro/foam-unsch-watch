use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::config::Config;
use crate::openfoam::dict::ControlDictMeta;
use crate::openfoam::flavor::sanitize_fn_name;
use crate::openfoam::log_parser::{discover_log_file, parse_log_tail, LogMetrics};
use crate::openfoam::postproc::{
    read_field_minmax_max, read_latest_probes, read_scalar_series, ProbeSnapshot,
    TimeSeriesSample,
};
use crate::system::SystemHealth;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ChannelState {
    EsperandoDatos,
    Llenando,
    Estabilizando,
    Estacionario,
    Desbordamiento,
    FugaDeMasa,
    Inestable,
}

impl ChannelState {
    pub fn label(self) -> &'static str {
        match self {
            ChannelState::EsperandoDatos => "ESPERANDO DATOS",
            ChannelState::Llenando => "LLENANDO CANAL",
            ChannelState::Estabilizando => "ESTABILIZANDO",
            ChannelState::Estacionario => "ESTACIONARIO (OK)",
            ChannelState::Desbordamiento => "DESBORDAMIENTO",
            ChannelState::FugaDeMasa => "FUGA DE MASA",
            ChannelState::Inestable => "INESTABLE",
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AlertKind {
    Desbordamiento,
    FugaDeMasa,
    CourantAlto,
    DeltaTColapso,
    DesbalanceCritico,
    RamAlta,
    DiscoBajo,
}

#[derive(Clone, Debug)]
pub struct ActiveAlert {
    pub kind: AlertKind,
    pub title: String,
    pub detail: String,
    pub recommend_stop: bool,
}

#[derive(Clone, Debug)]
pub struct PatchFlow {
    pub name: String,
    pub instant_q: Option<f64>,
    pub moving_avg_q: Option<f64>,
    pub share_pct: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct HydraulicSnapshot {
    pub sim_time: Option<f64>,
    pub end_time: Option<f64>,
    pub progress_pct: Option<f64>,
    pub eta_secs: Option<f64>,
    pub delta_t: Option<f64>,
    pub co_max: Option<f64>,
    pub alpha_co_max: Option<f64>,
    pub inlets: Vec<PatchFlow>,
    pub outlets: Vec<PatchFlow>,
    pub atmosphere_q: Option<f64>,
    pub q_in_total: Option<f64>,
    pub q_out_total: Option<f64>,
    pub q_in_ma: Option<f64>,
    pub q_out_ma: Option<f64>,
    pub net_imbalance: Option<f64>,
    pub steady_error_pct: Option<f64>,
    pub dv_dt: Option<f64>,
    pub water_volume: Option<f64>,
    pub mass_residual_pct: Option<f64>,
    pub state: ChannelState,
    pub alerts: Vec<ActiveAlert>,
    pub error_history: Vec<u64>,
    pub co_history: Vec<u64>,
    pub probes: Option<(String, ProbeSnapshot)>,
    pub log_path: Option<PathBuf>,
    pub warnings: Vec<String>,
}

#[derive(Default)]
pub struct WallClockTracker {
    anchor: Option<(f64, Instant)>,
    latest: Option<(f64, Instant)>,
}

impl WallClockTracker {
    pub fn update(&mut self, sim_time: Option<f64>) {
        let Some(t) = sim_time else { return };
        let now = Instant::now();
        match self.anchor {
            None => {
                self.anchor = Some((t, now));
                self.latest = Some((t, now));
            }
            Some((anchor_t, _)) if t < anchor_t - 1e-12 => {
                self.anchor = Some((t, now));
                self.latest = Some((t, now));
            }
            Some(_) => {
                if let Some((last_t, _)) = self.latest {
                    if t > last_t + 1e-12 {
                        self.latest = Some((t, now));
                    }
                }
            }
        }
    }

    pub fn eta_secs(&self, end_time: Option<f64>) -> Option<f64> {
        let end = end_time?;
        let (t0, i0) = self.anchor?;
        let (t1, i1) = self.latest?;
        let dt_sim = t1 - t0;
        let dt_wall = i1.saturating_duration_since(i0).as_secs_f64();
        if dt_sim <= 1e-12 || dt_wall <= 0.1 || t1 >= end {
            return None;
        }
        Some((end - t1) * (dt_wall / dt_sim))
    }
}

#[derive(Default)]
pub struct AlertStreaks {
    pub overflow: usize,
    pub leak: usize,
    pub courant: usize,
    pub delta_t: usize,
    pub critical_imbalance: usize,
}

impl AlertStreaks {
    fn bump(counter: &mut usize, cond: bool) -> usize {
        if cond {
            *counter = counter.saturating_add(1);
        } else {
            *counter = 0;
        }
        *counter
    }
}

pub struct RawCaseInputs {
    pub inlet_series: Vec<(String, Option<Vec<TimeSeriesSample>>)>,
    pub outlet_series: Vec<(String, Option<Vec<TimeSeriesSample>>)>,
    pub atmosphere_series: Vec<(String, Option<Vec<TimeSeriesSample>>)>,
    pub vol_series: Option<Vec<TimeSeriesSample>>,
    pub co_series: Option<Vec<TimeSeriesSample>>,
    pub probes: Option<(String, ProbeSnapshot)>,
    pub log_metrics: Option<LogMetrics>,
    pub meta: ControlDictMeta,
    pub warnings: Vec<String>,
}

pub fn collect_snapshot(
    case_dir: &Path,
    cfg: &Config,
    explicit_log: Option<&Path>,
    meta: ControlDictMeta,
    system: &SystemHealth,
    tracker: &mut WallClockTracker,
    streaks: &mut AlertStreaks,
) -> HydraulicSnapshot {
    let max_pts = cfg.thresholds.moving_avg_window.max(120);
    let mut warnings = Vec::new();

    let inlet_series = cfg
        .inlets
        .iter()
        .map(|p| {
            let fn_name = format!("fw_in_{}", sanitize_fn_name(p));
            (p.clone(), read_scalar_series(case_dir, &fn_name, max_pts))
        })
        .collect();

    let outlet_series = cfg
        .outlets
        .iter()
        .map(|p| {
            let fn_name = format!("fw_out_{}", sanitize_fn_name(p));
            (p.clone(), read_scalar_series(case_dir, &fn_name, max_pts))
        })
        .collect();

    let atmosphere_series = cfg
        .atmosphere
        .iter()
        .map(|p| {
            let fn_name = format!("fw_atm_{}", sanitize_fn_name(p));
            (p.clone(), read_scalar_series(case_dir, &fn_name, max_pts))
        })
        .collect();

    let vol_series = cfg
        .vol_water_fn
        .as_deref()
        .and_then(|fn_name| read_scalar_series(case_dir, fn_name, max_pts));

    let co_series = cfg
        .courant_fn
        .as_deref()
        .and_then(|fn_name| read_field_minmax_max(case_dir, fn_name, max_pts));

    let probes = cfg
        .probes_fn
        .as_deref()
        .and_then(|fn_name| read_latest_probes(case_dir, fn_name));

    let log_path_opt = explicit_log
        .map(PathBuf::from)
        .or_else(|| cfg.log_file.as_ref().map(PathBuf::from));
    let discovered_log = discover_log_file(case_dir, log_path_opt.as_deref());
    let log_metrics = discovered_log.as_deref().and_then(parse_log_tail);

    if log_metrics.is_none() && co_series.is_none() {
        warnings.push(
            "Sin log del solver ni fw_co_minmax: Courant y ETA fino no disponibles.".to_string(),
        );
    }

    let raw = RawCaseInputs {
        inlet_series,
        outlet_series,
        atmosphere_series,
        vol_series,
        co_series,
        probes,
        log_metrics,
        meta,
        warnings,
    };

    evaluate_snapshot(cfg, raw, system, tracker, streaks)
}

/// Motor puro de análisis hidráulico para canales abiertos (compartido entre live, demo y tests).
pub fn evaluate_snapshot(
    cfg: &Config,
    raw: RawCaseInputs,
    system: &SystemHealth,
    tracker: &mut WallClockTracker,
    streaks: &mut AlertStreaks,
) -> HydraulicSnapshot {
    let window = cfg.thresholds.moving_avg_window.max(1);

    // Tiempo de simulación más reciente entre log y postProcessing
    let mut latest_time: Option<f64> = raw.log_metrics.as_ref().and_then(|l| l.time);
    for (_, s_opt) in raw
        .inlet_series
        .iter()
        .chain(raw.outlet_series.iter())
        .chain(raw.atmosphere_series.iter())
    {
        if let Some(last) = s_opt.as_ref().and_then(|v| v.last()) {
            latest_time = Some(latest_time.map_or(last.time, |cur| cur.max(last.time)));
        }
    }
    if let Some(last) = raw.vol_series.as_ref().and_then(|v| v.last()) {
        latest_time = Some(latest_time.map_or(last.time, |cur| cur.max(last.time)));
    }

    tracker.update(latest_time);

    let end_time = raw.meta.end_time;
    let progress_pct = match (latest_time, raw.meta.start_time.or(Some(0.0)), end_time) {
        (Some(t), Some(t0), Some(t_end)) if t_end > t0 => {
            Some((((t - t0) / (t_end - t0)) * 100.0).clamp(0.0, 100.0))
        }
        _ => None,
    };

    // ETA desde log del solver o desde reloj de pared si no hay log
    let eta_from_log = raw.log_metrics.as_ref().and_then(|l| {
        let t1 = l.time?;
        let e1 = l.exec_time?;
        let t0 = l.prev_time?;
        let e0 = l.prev_exec_time?;
        let end = end_time?;
        let dt_sim = t1 - t0;
        let dt_exec = e1 - e0;
        if dt_sim > 1e-12 && dt_exec > 0.0 && t1 < end {
            Some((end - t1) * (dt_exec / dt_sim))
        } else {
            None
        }
    });
    let eta_secs = eta_from_log.or_else(|| tracker.eta_secs(end_time));

    // Convención OpenFOAM: normales apuntan hacia AFUERA -> entrada es -phi, salida es +phi
    let mut inlets = Vec::with_capacity(raw.inlet_series.len());
    let mut q_in_inst_acc = 0.0;
    let mut q_in_ma_acc = 0.0;
    let mut has_inlet_data = false;

    for (name, s_opt) in &raw.inlet_series {
        if let Some(series) = s_opt {
            if !series.is_empty() {
                has_inlet_data = true;
                let inst = -series.last().unwrap().value;
                let ma = -moving_average(series, window);
                q_in_inst_acc += inst;
                q_in_ma_acc += ma;
                inlets.push(PatchFlow {
                    name: name.clone(),
                    instant_q: Some(inst),
                    moving_avg_q: Some(ma),
                    share_pct: None,
                });
                continue;
            }
        }
        inlets.push(PatchFlow {
            name: name.clone(),
            instant_q: None,
            moving_avg_q: None,
            share_pct: None,
        });
    }

    let mut outlets = Vec::with_capacity(raw.outlet_series.len());
    let mut q_out_inst_acc = 0.0;
    let mut q_out_ma_acc = 0.0;
    let mut has_outlet_data = false;

    for (name, s_opt) in &raw.outlet_series {
        if let Some(series) = s_opt {
            if !series.is_empty() {
                has_outlet_data = true;
                let inst = series.last().unwrap().value;
                let ma = moving_average(series, window);
                q_out_inst_acc += inst;
                q_out_ma_acc += ma;
                outlets.push(PatchFlow {
                    name: name.clone(),
                    instant_q: Some(inst),
                    moving_avg_q: Some(ma),
                    share_pct: None,
                });
                continue;
            }
        }
        outlets.push(PatchFlow {
            name: name.clone(),
            instant_q: None,
            moving_avg_q: None,
            share_pct: None,
        });
    }

    let q_in_total = if has_inlet_data { Some(q_in_inst_acc) } else { None };
    let q_out_total = if has_outlet_data { Some(q_out_inst_acc) } else { None };
    let q_in_ma = if has_inlet_data { Some(q_in_ma_acc) } else { None };
    let q_out_ma = if has_outlet_data { Some(q_out_ma_acc) } else { None };

    // Reparto porcentual por ramal de salida (útil en canales de derivación)
    if let Some(total_out) = q_out_ma {
        if total_out.abs() > 1e-9 {
            for out in &mut outlets {
                if let Some(q) = out.moving_avg_q {
                    out.share_pct = Some(((q / total_out) * 100.0).clamp(0.0, 100.0));
                }
            }
        }
    }

    // Desbordamiento en atmosphere: solo flujo saliente positivo (agua saliendo por el techo)
    let mut atm_acc = 0.0;
    let mut has_atm = false;
    for (_, s_opt) in &raw.atmosphere_series {
        if let Some(series) = s_opt {
            if let Some(last) = series.last() {
                has_atm = true;
                atm_acc += last.value.max(0.0);
            }
        }
    }
    let atmosphere_q = if has_atm { Some(atm_acc) } else { None };

    let net_imbalance = match (q_in_ma, q_out_ma) {
        (Some(qi), Some(qo)) => Some(qi - qo),
        _ => None,
    };

    let steady_error_pct = match (q_in_ma, q_out_ma) {
        (Some(qi), Some(qo)) if qi.abs() > 1e-9 => Some(((qi - qo).abs() / qi.abs()) * 100.0),
        _ => None,
    };

    let water_volume = raw
        .vol_series
        .as_ref()
        .and_then(|v| v.last())
        .map(|s| s.value);
    let dv_dt = raw.vol_series.as_ref().and_then(|v| compute_dv_dt(v, window));

    let mass_residual_pct = match (q_in_ma, q_out_ma, dv_dt) {
        (Some(qi), Some(qo), Some(dv)) if qi.abs() > 1e-9 => {
            Some(((qi - qo - dv).abs() / qi.abs()) * 100.0)
        }
        _ => None,
    };

    let co_max = raw
        .log_metrics
        .as_ref()
        .and_then(|l| l.co_max)
        .or_else(|| raw.co_series.as_ref().and_then(|v| v.last()).map(|s| s.value));
    let alpha_co_max = raw.log_metrics.as_ref().and_then(|l| l.alpha_co_max);
    let delta_t = raw
        .log_metrics
        .as_ref()
        .and_then(|l| l.delta_t)
        .or(raw.meta.delta_t);

    // Historiales para Sparklines
    let error_history = build_error_history(&raw.inlet_series, &raw.outlet_series, 60);
    let co_history = if let Some(ref log) = raw.log_metrics {
        if !log.co_history.is_empty() {
            log.co_history
                .iter()
                .map(|c| (c.max(0.0) * 100.0).round() as u64)
                .collect()
        } else {
            co_series_to_u64(raw.co_series.as_deref())
        }
    } else {
        co_series_to_u64(raw.co_series.as_deref())
    };

    // Evaluación de reglas de alerta hidráulica sostenidas
    let t_sim = latest_time.unwrap_or(0.0);
    let need = cfg.thresholds.alert_consecutive.max(1);
    let mut alerts = Vec::new();

    let overflow_cond = atmosphere_q.is_some_and(|q| q > cfg.thresholds.overflow_q_limit);
    if AlertStreaks::bump(&mut streaks.overflow, overflow_cond) >= need {
        alerts.push(ActiveAlert {
            kind: AlertKind::Desbordamiento,
            title: "DESBORDAMIENTO POR ATMOSPHERE".to_string(),
            detail: format!(
                "Sale agua por el borde libre superior: {:.4} m3/s (revisa altura de muros/peralte).",
                atmosphere_q.unwrap_or(0.0)
            ),
            recommend_stop: true,
        });
    }

    let leak_cond = mass_residual_pct.is_some_and(|r| r > cfg.thresholds.mass_leak_pct);
    if AlertStreaks::bump(&mut streaks.leak, leak_cond) >= need {
        alerts.push(ActiveAlert {
            kind: AlertKind::FugaDeMasa,
            title: "FUGA NUMÉRICA / ERROR DE MASA".to_string(),
            detail: format!(
                "|Q_in - Q_out - dV/dt| / Q_in = {:.2}% > {:.1}% (no conserva agua en el dominio).",
                mass_residual_pct.unwrap_or(0.0),
                cfg.thresholds.mass_leak_pct
            ),
            recommend_stop: true,
        });
    }

    let co_cond = co_max.is_some_and(|c| c > cfg.thresholds.co_max_limit)
        || alpha_co_max.is_some_and(|ac| ac > cfg.thresholds.alpha_co_limit);
    if AlertStreaks::bump(&mut streaks.courant, co_cond) >= need {
        alerts.push(ActiveAlert {
            kind: AlertKind::CourantAlto,
            title: "COURANT EXCEDIDO (RIESGO VOF)".to_string(),
            detail: format!(
                "Co_max = {} (lím {:.2}), alphaCo_max = {} (lím {:.2}).",
                fmt_opt(co_max, 3),
                cfg.thresholds.co_max_limit,
                fmt_opt(alpha_co_max, 3),
                cfg.thresholds.alpha_co_limit
            ),
            recommend_stop: true,
        });
    }

    let dt_collapsed = delta_t.is_some_and(|dt| {
        let ratio_drop = raw
            .log_metrics
            .as_ref()
            .and_then(|l| l.initial_delta_t)
            .is_some_and(|init_dt| init_dt > 0.0 && dt < init_dt * 0.01);
        dt < cfg.thresholds.min_delta_t || ratio_drop
    });
    if AlertStreaks::bump(&mut streaks.delta_t, dt_collapsed) >= need {
        alerts.push(ActiveAlert {
            kind: AlertKind::DeltaTColapso,
            title: "COLAPSO DE deltaT".to_string(),
            detail: format!(
                "deltaT cayó a {:.2e} s; la simulación podría volverse inviable o diverger.",
                delta_t.unwrap_or(0.0)
            ),
            recommend_stop: false,
        });
    }

    let crit_imb_cond = t_sim >= cfg.thresholds.min_stabilization_time
        && steady_error_pct.is_some_and(|e| e > cfg.thresholds.critical_error_pct)
        && dv_dt
            .zip(q_in_ma)
            .map_or(true, |(dv, qi)| qi.abs() < 1e-9 || dv.abs() < 0.25 * qi.abs());
    if AlertStreaks::bump(&mut streaks.critical_imbalance, crit_imb_cond) >= need {
        alerts.push(ActiveAlert {
            kind: AlertKind::DesbalanceCritico,
            title: "DESBALANCE CRÍTICO DE CAUDAL".to_string(),
            detail: format!(
                "Error estacionario {:.2}% > {:.1}% tras t = {:.2} s sin llenado significativo.",
                steady_error_pct.unwrap_or(0.0),
                cfg.thresholds.critical_error_pct,
                cfg.thresholds.min_stabilization_time
            ),
            recommend_stop: true,
        });
    }

    if let Some(ram_pct) = system.ram_pct {
        if ram_pct >= cfg.thresholds.ram_alert_pct {
            alerts.push(ActiveAlert {
                kind: AlertKind::RamAlta,
                title: "MEMORIA RAM CRÍTICA".to_string(),
                detail: format!(
                    "Uso de RAM en {:.1}% (riesgo de OOM-killer). Guarda checkpoint con [G].",
                    ram_pct
                ),
                recommend_stop: false,
            });
        }
    }

    if let Some(disk_gb) = system.disk_free_gb {
        if disk_gb < cfg.thresholds.disk_min_gb {
            alerts.push(ActiveAlert {
                kind: AlertKind::DiscoBajo,
                title: "ESPACIO EN DISCO BAJO".to_string(),
                detail: format!("Solo quedan {:.2} GB libres en la partición del caso.", disk_gb),
                recommend_stop: false,
            });
        }
    }

    // Máquina de estados hidráulica
    let state = if latest_time.is_none() || (!has_inlet_data && !has_outlet_data) {
        ChannelState::EsperandoDatos
    } else if alerts.iter().any(|a| a.kind == AlertKind::Desbordamiento) {
        ChannelState::Desbordamiento
    } else if alerts.iter().any(|a| a.kind == AlertKind::FugaDeMasa) {
        ChannelState::FugaDeMasa
    } else if alerts.iter().any(|a| {
        matches!(
            a.kind,
            AlertKind::CourantAlto | AlertKind::DeltaTColapso | AlertKind::DesbalanceCritico
        )
    }) {
        ChannelState::Inestable
    } else if let (Some(qi), Some(qo)) = (q_in_ma, q_out_ma) {
        let filling_by_vol = dv_dt.is_some_and(|dv| qi > 1e-9 && dv > 0.1 * qi);
        if qi > 1e-9 && (qo < 0.85 * qi && (filling_by_vol || t_sim < cfg.thresholds.min_stabilization_time)) {
            ChannelState::Llenando
        } else if steady_error_pct.is_some_and(|e| e <= cfg.thresholds.steady_error_pct)
            && t_sim >= cfg.thresholds.min_stabilization_time
        {
            ChannelState::Estacionario
        } else {
            ChannelState::Estabilizando
        }
    } else {
        ChannelState::Estabilizando
    };

    HydraulicSnapshot {
        sim_time: latest_time,
        end_time,
        progress_pct,
        eta_secs,
        delta_t,
        co_max,
        alpha_co_max,
        inlets,
        outlets,
        atmosphere_q,
        q_in_total,
        q_out_total,
        q_in_ma,
        q_out_ma,
        net_imbalance,
        steady_error_pct,
        dv_dt,
        water_volume,
        mass_residual_pct,
        state,
        alerts,
        error_history,
        co_history,
        probes: raw.probes,
        log_path: raw.log_metrics.map(|l| l.log_path),
        warnings: raw.warnings,
    }
}

fn moving_average(series: &[TimeSeriesSample], window: usize) -> f64 {
    let take_n = window.min(series.len()).max(1);
    let slice = &series[series.len() - take_n..];
    let sum: f64 = slice.iter().map(|s| s.value).sum();
    sum / (slice.len() as f64)
}

fn compute_dv_dt(vol_series: &[TimeSeriesSample], window: usize) -> Option<f64> {
    if vol_series.len() < 2 {
        return None;
    }
    let span = window.min(vol_series.len()).max(2);
    let first = &vol_series[vol_series.len() - span];
    let last = vol_series.last()?;
    let dt = last.time - first.time;
    if dt <= 1e-12 {
        return None;
    }
    Some((last.value - first.value) / dt)
}

fn co_series_to_u64(series: Option<&[TimeSeriesSample]>) -> Vec<u64> {
    match series {
        Some(s) => s
            .iter()
            .rev()
            .take(60)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|x| (x.value.max(0.0) * 100.0).round() as u64)
            .collect(),
        None => Vec::new(),
    }
}

fn build_error_history(
    inlet_series: &[(String, Option<Vec<TimeSeriesSample>>)],
    outlet_series: &[(String, Option<Vec<TimeSeriesSample>>)],
    max_len: usize,
) -> Vec<u64> {
    let min_in = inlet_series
        .iter()
        .filter_map(|(_, s)| s.as_ref().map(|v| v.len()))
        .min()
        .unwrap_or(0);
    let min_out = outlet_series
        .iter()
        .filter_map(|(_, s)| s.as_ref().map(|v| v.len()))
        .min()
        .unwrap_or(0);
    let n = min_in.min(min_out);
    if n == 0 {
        return Vec::new();
    }
    let start = n.saturating_sub(max_len);
    let mut out = Vec::with_capacity(n - start);
    for idx in start..n {
        let mut qi = 0.0;
        for (_, s_opt) in inlet_series {
            if let Some(v) = s_opt {
                let pos = v.len() - n + idx;
                qi += -v[pos].value;
            }
        }
        let mut qo = 0.0;
        for (_, s_opt) in outlet_series {
            if let Some(v) = s_opt {
                let pos = v.len() - n + idx;
                qo += v[pos].value;
            }
        }
        let err_pct = if qi.abs() > 1e-9 {
            ((qi - qo).abs() / qi.abs()) * 100.0
        } else {
            0.0
        };
        out.push((err_pct.min(100.0) * 10.0).round() as u64);
    }
    out
}

fn fmt_opt(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(x) => format!("{:.1$}", x, decimals),
        None => "N/A".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ChannelProfile, ResolvedFlavor};

    fn make_series(vals: &[(f64, f64)]) -> Option<Vec<TimeSeriesSample>> {
        Some(
            vals.iter()
                .map(|&(time, value)| TimeSeriesSample { time, value })
                .collect(),
        )
    }

    #[test]
    fn filling_with_dv_dt_match_is_not_a_leak() {
        let cfg = Config::default_for(
            ChannelProfile::Canal,
            ResolvedFlavor::Esi,
            Some("alpha.water".into()),
            vec!["inlet".into()],
            vec!["outlet".into()],
            vec!["atmosphere".into()],
            false,
        );
        let raw = RawCaseInputs {
            inlet_series: vec![("inlet".into(), make_series(&[(1.0, -10.0), (2.0, -10.0), (3.0, -10.0)]))],
            outlet_series: vec![("outlet".into(), make_series(&[(1.0, 0.0), (2.0, 0.0), (3.0, 0.0)]))],
            atmosphere_series: vec![("atmosphere".into(), make_series(&[(3.0, -0.5)]))],
            vol_series: make_series(&[(1.0, 10.0), (2.0, 20.0), (3.0, 30.0)]),
            co_series: None,
            probes: None,
            log_metrics: None,
            meta: ControlDictMeta {
                end_time: Some(50.0),
                ..Default::default()
            },
            warnings: vec![],
        };
        let mut tracker = WallClockTracker::default();
        let mut streaks = AlertStreaks::default();
        let snap = evaluate_snapshot(&cfg, raw, &SystemHealth::default(), &mut tracker, &mut streaks);
        assert_eq!(snap.state, ChannelState::Llenando);
        assert!(snap.mass_residual_pct.unwrap() < 0.01);
        assert!(snap.alerts.is_empty());
    }

    #[test]
    fn detects_overflow_and_diversion_split() {
        let mut cfg = Config::default_for(
            ChannelProfile::Derivacion,
            ResolvedFlavor::Foundation12,
            Some("alpha.water".into()),
            vec!["inlet".into()],
            vec!["main".into(), "ramal".into()],
            vec!["atmosphere".into()],
            false,
        );
        cfg.thresholds.alert_consecutive = 1;

        let raw = RawCaseInputs {
            inlet_series: vec![("inlet".into(), make_series(&[(10.0, -12.5)]))],
            outlet_series: vec![
                ("main".into(), make_series(&[(10.0, 8.0)])),
                ("ramal".into(), make_series(&[(10.0, 4.5)])),
            ],
            atmosphere_series: vec![("atmosphere".into(), make_series(&[(10.0, 0.25)]))],
            vol_series: make_series(&[(9.0, 100.0), (10.0, 100.0)]),
            co_series: None,
            probes: None,
            log_metrics: None,
            meta: ControlDictMeta::default(),
            warnings: vec![],
        };
        let mut tracker = WallClockTracker::default();
        let mut streaks = AlertStreaks::default();
        let snap = evaluate_snapshot(&cfg, raw, &SystemHealth::default(), &mut tracker, &mut streaks);
        assert_eq!(snap.state, ChannelState::Desbordamiento);
        assert!((snap.outlets[0].share_pct.unwrap() - 64.0).abs() < 0.01);
        assert!((snap.outlets[1].share_pct.unwrap() - 36.0).abs() < 0.01);
    }

    #[test]
    fn detects_mass_leak_when_volume_does_not_account_for_inflow() {
        let mut cfg = Config::default_for(
            ChannelProfile::RapidaPoza,
            ResolvedFlavor::Esi,
            Some("alpha.water".into()),
            vec!["inlet".into()],
            vec!["outlet".into()],
            vec![],
            false,
        );
        cfg.thresholds.alert_consecutive = 1;

        let raw = RawCaseInputs {
            inlet_series: vec![("inlet".into(), make_series(&[(10.0, -10.0), (11.0, -10.0)]))],
            outlet_series: vec![("outlet".into(), make_series(&[(10.0, 0.0), (11.0, 0.0)]))],
            atmosphere_series: vec![],
            vol_series: make_series(&[(10.0, 20.0), (11.0, 25.0)]), // dV/dt = 5 vs Q_in = 10 -> 50% fuga!
            co_series: None,
            probes: None,
            log_metrics: None,
            meta: ControlDictMeta::default(),
            warnings: vec![],
        };
        let mut tracker = WallClockTracker::default();
        let mut streaks = AlertStreaks::default();
        let snap = evaluate_snapshot(&cfg, raw, &SystemHealth::default(), &mut tracker, &mut streaks);
        assert_eq!(snap.state, ChannelState::FugaDeMasa);
    }
}
