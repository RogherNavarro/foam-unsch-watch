use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundaryPatch {
    pub name: String,
    pub patch_type: String,
    pub n_faces: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct ControlDictMeta {
    pub application: Option<String>,
    pub solver: Option<String>,
    pub start_time: Option<f64>,
    pub end_time: Option<f64>,
    pub delta_t: Option<f64>,
    pub adjust_time_step: Option<bool>,
    pub max_co: Option<f64>,
    pub max_alpha_co: Option<f64>,
    pub max_delta_t: Option<f64>,
    pub run_time_modifiable: Option<bool>,
    pub stop_at: Option<String>,
}

/// Elimina comentarios estilo C/C++ (`//` y `/* ... */`) respetando comillas `"..."`.
pub fn strip_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_quote = false;
    let mut in_line = false;
    let mut in_block = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_line {
            if b == b'\n' {
                in_line = false;
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if in_block {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_block = false;
                out.push(' ');
                i += 2;
            } else {
                if b == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if in_quote {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            if ch == '\\' && i + 1 < bytes.len() {
                let next_ch = src[i + 1..].chars().next().unwrap();
                out.push(next_ch);
                i += 1 + next_ch.len_utf8();
                continue;
            }
            if ch == '"' {
                in_quote = false;
            }
            i += ch.len_utf8();
            continue;
        }

        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                in_line = true;
                i += 2;
                continue;
            } else if bytes[i + 1] == b'*' {
                in_block = true;
                i += 2;
                continue;
            }
        }
        if b == b'"' {
            in_quote = true;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn control_dict_path(case_dir: &Path) -> PathBuf {
    case_dir.join("system").join("controlDict")
}

pub fn parse_boundary_patches(case_dir: &Path) -> Result<Vec<BoundaryPatch>, String> {
    let primary = case_dir.join("constant").join("polyMesh").join("boundary");
    let parallel_fallback = case_dir
        .join("processor0")
        .join("constant")
        .join("polyMesh")
        .join("boundary");

    let path = if primary.exists() {
        primary
    } else if parallel_fallback.exists() {
        parallel_fallback
    } else {
        return Err(format!(
            "No se encontró '{}' ni '{}'. Ejecuta blockMesh/snappyHexMesh primero.",
            primary.display(),
            parallel_fallback.display()
        ));
    };

    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("No se pudo leer '{}': {}", path.display(), e))?;
    parse_boundary_str(&raw)
}

pub fn parse_boundary_str(raw: &str) -> Result<Vec<BoundaryPatch>, String> {
    let clean = strip_comments(raw);
    let bytes = clean.as_bytes();

    // Saltar FoamFile { ... } si aparece antes de la lista de parches.
    let mut scan_start = 0;
    if let Some(ff_idx) = find_top_level_keyword(&clean, "FoamFile") {
        if let Some(open_brace) = clean[ff_idx..].find('{') {
            if let Some(close_brace) = find_matching_delim(&clean, ff_idx + open_brace, b'{', b'}')
            {
                scan_start = close_brace + 1;
            }
        }
    }

    let open_paren_rel = clean[scan_start..]
        .find('(')
        .ok_or_else(|| "Formato de polyMesh/boundary inválido: falta '('".to_string())?;
    let open_paren = scan_start + open_paren_rel;
    let close_paren = find_matching_delim(&clean, open_paren, b'(', b')')
        .ok_or_else(|| "Formato de polyMesh/boundary inválido: falta ')' de cierre".to_string())?;

    let list_body = &clean[open_paren + 1..close_paren];
    let mut patches = Vec::new();
    let mut pos = 0;

    while pos < list_body.len() {
        // Saltar espacios
        while pos < list_body.len() && list_body.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= list_body.len() {
            break;
        }
        // Leer nombre del parche
        let name_start = pos;
        while pos < list_body.len()
            && !list_body.as_bytes()[pos].is_ascii_whitespace()
            && list_body.as_bytes()[pos] != b'{'
        {
            pos += 1;
        }
        let patch_name = list_body[name_start..pos].trim().to_string();
        if patch_name.is_empty() {
            break;
        }
        while pos < list_body.len() && list_body.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= list_body.len() || list_body.as_bytes()[pos] != b'{' {
            pos += 1;
            continue;
        }
        let block_end = match find_matching_delim(list_body, pos, b'{', b'}') {
            Some(end) => end,
            None => break,
        };
        let block = &list_body[pos + 1..block_end];
        let patch_type = extract_statement_value(block, "type").unwrap_or_else(|| "patch".into());
        let n_faces = extract_statement_value(block, "nFaces").and_then(|v| v.parse::<u64>().ok());

        patches.push(BoundaryPatch {
            name: patch_name,
            patch_type,
            n_faces,
        });
        pos = block_end + 1;
    }

    let _ = bytes;
    Ok(patches)
}

pub fn parse_control_dict_meta(case_dir: &Path) -> Result<ControlDictMeta, String> {
    let path = control_dict_path(case_dir);
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("No se pudo leer '{}': {}", path.display(), e))?;
    Ok(parse_control_dict_str(&raw))
}

pub fn parse_control_dict_str(raw: &str) -> ControlDictMeta {
    let clean = strip_comments(raw);
    let top_level = extract_top_level_statements(&clean);

    let find = |k: &str| -> Option<String> {
        top_level
            .iter()
            .rev()
            .find(|(key, _)| key == k)
            .map(|(_, val)| val.clone())
    };

    ControlDictMeta {
        application: find("application"),
        solver: find("solver"),
        start_time: find("startTime").and_then(|v| v.parse::<f64>().ok()),
        end_time: find("endTime").and_then(|v| v.parse::<f64>().ok()),
        delta_t: find("deltaT").and_then(|v| v.parse::<f64>().ok()),
        adjust_time_step: find("adjustTimeStep").and_then(|v| parse_foam_bool(&v)),
        max_co: find("maxCo").and_then(|v| v.parse::<f64>().ok()),
        max_alpha_co: find("maxAlphaCo").and_then(|v| v.parse::<f64>().ok()),
        max_delta_t: find("maxDeltaT").and_then(|v| v.parse::<f64>().ok()),
        run_time_modifiable: find("runTimeModifiable").and_then(|v| parse_foam_bool(&v)),
        stop_at: find("stopAt"),
    }
}

pub fn parse_foam_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

pub fn atomic_write(path: &Path, content: &str) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("controlDict");
    let tmp_path = parent.join(format!(".{}.foam-unsch-watch.tmp", file_name));

    {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Actualiza o inserta una clave de nivel superior en `system/controlDict` de forma atómica.
pub fn set_top_level_entry(
    cd_path: &Path,
    key: &str,
    new_value: &str,
) -> Result<(), String> {
    let raw = fs::read_to_string(cd_path)
        .map_err(|e| format!("No se pudo leer '{}': {}", cd_path.display(), e))?;
    let updated = set_top_level_entry_str(&raw, key, new_value);
    atomic_write(cd_path, &updated)
        .map_err(|e| format!("Error al escribir '{}': {}", cd_path.display(), e))
}

pub fn set_top_level_entry_str(raw: &str, key: &str, new_value: &str) -> String {
    if let Some((val_start, semi_pos)) = find_top_level_value_span(raw, key) {
        let mut out = String::with_capacity(raw.len() + new_value.len());
        out.push_str(&raw[..val_start]);
        out.push_str(new_value);
        out.push_str(&raw[semi_pos..]);
        return out;
    }

    let insertion = format!("{}    {};\n", key, new_value);
    if let Some(fn_idx) = find_top_level_keyword(raw, "functions") {
        let mut out = String::with_capacity(raw.len() + insertion.len() + 2);
        out.push_str(&raw[..fn_idx]);
        out.push_str(&insertion);
        out.push('\n');
        out.push_str(&raw[fn_idx..]);
        out
    } else {
        let mut out = raw.to_string();
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&insertion);
        out
    }
}

pub const SENTINEL_BEGIN: &str = "// >>> FOAM-UNSCH-WATCH BEGIN >>>";
pub const SENTINEL_END: &str = "// <<< FOAM-UNSCH-WATCH END <<<";

/// Inyecta (de forma idempotente y con copia de seguridad) los functionObjects en `system/controlDict`.
pub fn inject_function_objects(
    cd_path: &Path,
    generated_entries: &str,
) -> Result<PathBuf, String> {
    let raw = fs::read_to_string(cd_path)
        .map_err(|e| format!("No se pudo leer '{}': {}", cd_path.display(), e))?;

    let backup_path = cd_path.with_file_name("controlDict.foam-unsch-watch.bak");
    if !backup_path.exists() {
        fs::write(&backup_path, &raw)
            .map_err(|e| format!("No se pudo crear respaldo '{}': {}", backup_path.display(), e))?;
    }

    let updated = inject_function_objects_str(&raw, generated_entries);
    atomic_write(cd_path, &updated)
        .map_err(|e| format!("Error al actualizar '{}': {}", cd_path.display(), e))?;

    Ok(backup_path)
}

pub fn inject_function_objects_str(raw: &str, generated_entries: &str) -> String {
    let indented = indent_block(generated_entries.trim(), "    ");
    let wrapped = format!(
        "    {}\n{}\n    {}",
        SENTINEL_BEGIN, indented, SENTINEL_END
    );

    let with_fo = if let (Some(b_idx), Some(e_idx)) =
        (raw.find(SENTINEL_BEGIN), raw.find(SENTINEL_END))
    {
        if b_idx < e_idx {
            let line_start = raw[..b_idx].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let after_end = raw[e_idx..]
                .find('\n')
                .map(|rel| e_idx + rel)
                .unwrap_or(raw.len());
            let mut out = String::with_capacity(raw.len() + wrapped.len());
            out.push_str(&raw[..line_start]);
            out.push_str(&wrapped);
            out.push_str(&raw[after_end..]);
            out
        } else {
            append_into_functions_block(raw, &wrapped)
        }
    } else {
        append_into_functions_block(raw, &wrapped)
    };

    // Asegurar runTimeModifiable true; para permitir acciones en vivo ([P], [X])
    set_top_level_entry_str(&with_fo, "runTimeModifiable", "true")
}

fn append_into_functions_block(raw: &str, wrapped_block: &str) -> String {
    if let Some(fn_idx) = find_top_level_keyword(raw, "functions") {
        if let Some(open_rel) = find_char_outside_comments(&raw[fn_idx..], b'{') {
            let open_abs = fn_idx + open_rel;
            if let Some(close_abs) = find_matching_delim(raw, open_abs, b'{', b'}') {
                let mut out = String::with_capacity(raw.len() + wrapped_block.len() + 8);
                let before_close = raw[..close_abs].trim_end_matches([' ', '\t']);
                out.push_str(before_close);
                if !before_close.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(wrapped_block);
                out.push('\n');
                out.push_str(&raw[close_abs..]);
                return out;
            }
        }
    }

    let mut out = raw.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("\nfunctions\n{\n");
    out.push_str(wrapped_block);
    out.push_str("\n}\n");
    out
}

fn indent_block(src: &str, prefix: &str) -> String {
    src.lines()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                format!("{}{}", prefix, line)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn find_char_outside_comments(src: &str, target: u8) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut in_quote = false;
    let mut in_line = false;
    let mut in_block = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_line {
            if b == b'\n' {
                in_line = false;
            }
            i += 1;
            continue;
        }
        if in_block {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                in_line = true;
                i += 2;
                continue;
            } else if bytes[i + 1] == b'*' {
                in_block = true;
                i += 2;
                continue;
            }
        }
        if b == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        if b == target {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_matching_delim(src: &str, open_idx: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(open_idx) != Some(&open) {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_idx;
    let mut in_quote = false;
    let mut in_line = false;
    let mut in_block = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_line {
            if b == b'\n' {
                in_line = false;
            }
            i += 1;
            continue;
        }
        if in_block {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                in_line = true;
                i += 2;
                continue;
            } else if bytes[i + 1] == b'*' {
                in_block = true;
                i += 2;
                continue;
            }
        }
        if b == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn is_ident_boundary(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b';' | b'{' | b'}' | b'(' | b')')
}

fn find_top_level_keyword(raw: &str, keyword: &str) -> Option<usize> {
    let bytes = raw.as_bytes();
    let kbytes = keyword.as_bytes();
    let mut i = 0;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_quote = false;
    let mut in_line = false;
    let mut in_block = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_line {
            if b == b'\n' {
                in_line = false;
            }
            i += 1;
            continue;
        }
        if in_block {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                in_line = true;
                i += 2;
                continue;
            } else if bytes[i + 1] == b'*' {
                in_block = true;
                i += 2;
                continue;
            }
        }
        if b == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        match b {
            b'{' => {
                brace_depth += 1;
                i += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
                continue;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            _ => {}
        }

        if brace_depth == 0 && paren_depth == 0 && bytes[i..].starts_with(kbytes) {
            let before_ok = i == 0 || is_ident_boundary(bytes[i - 1]);
            let after_idx = i + kbytes.len();
            let after_ok = after_idx == bytes.len() || is_ident_boundary(bytes[after_idx]);
            if before_ok && after_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_top_level_value_span(raw: &str, key: &str) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let kbytes = key.as_bytes();
    let mut i = 0;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_quote = false;
    let mut in_line = false;
    let mut in_block = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_line {
            if b == b'\n' {
                in_line = false;
            }
            i += 1;
            continue;
        }
        if in_block {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                in_line = true;
                i += 2;
                continue;
            } else if bytes[i + 1] == b'*' {
                in_block = true;
                i += 2;
                continue;
            }
        }
        if b == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        match b {
            b'{' => {
                brace_depth += 1;
                i += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
                continue;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            _ => {}
        }

        if brace_depth == 0 && paren_depth == 0 && bytes[i..].starts_with(kbytes) {
            let before_ok = i == 0 || is_ident_boundary(bytes[i - 1]);
            let after_idx = i + kbytes.len();
            let after_ok = after_idx < bytes.len() && bytes[after_idx].is_ascii_whitespace();
            if before_ok && after_ok {
                let mut val_start = after_idx;
                while val_start < bytes.len() && bytes[val_start].is_ascii_whitespace() {
                    val_start += 1;
                }
                if let Some(semi_rel) = find_char_outside_comments(&raw[val_start..], b';') {
                    let semi_abs = val_start + semi_rel;
                    // Verificar que no haya '{' antes del ';' (sería un subdiccionario, no un statement)
                    if !raw[val_start..semi_abs].contains('{') {
                        return Some((val_start, semi_abs));
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn extract_top_level_statements(clean: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = clean.as_bytes();
    let mut i = 0;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_quote = false;
    let mut stmt_start = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        match b {
            b'{' => {
                brace_depth += 1;
                i += 1;
                stmt_start = i;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                stmt_start = i;
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b';' if brace_depth == 0 && paren_depth == 0 => {
                let stmt = clean[stmt_start..i].trim();
                if let Some((k, v)) = split_first_token(stmt) {
                    out.push((k.to_string(), v.trim().trim_matches('"').to_string()));
                }
                i += 1;
                stmt_start = i;
            }
            _ => {
                i += 1;
            }
        }
    }
    out
}

fn extract_statement_value(block: &str, key: &str) -> Option<String> {
    for raw_stmt in block.split(';') {
        let stmt = raw_stmt.trim();
        if let Some((k, rest)) = split_first_token(stmt) {
            if k == key {
                return Some(rest.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let idx = trimmed
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(trimmed.len());
    Some((&trimmed[..idx], &trimmed[idx..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_boundary_with_ingroups_and_comments() {
        let raw = r#"
FoamFile { version 2.0; format ascii; class polyBoundaryMesh; object boundary; }
// comentario con ( parentesis )
4
(
    inlet { type patch; nFaces 120; startFace 1000; }
    outlet_main
    {
        type            patch;
        inGroups        List<word> 1(outlet);
        nFaces          140;
        startFace       1120;
    }
    atmosphere { type patch; nFaces 800; startFace 1260; }
    walls { type wall; inGroups 1(wall); nFaces 2400; startFace 2060; }
)
"#;
        let patches = parse_boundary_str(raw).unwrap();
        assert_eq!(patches.len(), 4);
        assert_eq!(patches[0].name, "inlet");
        assert_eq!(patches[1].name, "outlet_main");
        assert_eq!(patches[1].n_faces, Some(140));
        assert_eq!(patches[2].name, "atmosphere");
        assert_eq!(patches[3].patch_type, "wall");
    }

    #[test]
    fn parses_esi_and_foundation12_control_dict() {
        let esi = r#"
FoamFile { version 2.0; object controlDict; }
application     interFoam;
startTime       0;
endTime         50;
deltaT          0.002;
adjustTimeStep  yes;
maxCo           0.8;
maxAlphaCo      0.5;
runTimeModifiable true;
"#;
        let m1 = parse_control_dict_str(esi);
        assert_eq!(m1.application.as_deref(), Some("interFoam"));
        assert_eq!(m1.end_time, Some(50.0));
        assert_eq!(m1.adjust_time_step, Some(true));
        assert_eq!(m1.max_alpha_co, Some(0.5));

        let of12 = r#"
application     foamRun;
solver          incompressibleVoF;
endTime         30;
deltaT          0.005;
"#;
        let m2 = parse_control_dict_str(of12);
        assert_eq!(m2.application.as_deref(), Some("foamRun"));
        assert_eq!(m2.solver.as_deref(), Some("incompressibleVoF"));
    }

    #[test]
    fn set_top_level_preserves_nested_and_comments() {
        let src = r#"
FoamFile { application something; }
application interFoam;
stopAt endTime; // comentario del usuario
functions
{
    custom { stopAt never; }
}
"#;
        let out = set_top_level_entry_str(src, "stopAt", "writeNow");
        assert!(out.contains("stopAt writeNow; // comentario del usuario"));
        assert!(out.contains("custom { stopAt never; }"));
    }

    #[test]
    fn inject_is_idempotent() {
        let src = "application interFoam;\nfunctions\n{\n    userObj { type sets; }\n}\n";
        let first = inject_function_objects_str(src, "fw_in { type surfaceFieldValue; }");
        let second = inject_function_objects_str(&first, "fw_out { type surfaceFieldValue; }");
        assert_eq!(second.matches(SENTINEL_BEGIN).count(), 1);
        assert!(!second.contains("fw_in"));
        assert!(second.contains("fw_out"));
        assert!(second.contains("userObj { type sets; }"));
        assert!(second.contains("runTimeModifiable    true;"));
    }
}
