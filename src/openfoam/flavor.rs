use std::fs;
use std::path::Path;

use crate::config::{Config, ResolvedFlavor};
use crate::openfoam::dict::ControlDictMeta;

/// Detecta automáticamente la rama de OpenFOAM (ESI/OpenCFD vs Foundation 10/11 vs 12+).
pub fn detect_flavor(case_dir: &Path, meta: &ControlDictMeta) -> (ResolvedFlavor, String) {
    if let Ok(ver) = std::env::var("WM_PROJECT_VERSION") {
        let v = ver.trim();
        if (v.starts_with('v') || v.starts_with('V'))
            && v[1..].chars().next().is_some_and(|c| c.is_ascii_digit())
        {
            return (
                ResolvedFlavor::Esi,
                format!("Detectado por WM_PROJECT_VERSION='{}' (ESI/OpenCFD)", v),
            );
        }
        let digits: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(num) = digits.parse::<u32>() {
            if num >= 12 {
                return (
                    ResolvedFlavor::Foundation12,
                    format!("Detectado por WM_PROJECT_VERSION='{}' (Foundation >= 12)", v),
                );
            } else if num > 0 {
                return (
                    ResolvedFlavor::Foundation11,
                    format!("Detectado por WM_PROJECT_VERSION='{}' (Foundation <= 11)", v),
                );
            }
        }
    }

    if meta.application.as_deref() == Some("foamRun") || meta.solver.is_some() {
        return (
            ResolvedFlavor::Foundation12,
            "Detectado por controlDict (`foamRun`/`solver`). Si usas OF11, pasa `--flavor of11`."
                .to_string(),
        );
    }

    let phys_props = case_dir.join("constant").join("physicalProperties");
    let trans_props = case_dir.join("constant").join("transportProperties");
    if phys_props.exists() && !trans_props.exists() {
        return (
            ResolvedFlavor::Foundation11,
            "Detectado por `constant/physicalProperties` (OpenFOAM Foundation)."
                .to_string(),
        );
    }

    (
        ResolvedFlavor::Esi,
        "Por defecto OpenFOAM ESI/OpenCFD (compatible con v2012-v2412+)."
            .to_string(),
    )
}

/// Detecta el campo de fracción volumétrica de agua (`alpha.water`, `alpha.liquid`, `alpha1`, etc.).
pub fn detect_alpha_field(case_dir: &Path) -> Option<String> {
    let candidates_dirs = [
        case_dir.join("0"),
        case_dir.join("0.orig"),
        case_dir.join("processor0").join("0"),
    ];
    let preferred = ["alpha.water", "alpha.liquid", "alpha1", "alpha.water.orig"];

    for dir in &candidates_dirs {
        if !dir.is_dir() {
            continue;
        }
        for name in &preferred {
            if dir.join(name).exists() {
                return Some(name.trim_end_matches(".orig").to_string());
            }
        }
        if let Ok(entries) = fs::read_dir(dir) {
            let mut alphas: Vec<String> = entries
                .flatten()
                .filter_map(|e| {
                    let s = e.file_name().to_string_lossy().to_string();
                    if s.starts_with("alpha.") && !s.ends_with(".orig") {
                        Some(s)
                    } else {
                        None
                    }
                })
                .collect();
            alphas.sort();
            if let Some(first) = alphas.into_iter().next() {
                return Some(first);
            }
        }
    }
    None
}

pub fn sanitize_fn_name(patch: &str) -> String {
    patch
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

pub fn libs_entry(flavor: ResolvedFlavor) -> &'static str {
    match flavor {
        ResolvedFlavor::Esi => "(\"libfieldFunctionObjects.so\")",
        ResolvedFlavor::Foundation11 | ResolvedFlavor::Foundation12 => "(fieldFunctionObjects)",
    }
}

pub fn vol_all_selector(flavor: ResolvedFlavor) -> &'static str {
    match flavor {
        ResolvedFlavor::Esi | ResolvedFlavor::Foundation11 => "regionType      all;",
        ResolvedFlavor::Foundation12 => "select          all;",
    }
}

/// Genera el bloque completo de `functionObjects` listo para inyectar en `functions { ... }`.
pub fn generate_function_objects(cfg: &Config, write_interval: u32) -> String {
    let mut blocks = Vec::new();
    let libs = libs_entry(cfg.flavor);

    for patch in &cfg.inlets {
        blocks.push(render_patch_flow_block(
            &format!("fw_in_{}", sanitize_fn_name(patch)),
            patch,
            libs,
            cfg.alpha_field.as_deref(),
            write_interval,
        ));
    }

    for patch in &cfg.outlets {
        blocks.push(render_patch_flow_block(
            &format!("fw_out_{}", sanitize_fn_name(patch)),
            patch,
            libs,
            cfg.alpha_field.as_deref(),
            write_interval,
        ));
    }

    for patch in &cfg.atmosphere {
        blocks.push(render_patch_flow_block(
            &format!("fw_atm_{}", sanitize_fn_name(patch)),
            patch,
            libs,
            cfg.alpha_field.as_deref(),
            write_interval,
        ));
    }

    if let (Some(vol_fn), Some(alpha)) = (&cfg.vol_water_fn, &cfg.alpha_field) {
        let selector = vol_all_selector(cfg.flavor);
        blocks.push(format!(
            "{name}\n\
             {{\n\
             \x20   type            volFieldValue;\n\
             \x20   libs            {libs};\n\
             \x20   {selector}\n\
             \x20   operation       volIntegrate;\n\
             \x20   fields          ({alpha});\n\
             \x20   writeFields     false;\n\
             \x20   log             false;\n\
             \x20   writeControl    timeStep;\n\
             \x20   writeInterval   {write_interval};\n\
             }}",
            name = vol_fn,
            libs = libs,
            selector = selector,
            alpha = alpha,
            write_interval = write_interval
        ));
    }

    if let Some(co_minmax_fn) = &cfg.courant_fn {
        blocks.push(format!(
            "fw_co_calc\n\
             {{\n\
             \x20   type            CourantNo;\n\
             \x20   libs            {libs};\n\
             \x20   executeControl  timeStep;\n\
             \x20   executeInterval {write_interval};\n\
             \x20   writeControl    none;\n\
             }}\n\n\
             {co_minmax_fn}\n\
             {{\n\
             \x20   type            fieldMinMax;\n\
             \x20   libs            {libs};\n\
             \x20   mode            magnitude;\n\
             \x20   fields          (Co);\n\
             \x20   executeControl  timeStep;\n\
             \x20   executeInterval {write_interval};\n\
             \x20   writeControl    timeStep;\n\
             \x20   writeInterval   {write_interval};\n\
             \x20   log             false;\n\
             }}",
            libs = libs,
            co_minmax_fn = co_minmax_fn,
            write_interval = write_interval
        ));
    }

    blocks.join("\n\n")
}

fn render_patch_flow_block(
    fn_name: &str,
    patch: &str,
    libs: &str,
    alpha_field: Option<&str>,
    write_interval: u32,
) -> String {
    let weight_line = match alpha_field {
        Some(alpha) => format!("\n    weightField     {};", alpha),
        None => String::new(),
    };
    format!(
        "{fn_name}\n\
         {{\n\
         \x20   type            surfaceFieldValue;\n\
         \x20   libs            {libs};\n\
         \x20   regionType      patch;\n\
         \x20   name            {patch};\n\
         \x20   operation       sum;{weight_line}\n\
         \x20   fields          (phi);\n\
         \x20   writeFields     false;\n\
         \x20   log             false;\n\
         \x20   writeControl    timeStep;\n\
         \x20   writeInterval   {write_interval};\n\
         }}",
        fn_name = fn_name,
        libs = libs,
        patch = patch,
        weight_line = weight_line,
        write_interval = write_interval
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ChannelProfile;

    #[test]
    fn generates_esi_and_of12_syntax() {
        let cfg_esi = Config::default_for(
            ChannelProfile::Derivacion,
            ResolvedFlavor::Esi,
            Some("alpha.water".into()),
            vec!["bocatoma".into()],
            vec!["canal-principal".into(), "derivacion".into()],
            vec!["atmosphere".into()],
            true,
        );
        let out_esi = generate_function_objects(&cfg_esi, 1);
        assert!(out_esi.contains("libs            (\"libfieldFunctionObjects.so\");"));
        assert!(out_esi.contains("regionType      all;"));
        assert!(out_esi.contains("weightField     alpha.water;"));
        assert!(out_esi.contains("fw_out_canal_principal"));

        let cfg_12 = Config::default_for(
            ChannelProfile::Canal,
            ResolvedFlavor::Foundation12,
            Some("alpha.water".into()),
            vec!["inlet".into()],
            vec!["outlet".into()],
            vec![],
            false,
        );
        let out_12 = generate_function_objects(&cfg_12, 1);
        assert!(out_12.contains("libs            (fieldFunctionObjects);"));
        assert!(out_12.contains("select          all;"));
        assert!(!out_12.contains("fw_co_calc"));
    }
}
