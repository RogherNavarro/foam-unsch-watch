use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct SystemHealth {
    pub ram_used_gb: Option<f64>,
    pub ram_total_gb: Option<f64>,
    pub ram_pct: Option<f64>,
    pub swap_used_gb: Option<f64>,
    pub swap_total_gb: Option<f64>,
    pub disk_free_gb: Option<f64>,
    pub solver_pids: Vec<i32>,
    pub solver_name: Option<String>,
    pub cores: Option<usize>,
    pub is_paused: bool,
}

#[cfg(unix)]
pub fn read_system_health(case_dir: &Path) -> SystemHealth {
    let mut health = SystemHealth::default();
    populate_meminfo(&mut health);
    health.disk_free_gb = read_disk_free_gb(case_dir);
    populate_solver_processes(case_dir, &mut health);
    health
}

#[cfg(not(unix))]
pub fn read_system_health(_case_dir: &Path) -> SystemHealth {
    SystemHealth::default()
}

#[cfg(unix)]
pub fn send_signal(pids: &[i32], signal: i32) -> Result<usize, String> {
    if pids.is_empty() {
        return Err("No se detectaron procesos locales del solver en esta carpeta.".to_string());
    }
    let mut sent = 0usize;
    for &pid in pids {
        let rc = unsafe { libc::kill(pid as libc::pid_t, signal) };
        if rc == 0 {
            sent += 1;
        }
    }
    if sent == 0 {
        Err("No se pudo enviar la señal (¿permisos insuficientes o proceso finalizado?).".to_string())
    } else {
        Ok(sent)
    }
}

#[cfg(not(unix))]
pub fn send_signal(_pids: &[i32], _signal: i32) -> Result<usize, String> {
    Err("Las señales POSIX (SIGSTOP/SIGCONT/SIGUSR1) solo están disponibles en Linux/Unix.".to_string())
}

#[cfg(unix)]
fn populate_meminfo(health: &mut SystemHealth) {
    let Ok(raw) = std::fs::read_to_string("/proc/meminfo") else {
        return;
    };
    let mut mem_total_kb: Option<u64> = None;
    let mut mem_avail_kb: Option<u64> = None;
    let mut swap_total_kb: Option<u64> = None;
    let mut swap_free_kb: Option<u64> = None;

    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let (Some(key), Some(val_str)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "MemTotal:" => mem_total_kb = Some(val),
            "MemAvailable:" => mem_avail_kb = Some(val),
            "SwapTotal:" => swap_total_kb = Some(val),
            "SwapFree:" => swap_free_kb = Some(val),
            _ => {}
        }
    }

    if let (Some(total), Some(avail)) = (mem_total_kb, mem_avail_kb) {
        if total > 0 {
            let used = total.saturating_sub(avail);
            let kb_to_gb = 1024.0 * 1024.0;
            health.ram_total_gb = Some(total as f64 / kb_to_gb);
            health.ram_used_gb = Some(used as f64 / kb_to_gb);
            health.ram_pct = Some((used as f64 / total as f64) * 100.0);
        }
    }
    if let (Some(st), Some(sf)) = (swap_total_kb, swap_free_kb) {
        let kb_to_gb = 1024.0 * 1024.0;
        health.swap_total_gb = Some(st as f64 / kb_to_gb);
        health.swap_used_gb = Some(st.saturating_sub(sf) as f64 / kb_to_gb);
    }
}

#[cfg(unix)]
fn read_disk_free_gb(case_dir: &Path) -> Option<f64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(case_dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let free_bytes = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
    Some(free_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

#[cfg(unix)]
fn populate_solver_processes(case_dir: &Path, health: &mut SystemHealth) {
    const SOLVERS: &[&str] = &[
        "interFoam",
        "foamRun",
        "multiphaseInterFoam",
        "interIsoFoam",
        "pimpleFoam",
        "simpleFoam",
        "icoFoam",
    ];

    let Ok(canon_case) = std::fs::canonicalize(case_dir) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };

    let mut pids = Vec::new();
    let mut detected_name: Option<String> = None;
    let mut any_stopped = false;

    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Ok(pid) = fname.to_string_lossy().parse::<i32>() else {
            continue;
        };
        let proc_dir = entry.path();

        // Leer cmdline primero para evitar truncamiento de 15 chars en /proc/<pid>/comm
        let bin_name = std::fs::read(proc_dir.join("cmdline"))
            .ok()
            .and_then(|bytes| {
                let first_arg = bytes.split(|&b| b == 0).next()?;
                let s = std::str::from_utf8(first_arg).ok()?;
                Path::new(s)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
            })
            .or_else(|| {
                std::fs::read_to_string(proc_dir.join("comm"))
                    .ok()
                    .map(|s| s.trim().to_string())
            });

        let Some(name) = bin_name else {
            continue;
        };
        if !SOLVERS.iter().any(|&s| s == name) {
            continue;
        }

        let Ok(cwd) = std::fs::read_link(proc_dir.join("cwd")) else {
            continue;
        };
        let Ok(canon_cwd) = std::fs::canonicalize(cwd) else {
            continue;
        };
        if canon_cwd != canon_case {
            continue;
        }

        if let Ok(stat_str) = std::fs::read_to_string(proc_dir.join("stat")) {
            if let Some(rparen) = stat_str.rfind(')') {
                let state_ch = stat_str[rparen + 1..].trim_start().chars().next();
                if state_ch == Some('T') {
                    any_stopped = true;
                }
            }
        }

        if detected_name.is_none() {
            detected_name = Some(name);
        }
        pids.push(pid);
    }

    if !pids.is_empty() {
        health.cores = Some(pids.len());
        health.solver_pids = pids;
        health.solver_name = detected_name;
        health.is_paused = any_stopped;
    }
}
