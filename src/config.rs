use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cli::ProfileArg;

pub const CONFIG_FILE_NAME: &str = ".foam-unsch-watch.toml";

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelProfile {
    Canal,
    Curvo,
    RapidaPoza,
    Derivacion,
}

impl ChannelProfile {
    pub fn label(self) -> &'static str {
        match self {
            ChannelProfile::Canal => "Canal Recto / Prismático",
            ChannelProfile::Curvo => "Canal Curvo (Peralte)",
            ChannelProfile::RapidaPoza => "Rápida + Poza Disipadora",
            ChannelProfile::Derivacion => "Canal de Derivación",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            ChannelProfile::Canal => "CANAL",
            ChannelProfile::Curvo => "CURVO",
            ChannelProfile::RapidaPoza => "RÁPIDA+POZA",
            ChannelProfile::Derivacion => "DERIVACIÓN",
        }
    }

    pub fn from_arg(arg: ProfileArg) -> Self {
        match arg {
            ProfileArg::Canal => ChannelProfile::Canal,
            ProfileArg::Curvo => ChannelProfile::Curvo,
            ProfileArg::RapidaPoza => ChannelProfile::RapidaPoza,
            ProfileArg::Derivacion => ChannelProfile::Derivacion,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolvedFlavor {
    Esi,
    Foundation11,
    Foundation12,
}

impl ResolvedFlavor {
    pub fn label(self) -> &'static str {
        match self {
            ResolvedFlavor::Esi => "OpenFOAM ESI/OpenCFD",
            ResolvedFlavor::Foundation11 => "OpenFOAM Foundation <=11",
            ResolvedFlavor::Foundation12 => "OpenFOAM Foundation 12+",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            ResolvedFlavor::Esi => "ESI",
            ResolvedFlavor::Foundation11 => "OF11",
            ResolvedFlavor::Foundation12 => "OF12+",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    /// Error porcentual estacionario aceptable |Q_in - Q_out| / Q_in (%).
    pub steady_error_pct: f64,
    /// Error porcentual crítico que dispara alerta roja (%).
    pub critical_error_pct: f64,
    /// Residuo porcentual de masa |Q_in - Q_out - dV/dt| / Q_in (%) considerado fuga numérica.
    pub mass_leak_pct: f64,
    /// Límite de número de Courant global máximo.
    pub co_max_limit: f64,
    /// Límite de número de Courant de interfaz agua-aire (VOF).
    pub alpha_co_limit: f64,
    /// Caudal mínimo saliente por atmosphere (m3/s) para alertar desbordamiento.
    pub overflow_q_limit: f64,
    /// Tiempo de simulación mínimo antes de evaluar desbalance estacionario (s).
    pub min_stabilization_time: f64,
    /// Ventana de media móvil (en muestras) para suavizar pulsaciones (resalto hidráulico).
    pub moving_avg_window: usize,
    /// Número de muestras/ciclos sostenidos para confirmar alerta.
    pub alert_consecutive: usize,
    /// Porcentaje de RAM del sistema para alerta preventiva.
    pub ram_alert_pct: f64,
    /// Espacio libre mínimo en disco (GB).
    pub disk_min_gb: f64,
    /// Paso de tiempo mínimo antes de alertar colapso de deltaT (s).
    pub min_delta_t: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            steady_error_pct: 2.0,
            critical_error_pct: 15.0,
            mass_leak_pct: 5.0,
            co_max_limit: 1.0,
            alpha_co_limit: 0.5,
            overflow_q_limit: 1e-5,
            min_stabilization_time: 5.0,
            moving_avg_window: 15,
            alert_consecutive: 3,
            ram_alert_pct: 85.0,
            disk_min_gb: 2.0,
            min_delta_t: 1e-7,
        }
    }
}

impl Thresholds {
    pub fn for_profile(profile: ChannelProfile) -> Self {
        let mut t = Self::default();
        if profile == ChannelProfile::RapidaPoza {
            // En rápidas y pozas disipadoras el resalto hidráulico pulsa de forma natural.
            t.steady_error_pct = 3.0;
            t.co_max_limit = 0.8;
            t.moving_avg_window = 25;
        }
        t
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub profile: ChannelProfile,
    pub flavor: ResolvedFlavor,
    pub alpha_field: Option<String>,
    pub inlets: Vec<String>,
    pub outlets: Vec<String>,
    pub atmosphere: Vec<String>,
    pub probes_fn: Option<String>,
    pub courant_fn: Option<String>,
    pub vol_water_fn: Option<String>,
    pub log_file: Option<String>,
    #[serde(default)]
    pub thresholds: Thresholds,
}

impl Config {
    pub fn default_for(
        profile: ChannelProfile,
        flavor: ResolvedFlavor,
        alpha_field: Option<String>,
        inlets: Vec<String>,
        outlets: Vec<String>,
        atmosphere: Vec<String>,
        include_courant_fo: bool,
    ) -> Self {
        let vol_water_fn = alpha_field.as_ref().map(|_| "fw_vol_water".to_string());
        let courant_fn = if include_courant_fo {
            Some("fw_co_minmax".to_string())
        } else {
            None
        };

        Self {
            profile,
            flavor,
            alpha_field,
            inlets,
            outlets,
            atmosphere,
            probes_fn: None,
            courant_fn,
            vol_water_fn,
            log_file: None,
            thresholds: Thresholds::for_profile(profile),
        }
    }

    pub fn config_path(case_dir: &Path) -> PathBuf {
        case_dir.join(CONFIG_FILE_NAME)
    }

    pub fn load(case_dir: &Path) -> Result<Self, String> {
        let path = Self::config_path(case_dir);
        let raw = fs::read_to_string(&path).map_err(|e| {
            format!(
                "No se pudo leer '{}': {}. Ejecuta `foam-unsch-watch init` dentro del caso primero.",
                path.display(),
                e
            )
        })?;
        toml::from_str::<Config>(&raw)
            .map_err(|e| format!("Error de sintaxis en '{}': {}", path.display(), e))
    }

    pub fn save(&self, case_dir: &Path) -> Result<PathBuf, String> {
        let path = Self::config_path(case_dir);
        let serialized = toml::to_string_pretty(self)
            .map_err(|e| format!("No se pudo serializar la configuración: {}", e))?;
        fs::write(&path, serialized)
            .map_err(|e| format!("No se pudo escribir '{}': {}", path.display(), e))?;
        Ok(path)
    }
}

pub fn scope_guide_text() -> &'static str {
    r#"FOAM-UNSCH-WATCH — GUÍA DE USO PARA INGENIERÍA HIDRÁULICA EN CANALES ABIERTOS

[DÓNDE SÍ USAR ESTE MONITOR]
  1. Canales rectos, prismáticos y transiciones a superficie libre (interFoam / incompressibleVoF).
  2. Canales curvos: seguimiento de balance de masa + detección temprana de desbordamiento
     por peralte en el parche superior 'atmosphere' y tirantes con probes.
  3. Rápidas y pozas disipadoras: media móvil para filtrar pulsaciones del resalto hidráulico,
     vigilancia de Interface Courant (alphaCo) y colapso de deltaT.
  4. Canales de derivación / partidores: balance multi-salida (sum Q_in = sum Q_out) y reparto %
     en tiempo real por cada ramal de descarga.

[DÓNDE NO USAR (USAR MONITORES GENÉRICOS EN SU LUGAR)]
  - Tuberías cerradas a presión sin superficie libre (a menos que configures flujo monofásico
    sin atmosphere y sin volFieldValue de alpha).
  - Llenado o vaciado puro de embalses/estanques sin descarga continua donde Q_in = Q_out nunca ocurre.
  - Rotura de presa transitoria pura (damBreak sin régimen permanente).
  - Flujos compresibles de gas donde `phi` sea flujo másico (kg/s) en lugar de volumétrico (m3/s).

[COMPATIBILIDAD OPENFOAM ESI vs FOUNDATION]
  - OpenFOAM ESI/OpenCFD (v2012 - v2412+):
      libs ("libfieldFunctionObjects.so");  |  volFieldValue: regionType all;
  - OpenFOAM Foundation 10 / 11:
      libs (fieldFunctionObjects);          |  volFieldValue: regionType all;
  - OpenFOAM Foundation 12+ (foamRun -solver incompressibleVoF):
      libs (fieldFunctionObjects);          |  volFieldValue: select all;

[CONSEJO DE MEDICIÓN EN CANALES VOF]
  En canales con techo abierto 'atmosphere', medir solo `phi` mezcla agua y aire.
  `foam-unsch-watch init` configura `weightField alpha.water` sobre `phi` para medir caudal REAL
  de agua (m3/s), además de integrar el volumen de agua en el dominio (dV/dt) para distinguir
  el llenado inicial normal de una fuga numérica real."#
}
