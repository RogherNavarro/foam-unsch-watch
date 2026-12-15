use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct TimeSeriesSample {
    pub time: f64,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProbeSnapshot {
    pub time: f64,
    pub values: Vec<f64>,
}

/// Lista subdirectorios numéricos de `postProcessing/<fn_name>` ordenados cronológicamente.
fn sorted_time_dirs(fn_dir: &Path) -> Vec<(f64, PathBuf)> {
    let Ok(entries) = fs::read_dir(fn_dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<(f64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_dir() {
                return None;
            }
            let name = e.file_name();
            let s = name.to_string_lossy();
            s.parse::<f64>().ok().map(|t| (t, p))
        })
        .collect();
    dirs.sort_by(|a, b| a.0.total_cmp(&b.0));
    dirs
}

fn find_dat_file(time_dir: &Path, preferred: &[&str]) -> Option<PathBuf> {
    for name in preferred {
        let p = time_dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    let Ok(entries) = fs::read_dir(time_dir) else {
        return None;
    };
    let mut dats: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("dat"))
        .collect();
    dats.sort();
    dats.into_iter().next()
}

/// Lee una serie temporal escalar (`surfaceFieldValue.dat` o `volFieldValue.dat`) fusionando reinicios.
pub fn read_scalar_series(
    case_dir: &Path,
    fn_name: &str,
    max_points: usize,
) -> Option<Vec<TimeSeriesSample>> {
    let fn_dir = case_dir.join("postProcessing").join(fn_name);
    let dirs = sorted_time_dirs(&fn_dir);
    if dirs.is_empty() {
        return None;
    }

    let mut merged: Vec<TimeSeriesSample> = Vec::new();
    for (_t_dir, dir_path) in dirs {
        let Some(dat_path) = find_dat_file(
            &dir_path,
            &["surfaceFieldValue.dat", "volFieldValue.dat"],
        ) else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(&dat_path) else {
            continue;
        };
        let mut chunk = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let mut cols = trimmed.split_whitespace();
            let (Some(t_str), Some(v_str)) = (cols.next(), cols.next()) else {
                continue;
            };
            if let (Ok(time), Ok(value)) = (t_str.parse::<f64>(), v_str.parse::<f64>()) {
                if time.is_finite() && value.is_finite() {
                    chunk.push(TimeSeriesSample { time, value });
                }
            }
        }
        merge_restart_chunk(&mut merged, chunk);
    }

    if merged.is_empty() {
        return None;
    }
    if merged.len() > max_points {
        let drain_end = merged.len() - max_points;
        merged.drain(0..drain_end);
    }
    Some(merged)
}

/// Lee `fieldMinMax.dat` extrayendo el valor máximo (`Co_max`) a través de todas las carpetas de tiempo.
pub fn read_field_minmax_max(
    case_dir: &Path,
    fn_name: &str,
    max_points: usize,
) -> Option<Vec<TimeSeriesSample>> {
    let fn_dir = case_dir.join("postProcessing").join(fn_name);
    let dirs = sorted_time_dirs(&fn_dir);
    if dirs.is_empty() {
        return None;
    }

    let mut merged: Vec<TimeSeriesSample> = Vec::new();
    for (_t_dir, dir_path) in dirs {
        let Some(dat_path) = find_dat_file(&dir_path, &["fieldMinMax.dat"]) else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(&dat_path) else {
            continue;
        };
        let mut chunk = Vec::new();
        for line in raw.lines() {
            if let Some(sample) = parse_field_minmax_line(line) {
                chunk.push(sample);
            }
        }
        merge_restart_chunk(&mut merged, chunk);
    }

    if merged.is_empty() {
        return None;
    }
    if merged.len() > max_points {
        let drain_end = merged.len() - max_points;
        merged.drain(0..drain_end);
    }
    Some(merged)
}

fn parse_field_minmax_line(line: &str) -> Option<TimeSeriesSample> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    // Quitar bloques entre paréntesis `(x y z)` conservando los tokens fuera de paréntesis.
    let mut outside = String::with_capacity(trimmed.len());
    let mut depth = 0usize;
    for ch in trimmed.chars() {
        match ch {
            '(' => {
                depth += 1;
                outside.push(' ');
            }
            ')' => {
                depth = depth.saturating_sub(1);
                outside.push(' ');
            }
            _ if depth == 0 => outside.push(ch),
            _ => {}
        }
    }

    let tokens: Vec<&str> = outside.split_whitespace().collect();
    let time = tokens.first()?.parse::<f64>().ok()?;
    if !time.is_finite() {
        return None;
    }

    // Formatos posibles tras quitar `(x y z)`:
    // - 4 tokens: [Time, field, min, max]
    // - 6 tokens: [Time, field, min, procMin, max, procMax]
    // - 3 tokens: [Time, min, max]
    let max_val = match tokens.len() {
        4 => tokens[3].parse::<f64>().ok(),
        6 => tokens[4].parse::<f64>().ok(),
        5 => tokens[3].parse::<f64>().ok().or_else(|| tokens[4].parse::<f64>().ok()),
        3 => tokens[2].parse::<f64>().ok(),
        _ => None,
    }?;

    if max_val.is_finite() {
        Some(TimeSeriesSample {
            time,
            value: max_val,
        })
    } else {
        None
    }
}

/// Lee la última fila de probes (p. ej. `p_rgh`, `p` o `alpha.water`).
pub fn read_latest_probes(case_dir: &Path, fn_name: &str) -> Option<(String, ProbeSnapshot)> {
    let fn_dir = case_dir.join("postProcessing").join(fn_name);
    let dirs = sorted_time_dirs(&fn_dir);
    let (_, latest_dir) = dirs.into_iter().last()?;

    let preferred = ["p_rgh", "p", "alpha.water", "U"];
    let mut target_file: Option<(String, PathBuf)> = None;
    for name in &preferred {
        let p = latest_dir.join(name);
        if p.is_file() {
            target_file = Some(((*name).to_string(), p));
            break;
        }
    }
    if target_file.is_none() {
        if let Ok(entries) = fs::read_dir(&latest_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_file() {
                    let fname = e.file_name().to_string_lossy().to_string();
                    target_file = Some((fname, p));
                    break;
                }
            }
        }
    }

    let (field_name, path) = target_file?;
    let raw = fs::read_to_string(path).ok()?;
    for line in raw.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut cols = trimmed.split_whitespace();
        let Some(t_str) = cols.next() else {
            continue;
        };
        let Ok(time) = t_str.parse::<f64>() else {
            continue;
        };
        let values: Vec<f64> = cols
            .filter_map(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .collect();
        if !values.is_empty() {
            return Some((field_name, ProbeSnapshot { time, values }));
        }
    }
    None
}

fn merge_restart_chunk(merged: &mut Vec<TimeSeriesSample>, chunk: Vec<TimeSeriesSample>) {
    let Some(first_new) = chunk.first() else {
        return;
    };
    while let Some(last) = merged.last() {
        if last.time >= first_new.time - 1e-12 {
            merged.pop();
        } else {
            break;
        }
    }
    merged.extend(chunk);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_field_minmax_both_variants() {
        let l1 = "0.250000\tCo\t1.2e-04\t(0.1 0.2 0.3)\t0.742\t(1.5 0.0 0.2)";
        let s1 = parse_field_minmax_line(l1).unwrap();
        assert!((s1.time - 0.25).abs() < 1e-9);
        assert!((s1.value - 0.742).abs() < 1e-9);

        let l2 = "0.50\tCo\t0.001\t(0 0 0)\t0\t0.913\t(2 1 0)\t3";
        let s2 = parse_field_minmax_line(l2).unwrap();
        assert!((s2.time - 0.50).abs() < 1e-9);
        assert!((s2.value - 0.913).abs() < 1e-9);
    }

    #[test]
    fn merges_restarts_without_duplicate_timestamps() {
        let mut merged = vec![
            TimeSeriesSample { time: 0.0, value: 1.0 },
            TimeSeriesSample { time: 5.0, value: 2.0 },
            TimeSeriesSample { time: 10.0, value: 3.0 },
        ];
        let restart = vec![
            TimeSeriesSample { time: 10.0, value: 3.1 },
            TimeSeriesSample { time: 15.0, value: 4.0 },
        ];
        merge_restart_chunk(&mut merged, restart);
        assert_eq!(merged.len(), 4);
        assert!((merged[2].value - 3.1).abs() < 1e-9);
        assert!((merged[3].time - 15.0).abs() < 1e-9);
    }
}
