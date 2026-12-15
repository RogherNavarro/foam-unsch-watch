use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, Default)]
pub struct LogMetrics {
    pub log_path: PathBuf,
    pub time: Option<f64>,
    pub delta_t: Option<f64>,
    pub initial_delta_t: Option<f64>,
    pub co_mean: Option<f64>,
    pub co_max: Option<f64>,
    pub alpha_co_mean: Option<f64>,
    pub alpha_co_max: Option<f64>,
    pub exec_time: Option<f64>,
    pub prev_time: Option<f64>,
    pub prev_exec_time: Option<f64>,
    pub co_history: Vec<f64>,
    pub alpha_co_history: Vec<f64>,
}

const PREP_LOG_NAMES: &[&str] = &[
    "log.blockMesh",
    "log.snappyHexMesh",
    "log.checkMesh",
    "log.decomposePar",
    "log.reconstructPar",
    "log.setFields",
    "log.topoSet",
    "log.potentialFoam",
    "log.renumberMesh",
];

/// Busca el archivo de log del solver más reciente en la carpeta del caso.
pub fn discover_log_file(case_dir: &Path, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            case_dir.join(p)
        };
        return if resolved.is_file() {
            Some(resolved)
        } else {
            None
        };
    }

    let Ok(entries) = fs::read_dir(case_dir) else {
        return None;
    };

    let mut solver_candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        let is_log = fname.starts_with("log.") || fname.ends_with(".log");
        if !is_log {
            continue;
        }
        if PREP_LOG_NAMES.iter().any(|prep| *prep == fname) {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        solver_candidates.push((mtime, path));
    }

    solver_candidates.sort_by(|a, b| b.0.cmp(&a.0));
    solver_candidates.into_iter().next().map(|(_, p)| p)
}

/// Lee la cabecera (deltaT inicial) y los últimos 256 KB del log para rendimiento O(1) en logs grandes.
pub fn parse_log_tail(log_path: &Path) -> Option<LogMetrics> {
    let mut file = File::open(log_path).ok()?;
    let file_len = file.metadata().ok()?.len();

    // 1. Leer primeros 8 KB para capturar el deltaT inicial si el archivo es grande
    let head_len = (file_len as usize).min(8 * 1024);
    let mut head_buf = vec![0u8; head_len];
    file.read_exact(&mut head_buf).ok()?;
    let head_str = String::from_utf8_lossy(&head_buf);
    let mut initial_delta_t = None;
    for line in head_str.lines() {
        if let Some(dt) = parse_key_eq_number(line, "deltaT =") {
            initial_delta_t = Some(dt);
            break;
        }
    }

    // 2. Leer últimos 256 KB
    const TAIL_BYTES: u64 = 256 * 1024;
    let tail_start = file_len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut tail_buf = Vec::new();
    file.read_to_end(&mut tail_buf).ok()?;
    let tail_raw = String::from_utf8_lossy(&tail_buf);
    let tail_str = if tail_start > 0 {
        tail_raw
            .split_once('\n')
            .map(|(_, rest)| rest)
            .unwrap_or(tail_raw.as_ref())
    } else {
        tail_raw.as_ref()
    };

    let mut metrics = parse_log_str(tail_str);
    metrics.log_path = log_path.to_path_buf();
    if initial_delta_t.is_some() {
        metrics.initial_delta_t = initial_delta_t;
    }
    Some(metrics)
}

pub fn parse_log_str(content: &str) -> LogMetrics {
    let mut m = LogMetrics::default();
    let mut current_time: Option<f64> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if trimmed.starts_with("Time =") {
            if let Some(t) = parse_key_eq_number(trimmed, "Time =") {
                current_time = Some(t);
                m.time = Some(t);
            }
            continue;
        }

        if let Some(dt) = parse_key_eq_number(trimmed, "deltaT =") {
            if m.initial_delta_t.is_none() {
                m.initial_delta_t = Some(dt);
            }
            m.delta_t = Some(dt);
            continue;
        }

        if trimmed.starts_with("Courant Number mean:") {
            if let Some((mean, max)) = parse_mean_max(trimmed) {
                m.co_mean = Some(mean);
                m.co_max = Some(max);
                m.co_history.push(max);
                if m.co_history.len() > 120 {
                    m.co_history.remove(0);
                }
            }
            continue;
        }

        if trimmed.starts_with("Interface Courant Number mean:") {
            if let Some((mean, max)) = parse_mean_max(trimmed) {
                m.alpha_co_mean = Some(mean);
                m.alpha_co_max = Some(max);
                m.alpha_co_history.push(max);
                if m.alpha_co_history.len() > 120 {
                    m.alpha_co_history.remove(0);
                }
            }
            continue;
        }

        if trimmed.starts_with("ExecutionTime =") {
            if let Some(et) = parse_key_eq_number(trimmed, "ExecutionTime =") {
                if m.prev_exec_time.is_none() {
                    if let Some(t) = current_time {
                        m.prev_time = Some(t);
                        m.prev_exec_time = Some(et);
                    }
                }
                m.exec_time = Some(et);
            }
        }
    }

    m
}

fn parse_key_eq_number(line: &str, prefix: &str) -> Option<f64> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix(prefix)?;
    let token = rest.split_whitespace().next()?;
    let val = token.parse::<f64>().ok()?;
    if val.is_finite() {
        Some(val)
    } else {
        None
    }
}

fn parse_mean_max(line: &str) -> Option<(f64, f64)> {
    let mean_idx = line.find("mean:")?;
    let max_idx = line.find("max:")?;
    let mean_str = line[mean_idx + 5..].split_whitespace().next()?;
    let max_str = line[max_idx + 4..].split_whitespace().next()?;
    let mean = mean_str.parse::<f64>().ok()?;
    let max = max_str.parse::<f64>().ok()?;
    if mean.is_finite() && max.is_finite() {
        Some((mean, max))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_interfoam_and_foamrun_logs() {
        let log = r#"
Courant Number mean: 0.012 max: 0.315
Interface Courant Number mean: 0.002 max: 0.145
deltaT = 0.0045
Time = 1.25
ExecutionTime = 12.4 s  ClockTime = 13 s

Courant Number mean: 0.025 max: 0.642
Interface Courant Number mean: 0.004 max: 0.281
deltaT = 0.0038
Time = 1.50
ExecutionTime = 16.9 s  ClockTime = 18 s
"#;
        let m = parse_log_str(log);
        assert_eq!(m.time, Some(1.50));
        assert_eq!(m.delta_t, Some(0.0038));
        assert_eq!(m.initial_delta_t, Some(0.0045));
        assert_eq!(m.co_max, Some(0.642));
        assert_eq!(m.alpha_co_max, Some(0.281));
        assert_eq!(m.prev_time, Some(1.25));
        assert_eq!(m.prev_exec_time, Some(12.4));
        assert_eq!(m.exec_time, Some(16.9));
    }
}
