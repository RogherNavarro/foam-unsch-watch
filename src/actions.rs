use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::hydraulics::HydraulicSnapshot;
use crate::openfoam::dict::{control_dict_path, set_top_level_entry, ControlDictMeta};
use crate::system::send_signal;

/// Detiene limpiamente el solver guardando el paso actual (`stopAt writeNow;`).
pub fn stop_clean_write_now(case_dir: &Path) -> Result<String, String> {
    let cd = control_dict_path(case_dir);
    set_top_level_entry(&cd, "runTimeModifiable", "true")?;
    set_top_level_entry(&cd, "stopAt", "writeNow")?;
    Ok("Escrito `stopAt writeNow;` de forma atómica en system/controlDict.".to_string())
}

/// Ajusta dinámicamente maxCo/maxAlphaCo (si adjustTimeStep yes) o deltaT en system/controlDict.
pub fn adjust_time_controls(
    case_dir: &Path,
    meta: &ControlDictMeta,
    factor: f64,
) -> Result<String, String> {
    let cd = control_dict_path(case_dir);
    set_top_level_entry(&cd, "runTimeModifiable", "true")?;

    if meta.adjust_time_step == Some(true) {
        let mut msg_parts = Vec::new();
        let new_co = (meta.max_co.unwrap_or(1.0) * factor).clamp(0.05, 5.0);
        set_top_level_entry(&cd, "maxCo", &format!("{:.3}", new_co))?;
        msg_parts.push(format!("maxCo={:.3}", new_co));

        if let Some(mac) = meta.max_alpha_co {
            let new_mac = (mac * factor).clamp(0.05, 2.0);
            set_top_level_entry(&cd, "maxAlphaCo", &format!("{:.3}", new_mac))?;
            msg_parts.push(format!("maxAlphaCo={:.3}", new_mac));
        }

        Ok(format!(
            "Ajustado en caliente (adjustTimeStep activo): {}.",
            msg_parts.join(", ")
        ))
    } else {
        let cur_dt = meta.delta_t.unwrap_or(0.001);
        let new_dt = (cur_dt * factor).clamp(1e-8, 10.0);
        set_top_level_entry(&cd, "deltaT", &format!("{:.6e}", new_dt))?;
        Ok(format!("Ajustado deltaT = {:.6e} s en controlDict.", new_dt))
    }
}

/// Pausa o reanuda el proceso local del solver con SIGSTOP / SIGCONT (Linux/Unix).
pub fn toggle_pause(pids: &[i32], currently_paused: bool) -> Result<(bool, String), String> {
    #[cfg(unix)]
    {
        let (sig, next_state, verb) = if currently_paused {
            (libc::SIGCONT, false, "Reanudado (SIGCONT)")
        } else {
            (libc::SIGSTOP, true, "Pausado (SIGSTOP)")
        };
        let n = send_signal(pids, sig)?;
        Ok((next_state, format!("{} en {} proceso(s) del solver.", verb, n)))
    }
    #[cfg(not(unix))]
    {
        let _ = (pids, currently_paused);
        let _ = send_signal(&[], 0);
        Err("Pausar/reanudar por señal POSIX solo está soportado en Linux/Unix.".to_string())
    }
}

/// Envía SIGUSR1 para intentar volcar checkpoint sin detener la simulación.
pub fn trigger_checkpoint_sigusr1(pids: &[i32]) -> Result<String, String> {
    #[cfg(unix)]
    {
        let n = send_signal(pids, libc::SIGUSR1)?;
        Ok(format!(
            "Enviado SIGUSR1 a {} proceso(s). Requiere `writeNowSignal 10;` en OptimisationSwitches para guardar sin salir.",
            n
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = pids;
        let _ = send_signal(&[], 0);
        Err("SIGUSR1 solo está disponible en Linux/Unix.".to_string())
    }
}

/// Exporta un resumen de ingeniería hidráulica del estado actual en `foam-unsch-watch-report.txt`.
pub fn export_report(
    case_dir: &Path,
    cfg: &Config,
    snap: &HydraulicSnapshot,
) -> Result<PathBuf, String> {
    let report_path = case_dir.join("foam-unsch-watch-report.txt");
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut out = String::new();
    out.push_str("=================================================================\n");
    out.push_str("FOAM-UNSCH-WATCH — REPORTE HIDRÁULICO DE CANAL ABIERTO\n");
    out.push_str("=================================================================\n");
    out.push_str(&format!("Epoch UTC (s):        {}\n", ts));
    out.push_str(&format!("Perfil hidráulico:    {}\n", cfg.profile.label()));
    out.push_str(&format!("Rama OpenFOAM:        {}\n", cfg.flavor.label()));
    out.push_str(&format!("Estado del canal:     {}\n", snap.state.label()));
    out.push_str(&format!(
        "Tiempo simulación:    {} / {} s\n",
        fmt_opt(snap.sim_time, 4),
        fmt_opt(snap.end_time, 2)
    ));
    out.push_str(&format!("deltaT actual:        {} s\n", fmt_opt_sci(snap.delta_t)));
    out.push_str(&format!(
        "Courant max / alpha:  {} / {}\n\n",
        fmt_opt(snap.co_max, 3),
        fmt_opt(snap.alpha_co_max, 3)
    ));

    out.push_str("CAUDALES EN ENTRADAS (m3/s):\n");
    for p in &snap.inlets {
        out.push_str(&format!(
            "  + {:<20} inst={}  media_movil={}\n",
            p.name,
            fmt_opt(p.instant_q, 4),
            fmt_opt(p.moving_avg_q, 4)
        ));
    }

    out.push_str("\nCAUDALES EN SALIDAS (m3/s):\n");
    for p in &snap.outlets {
        let share = p
            .share_pct
            .map(|s| format!(" ({:.1}%)", s))
            .unwrap_or_default();
        out.push_str(&format!(
            "  - {:<20} inst={}  media_movil={}{}\n",
            p.name,
            fmt_opt(p.instant_q, 4),
            fmt_opt(p.moving_avg_q, 4),
            share
        ));
    }

    out.push_str(&format!(
        "\nDesbordamiento (atmosphere): {} m3/s\n",
        fmt_opt(snap.atmosphere_q, 5)
    ));
    out.push_str(&format!(
        "Desbalance neto (m. móvil):  {} m3/s  (Error estacionario: {}%)\n",
        fmt_opt(snap.net_imbalance, 4),
        fmt_opt(snap.steady_error_pct, 2)
    ));
    out.push_str(&format!(
        "Volumen agua / dV_dt:        {} m3  /  {} m3/s  (Residuo masa: {}%)\n",
        fmt_opt(snap.water_volume, 3),
        fmt_opt(snap.dv_dt, 4),
        fmt_opt(snap.mass_residual_pct, 2)
    ));

    if !snap.alerts.is_empty() {
        out.push_str("\nALERTAS ACTIVAS:\n");
        for a in &snap.alerts {
            out.push_str(&format!("  [!] {}: {}\n", a.title, a.detail));
        }
    }

    fs::write(&report_path, out)
        .map_err(|e| format!("No se pudo escribir '{}': {}", report_path.display(), e))?;
    Ok(report_path)
}

fn fmt_opt(v: Option<f64>, dec: usize) -> String {
    match v {
        Some(x) => format!("{:.1$}", x, dec),
        None => "N/A".to_string(),
    }
}

fn fmt_opt_sci(v: Option<f64>) -> String {
    match v {
        Some(x) => format!("{:.3e}", x),
        None => "N/A".to_string(),
    }
}
