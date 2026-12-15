mod actions;
mod cli;
mod config;
mod demo;
mod hydraulics;
mod openfoam;
mod system;
mod ui;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process;

use clap::Parser;

use crate::cli::{Cli, Commands, FlavorArg, ProfileArg};
use crate::config::{scope_guide_text, ChannelProfile, Config, ResolvedFlavor};
use crate::demo::DemoEngine;
use crate::hydraulics::{collect_snapshot, AlertStreaks, HydraulicSnapshot, WallClockTracker};
use crate::openfoam::dict::{
    control_dict_path, inject_function_objects, parse_boundary_patches, parse_control_dict_meta,
    BoundaryPatch,
};
use crate::openfoam::flavor::{detect_alpha_field, detect_flavor, generate_function_objects};
use crate::system::{read_system_health, SystemHealth};

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        None => cmd_watch(cli.case, cli.log, cli.interval),
        Some(Commands::Watch {
            case,
            log,
            interval,
        }) => cmd_watch(case, log, interval),
        Some(Commands::Init {
            case,
            flavor,
            profile,
            no_courant_fo,
            non_interactive,
            inlets,
            outlets,
            atmosphere,
        }) => cmd_init(
            case,
            flavor,
            profile,
            no_courant_fo,
            non_interactive,
            inlets,
            outlets,
            atmosphere,
        ),
        Some(Commands::Status { case, log, json }) => cmd_status(case, log, json),
        Some(Commands::Info) => {
            println!("{}", scope_guide_text());
            Ok(())
        }
        Some(Commands::Demo { profile, fault }) => {
            let engine = DemoEngine::new(profile, fault);
            ui::run_demo(engine).map_err(|e| format!("Error en TUI demo: {}", e))
        }
    };

    if let Err(err) = result {
        eprintln!("Error: {}", err);
        process::exit(1);
    }
}

fn cmd_watch(case_dir: PathBuf, log: Option<PathBuf>, interval: u64) -> Result<(), String> {
    let cfg = Config::load(&case_dir)?;
    ui::run_live(case_dir, log, cfg, interval).map_err(|e| format!("Error en TUI: {}", e))
}

#[allow(clippy::too_many_arguments)]
fn cmd_init(
    case_dir: PathBuf,
    flavor_arg: FlavorArg,
    profile_arg: Option<ProfileArg>,
    no_courant_fo: bool,
    non_interactive: bool,
    cli_inlets: Vec<String>,
    cli_outlets: Vec<String>,
    cli_atm: Vec<String>,
) -> Result<(), String> {
    println!("=================================================================");
    println!("FOAM-UNSCH-WATCH INIT — Configurador para Canales Abiertos en OpenFOAM");
    println!("Ámbito recomendado: canales rectos/curvos, rápidas, pozas disipadoras");
    println!("y canales de derivación (balance Q_entra = Q_sale a superficie libre).");
    println!("NO usar en tuberías a presión o roturas de presa sin flujo continuo.");
    println!("=================================================================\n");

    let cd_path = control_dict_path(&case_dir);
    if !cd_path.exists() {
        return Err(format!(
            "No se encontró '{}'. Ejecuta `foam-unsch-watch init` en la raíz de un caso OpenFOAM.",
            cd_path.display()
        ));
    }

    let meta = parse_control_dict_meta(&case_dir)?;
    let patches = parse_boundary_patches(&case_dir)?;
    let (auto_flavor, flavor_reason) = detect_flavor(&case_dir, &meta);

    let resolved_flavor = match flavor_arg {
        FlavorArg::Auto => auto_flavor,
        FlavorArg::Esi => ResolvedFlavor::Esi,
        FlavorArg::Of11 => ResolvedFlavor::Foundation11,
        FlavorArg::Of12 => ResolvedFlavor::Foundation12,
    };

    let alpha_field = detect_alpha_field(&case_dir);

    println!("Rama OpenFOAM: {} ({})", resolved_flavor.label(), flavor_reason);
    println!(
        "Solver:        {}",
        meta.solver
            .as_deref()
            .or(meta.application.as_deref())
            .unwrap_or("No especificado")
    );
    println!(
        "Campo VOF:     {}",
        alpha_field
            .as_deref()
            .unwrap_or("Ninguno detectado (se medirá phi total)")
    );
    println!("\nParches detectados en polyMesh/boundary:");
    for (idx, p) in patches.iter().enumerate() {
        println!(
            "  [{}] {:<20} (tipo: {}, caras: {})",
            idx + 1,
            p.name,
            p.patch_type,
            p.n_faces
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".into())
        );
    }

    let (auto_in, auto_out, auto_atm) = guess_patches(&patches);

    let profile = if let Some(p) = profile_arg {
        ChannelProfile::from_arg(p)
    } else if non_interactive {
        if auto_out.len() > 1 {
            ChannelProfile::Derivacion
        } else {
            ChannelProfile::Canal
        }
    } else {
        prompt_profile()?
    };

    let (inlets, outlets, atmosphere) = if non_interactive
        || !cli_inlets.is_empty()
        || !cli_outlets.is_empty()
        || !cli_atm.is_empty()
    {
        (
            if cli_inlets.is_empty() {
                auto_in
            } else {
                cli_inlets
            },
            if cli_outlets.is_empty() {
                auto_out
            } else {
                cli_outlets
            },
            if cli_atm.is_empty() {
                auto_atm
            } else {
                cli_atm
            },
        )
    } else {
        let i = prompt_patch_list(
            "\nParches de ENTRADA (inlet)",
            &patches,
            &auto_in,
        )?;
        let o = prompt_patch_list(
            "Parches de SALIDA (outlet; separa varios con coma si es derivación)",
            &patches,
            &auto_out,
        )?;
        let a = prompt_patch_list(
            "Parches ATMOSFÉRICOS / techo abierto (deja vacío con '-' si no hay)",
            &patches,
            &auto_atm,
        )?;
        (i, o, a)
    };

    if inlets.is_empty() || outlets.is_empty() {
        return Err(
            "Se requiere al menos un parche de entrada y uno de salida (pasa --inlet y --outlet o selecciónalos en el asistente)."
                .to_string(),
        );
    }

    let cfg = Config::default_for(
        profile,
        resolved_flavor,
        alpha_field,
        inlets,
        outlets,
        atmosphere,
        !no_courant_fo,
    );

    let cfg_path = cfg.save(&case_dir)?;
    let fo_block = generate_function_objects(&cfg, 1);
    let backup_path = inject_function_objects(&cd_path, &fo_block)?;

    println!("\nListo:");
    println!("  • Configuración guardada: {}", cfg_path.display());
    println!("  • Respaldo original:      {}", backup_path.display());
    println!("  • Sensores inyectados en: {}", cd_path.display());
    println!("\nEjecuta tu solver (idealmente guardando el log, ej: `interFoam | tee log.interFoam`)");
    println!("y abre el tablero con: `foam-unsch-watch -C {}`", case_dir.display());
    Ok(())
}

fn cmd_status(case_dir: PathBuf, log: Option<PathBuf>, json: bool) -> Result<(), String> {
    let cfg = Config::load(&case_dir)?;
    let meta = parse_control_dict_meta(&case_dir).unwrap_or_default();
    let system = read_system_health(&case_dir);
    let mut tracker = WallClockTracker::default();
    let mut streaks = AlertStreaks::default();
    let snap = collect_snapshot(
        &case_dir,
        &cfg,
        log.as_deref(),
        meta,
        &system,
        &mut tracker,
        &mut streaks,
    );

    if json {
        println!("{}", format_status_json(&cfg, &snap, &system));
    } else {
        println!("Caso: {} | Perfil: {} | Rama: {}", case_dir.display(), cfg.profile.label(), cfg.flavor.label());
        println!("Estado: {} | t = {} / {} s", snap.state.label(), opt_num(snap.sim_time, 4), opt_num(snap.end_time, 2));
        println!("Q_in (m. móvil): {} m3/s | Q_out (m. móvil): {} m3/s | Error estac.: {}%", opt_num(snap.q_in_ma, 4), opt_num(snap.q_out_ma, 4), opt_num(snap.steady_error_pct, 2));
        println!("dV/dt: {} m3/s | Residuo masa: {}% | Atmosphere: {} m3/s", opt_num(snap.dv_dt, 4), opt_num(snap.mass_residual_pct, 2), opt_num(snap.atmosphere_q, 5));
        println!("Co_max: {} | alphaCo_max: {} | RAM: {}%", opt_num(snap.co_max, 3), opt_num(snap.alpha_co_max, 3), opt_num(system.ram_pct, 1));
    }
    Ok(())
}

fn guess_patches(patches: &[BoundaryPatch]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut inlets = Vec::new();
    let mut outlets = Vec::new();
    let mut atm = Vec::new();

    for p in patches {
        let lower = p.name.to_ascii_lowercase();
        if p.patch_type == "wall" || p.patch_type == "empty" || p.patch_type == "symmetryPlane" {
            continue;
        }
        if lower.contains("inlet")
            || lower.contains("entrada")
            || lower.contains("upstream")
            || lower.contains("bocatoma")
            || lower.contains("aguas_arriba")
        {
            inlets.push(p.name.clone());
        } else if lower.contains("outlet")
            || lower.contains("salida")
            || lower.contains("downstream")
            || lower.contains("descarga")
            || lower.contains("deriv")
            || lower.contains("aguas_abajo")
        {
            outlets.push(p.name.clone());
        } else if lower.contains("atmosphere")
            || lower.contains("top")
            || lower.contains("techo")
            || lower.contains("aire")
            || lower == "air"
        {
            atm.push(p.name.clone());
        }
    }
    (inlets, outlets, atm)
}

fn prompt_profile() -> Result<ChannelProfile, String> {
    println!("\nSelecciona el perfil hidráulico de tu canal:");
    println!("  1) Canal recto / prismático");
    println!("  2) Canal curvo (peralte)");
    println!("  3) Rápida + poza disipadora (suaviza resalto hidráulico)");
    println!("  4) Canal de derivación (múltiples salidas con % de reparto)");
    print!("Opción [1-4, por defecto 1]: ");
    io::stdout().flush().map_err(|e| e.to_string())?;

    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(match line.trim() {
        "2" => ChannelProfile::Curvo,
        "3" => ChannelProfile::RapidaPoza,
        "4" => ChannelProfile::Derivacion,
        _ => ChannelProfile::Canal,
    })
}

fn prompt_patch_list(
    prompt: &str,
    patches: &[BoundaryPatch],
    defaults: &[String],
) -> Result<Vec<String>, String> {
    let def_str = if defaults.is_empty() {
        "-".to_string()
    } else {
        defaults.join(", ")
    };
    print!("{} [por defecto: {}]: ", prompt, def_str);
    io::stdout().flush().map_err(|e| e.to_string())?;

    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(defaults.to_vec());
    }
    if trimmed == "-" || trimmed.eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }

    let mut chosen = Vec::new();
    for tok in trimmed.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if let Ok(idx) = tok.parse::<usize>() {
            if idx >= 1 && idx <= patches.len() {
                chosen.push(patches[idx - 1].name.clone());
                continue;
            }
        }
        chosen.push(tok.to_string());
    }
    Ok(chosen)
}

fn opt_num(v: Option<f64>, dec: usize) -> String {
    match v {
        Some(x) => format!("{:.1$}", x, dec),
        None => "N/A".to_string(),
    }
}

fn json_opt_f64(v: Option<f64>) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.6}", x),
        _ => "null".to_string(),
    }
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn format_status_json(cfg: &Config, snap: &HydraulicSnapshot, sys: &SystemHealth) -> String {
    let outlets_json = snap
        .outlets
        .iter()
        .map(|o| {
            format!(
                "{{\"name\":\"{}\",\"q_ma\":{},\"share_pct\":{}}}",
                json_escape(&o.name),
                json_opt_f64(o.moving_avg_q),
                json_opt_f64(o.share_pct)
            )
        })
        .collect::<Vec<_>>()
        .join(",");

    let alerts_json = snap
        .alerts
        .iter()
        .map(|a| {
            format!(
                "{{\"title\":\"{}\",\"detail\":\"{}\",\"recommend_stop\":{}}}",
                json_escape(&a.title),
                json_escape(&a.detail),
                a.recommend_stop
            )
        })
        .collect::<Vec<_>>()
        .join(",");

    let log_str = snap
        .log_path
        .as_deref()
        .map(|p| format!("\"{}\"", json_escape(&p.display().to_string())))
        .unwrap_or_else(|| "null".to_string());

    format!(
        "{{\"profile\":\"{}\",\"flavor\":\"{}\",\"state\":\"{}\",\"sim_time\":{},\"end_time\":{},\"delta_t\":{},\"co_max\":{},\"alpha_co_max\":{},\"q_in_ma\":{},\"q_out_ma\":{},\"steady_error_pct\":{},\"dv_dt\":{},\"mass_residual_pct\":{},\"atmosphere_q\":{},\"ram_pct\":{},\"disk_free_gb\":{},\"log_path\":{},\"outlets\":[{}],\"alerts\":[{}]}}",
        json_escape(cfg.profile.short_badge()),
        json_escape(cfg.flavor.short_label()),
        json_escape(snap.state.label()),
        json_opt_f64(snap.sim_time),
        json_opt_f64(snap.end_time),
        json_opt_f64(snap.delta_t),
        json_opt_f64(snap.co_max),
        json_opt_f64(snap.alpha_co_max),
        json_opt_f64(snap.q_in_ma),
        json_opt_f64(snap.q_out_ma),
        json_opt_f64(snap.steady_error_pct),
        json_opt_f64(snap.dv_dt),
        json_opt_f64(snap.mass_residual_pct),
        json_opt_f64(snap.atmosphere_q),
        json_opt_f64(sys.ram_pct),
        json_opt_f64(sys.disk_free_gb),
        log_str,
        outlets_json,
        alerts_json
    )
}
