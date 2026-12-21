use super::*;

#[cfg(windows)]
pub(super) fn windows_drive_roots() -> Vec<String> {
    // SAFETY: GetLogicalDrives takes no arguments and returns a drive bitmask.
    let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26).filter(|i| drives & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char)).collect()
}

pub(super) fn list_directory_for_picker(raw: &str) -> Result<CatalogDirListing, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let trimmed = raw.trim();
    let target = if trimmed.is_empty() || trimmed == "~" {
        home.or_else(|| std::env::current_dir().ok())
            .ok_or_else(|| "cannot resolve default directory".to_string())?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        home.map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(trimmed))
    } else {
        PathBuf::from(trimmed)
    };
    let canon = std::fs::canonicalize(&target)
        .map_err(|e| format!("cannot open directory {}: {e}", target.display()))?;
    if !canon.is_dir() {
        return Err(format!("not a directory: {}", canon.display()));
    }
    let parent = canon
        .parent()
        .filter(|p| *p != canon.as_path())
        .map(display_directory);
    let mut visible_entries = Vec::new();
    let mut hidden_entries = Vec::new();
    let rd = std::fs::read_dir(&canon)
        .map_err(|e| format!("cannot list directory {}: {e}", canon.display()))?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let is_dir = entry
            .file_type()
            .map(|ft| ft.is_dir() || (ft.is_symlink() && path.is_dir()))
            .unwrap_or(false);
        if !is_dir {
            continue;
        }
        let item = CatalogDirEntry {
            path: display_directory(&path),
            is_dir: true,
            name,
        };
        if item.name.starts_with('.') {
            if hidden_entries.len() < 256 {
                hidden_entries.push(item);
            }
        } else if visible_entries.len() < 256 {
            visible_entries.push(item);
        }
        if visible_entries.len() >= 256 && hidden_entries.len() >= 256 {
            break;
        }
    }
    visible_entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    hidden_entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    let mut entries = visible_entries;
    entries.extend(hidden_entries);
    Ok(CatalogDirListing {
        #[cfg(windows)]
        drives: windows_drive_roots(),
        cwd: display_directory(&canon),
        parent,
        entries,
    })
}

pub(super) fn create_directory_for_picker(parent_raw: &str, name_raw: &str) -> Result<CatalogDirListing, String> {
    let clean_name = name_raw.trim();
    if clean_name.is_empty()
        || clean_name == "."
        || clean_name == ".."
        || clean_name.len() > 255
        || clean_name.contains(['/', '\\', '\0'])
        || clean_name.chars().any(char::is_control)
    {
        return Err("invalid directory name".into());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let trimmed = parent_raw.trim();
    let parent_target = if trimmed.is_empty() || trimmed == "~" {
        home.or_else(|| std::env::current_dir().ok())
            .ok_or_else(|| "cannot resolve parent directory".to_string())?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        home.map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(trimmed))
    } else {
        PathBuf::from(trimmed)
    };
    let canon_parent = std::fs::canonicalize(&parent_target)
        .map_err(|e| format!("cannot open parent directory {}: {e}", parent_target.display()))?;
    if !canon_parent.is_dir() {
        return Err(format!("not a directory: {}", canon_parent.display()));
    }
    let target = canon_parent.join(clean_name);
    if target.exists() {
        return Err(format!("directory already exists: {clean_name}"));
    }
    std::fs::create_dir(&target)
        .map_err(|e| format!("cannot create directory {clean_name}: {e}"))?;
    list_directory_for_picker(&target.to_string_lossy())
}
