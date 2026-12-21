use super::*;

pub(super) fn marker_contains_id(path: &std::path::Path, device_id: &str) -> bool {
    !device_id.is_empty()
        && std::fs::read_to_string(path)
            .is_ok_and(|content| content.lines().any(|line| line.trim() == device_id))
}

fn mutate_marker_ids(
    path: &std::path::Path,
    mutate: impl FnOnce(&mut Vec<String>),
) -> Result<(), String> {
    let parent = path.parent().ok_or("catalog marker has no parent")?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("creating catalog dir: {error}"))?;
    let mut ids: Vec<String> = match std::fs::read_to_string(path) {
        Ok(content) => content
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(format!("reading {}: {error}", path.display())),
    };
    mutate(&mut ids);
    if ids.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("removing {}: {error}", path.display())),
        }
    }
    let body = ids.join("\n");
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("creating marker temp file: {error}"))?;
    tmp.write_all(body.as_bytes())
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|error| format!("writing {}: {error}", path.display()))?;
    tmp.persist(path)
        .map_err(|error| format!("persisting {}: {}", path.display(), error.error))?;
    Ok(())
}

pub(crate) fn add_marker_id(path: &std::path::Path, device_id: &str) -> Result<(), String> {
    if device_id.is_empty() {
        return Ok(());
    }
    mutate_marker_ids(path, |ids| {
        if !ids.iter().any(|existing| existing == device_id) {
            ids.push(device_id.to_string());
        }
    })
}

pub(crate) fn remove_marker_id(path: &std::path::Path, device_id: &str) -> Result<(), String> {
    if device_id.is_empty() {
        return Ok(());
    }
    mutate_marker_ids(path, |ids| {
        ids.retain(|existing| existing != device_id);
    })
}

/// After `client.conf` has been durably saved for `device_id`, prune any older
/// device IDs from `device-catalog-owner` so only the active device remains.
pub(crate) fn commit_single_catalog_owner(device_id: &str) -> Result<(), String> {
    let owner_path = omtc_lib::config::ClientConfig::default_config_path()
        .with_file_name("device-catalog-owner");
    let pending_path = omtc_lib::config::ClientConfig::default_config_path()
        .with_file_name("device-catalog-handoff.pending");
    mutate_marker_ids(&owner_path, |ids| {
        ids.clear();
        if !device_id.is_empty() {
            ids.push(device_id.to_string());
        }
    })?;
    mutate_marker_ids(&pending_path, |ids| {
        ids.retain(|existing| existing == device_id);
    })
}

pub(crate) fn catalog_is_local(cfg: &omtc_lib::config::ClientConfig) -> bool {
    marker_contains_id(
        &omtc_lib::config::ClientConfig::default_config_path()
            .with_file_name("device-catalog-owner"),
        &cfg.device_id,
    )
}

/// True when a catalog handoff was initiated for `cfg.device_id` and not yet
/// committed to `device-catalog-owner` (crash/restart recovery window).
pub(crate) fn catalog_handoff_pending(cfg: &omtc_lib::config::ClientConfig) -> bool {
    marker_contains_id(
        &omtc_lib::config::ClientConfig::default_config_path()
            .with_file_name("device-catalog-handoff.pending"),
        &cfg.device_id,
    )
}

impl Catalog {
    pub(crate) async fn handoff_from_omts(
        &self,
        cfg: &omtc_lib::config::ClientConfig,
    ) -> Result<(), String> {
        let marker = self.path.with_file_name("device-catalog-owner");
        let pending_marker = self.path.with_file_name("device-catalog-handoff.pending");
        if catalog_is_local(cfg) {
            return Ok(());
        }
        omtc_lib::validate_token_transport_url(&cfg.server_url_cache, "device catalog handoff")?;
        // Persist handoff intent BEFORE requesting page 1 so an interrupted
        // handoff resumes on restart instead of falling back to legacy `/ws/client`
        // (which omts already rejects with 409 after page 1 flips `catalog_on_device`).
        // Additive per-device marker never clobbers another device's state.
        add_marker_id(&pending_marker, &cfg.device_id)?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(12))
            .build()
            .map_err(|error| error.to_string())?;
        let url = format!(
            "{}/api/v1/devices/self/catalog-handoff",
            cfg.server_url_cache.trim_end_matches('/')
        );
        #[derive(Deserialize)]
        struct HandoffPage {
            sessions: Vec<LegacySessionMetadata>,
            next: Option<String>,
        }
        let mut cursor = String::new();
        let mut seen_cursors = std::collections::HashSet::new();
        let mut imported_rows = Vec::new();
        loop {
            let mut response = http
                .post(&url)
                .query(&[("after", &cursor)])
                .header("X-Device-Token", &cfg.device_token)
                .send()
                .await
                .map_err(|error| error.without_url().to_string())?;
            if !response.status().is_success() {
                let status = response.status();
                // On page 1, definitive pre-flip rejections (old 4.x omts 404,
                // rolling-upgrade gate 503, auth/method errors) mean omts never
                // flipped `catalog_on_device`; clear only this device's pending entry.
                if cursor.is_empty()
                    && matches!(status.as_u16(), 400 | 401 | 403 | 404 | 405 | 503)
                {
                    let _ = remove_marker_id(&pending_marker, &cfg.device_id);
                }
                return Err(format!("device catalog handoff returned {status}"));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| error.without_url().to_string())?
            {
                if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
                    return Err("legacy session catalog page is too large to import".into());
                }
                bytes.extend_from_slice(&chunk);
            }
            let page: HandoffPage =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            imported_rows.extend(page.sessions);
            let Some(after) = page.next else { break };
            if after.is_empty() || !seen_cursors.insert(after.clone()) {
                return Err("invalid legacy session catalog cursor".into());
            }
            cursor = after;
        }
        let mut current = self.state.lock().await;
        let _disk_lock = self.lock_disk()?;
        // Re-check inside the exclusive disk lock: if a concurrent process
        // already completed this handoff and may have already served user edits
        // (renames/groups/deletes), do NOT overwrite the catalog with stale pages.
        if marker_contains_id(&marker, &cfg.device_id) {
            *current = self.read_disk_rows()?;
            let _ = remove_marker_id(&pending_marker, &cfg.device_id);
            return Ok(());
        }
        *current = self.read_disk_rows()?;
        let mut next = current.clone();
        for item in imported_rows {
            import_legacy_row(&mut next, item);
        }
        self.save(&next)?;
        *current = next;
        add_marker_id(&marker, &cfg.device_id)?;
        let _ = remove_marker_id(&pending_marker, &cfg.device_id);
        Ok(())
    }
}
