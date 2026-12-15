use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// Monitor hidráulico ligero en terminal para sistemas de canales abiertos en OpenFOAM.
#[derive(Parser, Debug)]
#[command(
    name = "foam-unsch-watch",
    version,
    about = "Monitor TUI en vivo para canales abiertos, rápidas, pozas disipadoras y derivaciones en OpenFOAM"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Directorio del caso OpenFOAM (cuando se ejecuta sin subcomando).
    #[arg(short = 'C', long = "case", default_value = ".")]
    pub case: PathBuf,

    /// Ruta explícita al archivo log del solver (opcional; se autodetecta si existe).
    #[arg(long = "log")]
    pub log: Option<PathBuf>,

    /// Intervalo de refresco de la interfaz en milisegundos.
    #[arg(long = "interval", default_value_t = 500)]
    pub interval: u64,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Abre el tablero interactivo TUI en vivo (acción por defecto).
    Watch {
        /// Directorio del caso OpenFOAM.
        #[arg(short = 'C', long = "case", default_value = ".")]
        case: PathBuf,

        /// Ruta explícita al log del solver.
        #[arg(long = "log")]
        log: Option<PathBuf>,

        /// Intervalo de muestreo en milisegundos.
        #[arg(long = "interval", default_value_t = 500)]
        interval: u64,
    },

    /// Detecta parches y versión de OpenFOAM, guarda .foam-unsch-watch.toml e inyecta functionObjects en controlDict.
    Init {
        /// Directorio del caso OpenFOAM.
        #[arg(short = 'C', long = "case", default_value = ".")]
        case: PathBuf,

        /// Rama/versión de OpenFOAM (auto, esi, of11, of12).
        #[arg(long = "flavor", value_enum, default_value_t = FlavorArg::Auto)]
        flavor: FlavorArg,

        /// Perfil hidráulico del canal.
        #[arg(long = "profile", value_enum)]
        profile: Option<ProfileArg>,

        /// No inyectar CourantNo + fieldMinMax (útil si solo lees Courant desde el archivo log).
        #[arg(long = "no-courant-fo", default_value_t = false)]
        no_courant_fo: bool,

        /// Modo no interactivo (usa detección automática o los flags --inlet/--outlet/--atmosphere).
        #[arg(long = "non-interactive", default_value_t = false)]
        non_interactive: bool,

        /// Parches de entrada (puede repetirse).
        #[arg(long = "inlet")]
        inlets: Vec<String>,

        /// Parches de salida (puede repetirse).
        #[arg(long = "outlet")]
        outlets: Vec<String>,

        /// Parches atmosféricos / techo libre (puede repetirse).
        #[arg(long = "atmosphere")]
        atmosphere: Vec<String>,
    },

    /// Imprime el estado hidráulico actual en una sola pasada (texto o JSON).
    Status {
        /// Directorio del caso OpenFOAM.
        #[arg(short = 'C', long = "case", default_value = ".")]
        case: PathBuf,

        /// Ruta explícita al log del solver.
        #[arg(long = "log")]
        log: Option<PathBuf>,

        /// Salida estructurada en formato JSON.
        #[arg(long = "json", default_value_t = false)]
        json: bool,
    },

    /// Muestra guía de ámbito de uso: dónde SÍ usar, dónde NO usar y diferencias ESI vs Foundation.
    Info,

    /// Ejecuta una simulación sintética en vivo para probar el tablero TUI y las alertas.
    Demo {
        /// Perfil hidráulico simulado.
        #[arg(long = "profile", value_enum, default_value_t = ProfileArg::RapidaPoza)]
        profile: ProfileArg,

        /// Falla simulada para disparar el modal de alerta roja.
        #[arg(long = "fault", value_enum, default_value_t = FaultArg::None)]
        fault: FaultArg,
    },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum FlavorArg {
    Auto,
    Esi,
    Of11,
    Of12,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum ProfileArg {
    Canal,
    Curvo,
    RapidaPoza,
    Derivacion,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum FaultArg {
    None,
    Overflow,
    Courant,
    Leak,
}
