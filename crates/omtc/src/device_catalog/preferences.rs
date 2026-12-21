use super::*;

const MAX_DEVICE_NAME_CHARS: usize = 128;

pub(crate) fn default_device_name_path() -> PathBuf {
    omtc_lib::config::ClientConfig::default_config_path().with_file_name("device-name")
}

pub(crate) fn validate_device_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("device name cannot be empty".into());
    }
    if trimmed.chars().count() > MAX_DEVICE_NAME_CHARS || trimmed.chars().any(char::is_control) {
        return Err("invalid device name".into());
    }
    Ok(trimmed.to_string())
}

pub(super) fn read_device_name_at(path: &std::path::Path) -> (String, bool) {
    if let Ok(raw) = std::fs::read_to_string(path)
        && let Ok(valid) = validate_device_name(&raw)
    {
        return (valid, true);
    }
    (crate::device_paths::local_device_hostname(), false)
}

pub(crate) fn read_device_name() -> (String, bool) {
    read_device_name_at(&default_device_name_path())
}

pub(crate) fn write_device_name_at(path: &std::path::Path, raw: &str) -> Result<String, String> {
    let valid = validate_device_name(raw)?;
    let parent = path.parent().ok_or("device-name path has no parent")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    file.write_all(valid.as_bytes())
        .and_then(|()| file.flush())
        .and_then(|()| file.as_file().sync_all())
        .map_err(|error| error.to_string())?;
    file.persist(path).map_err(|error| error.to_string())?;
    Ok(valid)
}

const MAX_COLOR_SCHEME_BYTES: usize = 2048;

pub(crate) fn validate_color_scheme(val: &serde_json::Value) -> Result<Option<serde_json::Value>, String> {
    if val.is_null() {
        return Ok(None);
    }
    let Some(obj) = val.as_object() else {
        return Err("color_scheme must be a JSON object or null".into());
    };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        match k.as_str() {
            "preset" => {
                let Some(s) = v.as_str() else {
                    return Err("color_scheme.preset must be a string".into());
                };
                let trimmed = s.trim();
                if trimmed.is_empty()
                    || trimmed.chars().count() > 64
                    || trimmed.chars().any(char::is_control)
                {
                    return Err("invalid color_scheme.preset".into());
                }
                out.insert("preset".into(), serde_json::Value::String(trimmed.to_string()));
            }
            "mode" => {
                let Some(s) = v.as_str() else {
                    return Err("color_scheme.mode must be a string".into());
                };
                if s != "light" && s != "dark" {
                    return Err("color_scheme.mode must be 'light' or 'dark'".into());
                }
                out.insert("mode".into(), serde_json::Value::String(s.to_string()));
            }
            "custom" => {
                let Some(map) = v.as_object() else {
                    return Err("color_scheme.custom must be an object".into());
                };
                if map.len() > 32 {
                    return Err("color_scheme.custom has too many entries".into());
                }
                let mut clean_custom = serde_json::Map::new();
                for (ck, cv) in map {
                    let Some(cs) = cv.as_str() else {
                        return Err("color_scheme.custom values must be strings".into());
                    };
                    if ck.is_empty()
                        || ck.len() > 32
                        || !ck.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        || cs.len() > 32
                        || cs.chars().any(char::is_control)
                    {
                        return Err("invalid color_scheme.custom entry".into());
                    }
                    clean_custom.insert(ck.clone(), serde_json::Value::String(cs.to_string()));
                }
                out.insert("custom".into(), serde_json::Value::Object(clean_custom));
            }
            _ => return Err(format!("unknown color_scheme field: {k}")),
        }
    }
    if out.is_empty() {
        return Ok(None);
    }
    if !out.contains_key("preset") && !out.contains_key("mode") {
        return Err("color_scheme requires preset or mode".into());
    }
    let normalized = serde_json::Value::Object(out);
    let encoded = serde_json::to_vec(&normalized).map_err(|e| e.to_string())?;
    if encoded.len() > MAX_COLOR_SCHEME_BYTES {
        return Err("color_scheme payload too large".into());
    }
    Ok(Some(normalized))
}

pub(crate) fn read_device_color_scheme_state_at(
    path: &std::path::Path,
) -> (Option<serde_json::Value>, bool) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (None, false);
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (None, false);
    };
    if parsed.is_null() {
        return (None, true);
    }
    match validate_color_scheme(&parsed) {
        Ok(Some(obj)) => (Some(obj), true),
        Ok(None) => (None, true),
        Err(_) => (None, false),
    }
}

pub(crate) fn write_device_color_scheme_at(
    path: &std::path::Path,
    raw: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    let valid = validate_color_scheme(raw)?;
    let parent = path.parent().ok_or("device-color-scheme path has no parent")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let bytes = match &valid {
        None => b"null".to_vec(),
        Some(obj) => serde_json::to_vec(obj).map_err(|error| error.to_string())?,
    };
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    file.write_all(&bytes)
        .and_then(|()| file.flush())
        .and_then(|()| file.as_file().sync_all())
        .map_err(|error| error.to_string())?;
    file.persist(path).map_err(|error| error.to_string())?;
    Ok(valid)
}
