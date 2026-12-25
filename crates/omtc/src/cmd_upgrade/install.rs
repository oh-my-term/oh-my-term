use super::*;
use crate::device_catalog::remote_upgrade::report as report_upgrade;

/// Server-metainfo upgrade flow (default `omtc upgrade` path).
pub(super) async fn cmd_upgrade_via_metainfo(flags: &UpgradeArgs) {
    report_upgrade("checking", None);
    let (auto_yes, restart_holder, legacy_flags) =
        (flags.auto_yes, flags.restart_holder, legacy_manifest_flags(flags));
    let release_host_flag = flags.release_host.clone();
    // Sweep staging files abandoned by crashed upgrades: the fixed-name
    // `omtc.tmp` from older builds (removed unconditionally) plus
    // unique-name `<stem>.tmp.<pid>.<seq>` leftovers from current builds,
    // only when older than STALE_STAGING_AGE (a concurrent upgrade's live
    // staging file is never that old, so the sweep cannot race it).
    const STALE_STAGING_AGE: std::time::Duration = std::time::Duration::from_secs(3600);
    if let Ok(exe) = std::env::current_exe() {
        let legacy_tmp = exe.parent().map(|d| d.join("omtc.tmp"));
        if let Some(tmp) = legacy_tmp.filter(|t| t.exists()) {
            match std::fs::remove_file(&tmp) {
                Ok(()) => println!("[upgrade] removed stale staging file {}", tmp.display()),
                Err(e) => eprintln!(
                    "[upgrade] note: could not remove stale {}: {e}",
                    tmp.display()
                ),
            }
        }
        if let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) {
            let prefix = format!("{}.tmp.", stem.to_string_lossy());
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.filter_map(|e| e.ok()) {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if !name.starts_with(&prefix) {
                        continue;
                    }
                    let stale = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|m| m.elapsed().ok())
                        .is_some_and(|age| age >= STALE_STAGING_AGE);
                    if stale {
                        match std::fs::remove_file(entry.path()) {
                            Ok(()) => println!("[upgrade] removed stale staging file {name}"),
                            Err(e) => {
                                eprintln!("[upgrade] note: could not remove stale {name}: {e}")
                            }
                        }
                    }
                }
            }
        }
    }
    if legacy_flags {
        eprintln!(
            "[upgrade] note: --no-release-fallback / --yes-i-know-release-host are \
             legacy manifest-path flags; this metainfo path has no canonical \
             fallback and no trust-anchor prompt to skip."
        );
    }
    // 1. Resolve the upgrade channel + server URL from client.conf or env.
    //    `release_host` (written by the installer / --release-host /
    //    SC_RELEASE_HOST) selects the flat release channel (GitHub by
    //    default); without it the legacy server channel (`server_url_cache`,
    //    `/dist` layout) is kept, so installs that predate the channel key
    //    never move on their own.
    let cfg = omtc_lib::config::ClientConfig::load_from_env().or_else(|| {
        let path = omtc_lib::config::ClientConfig::default_config_path();
        omtc_lib::config::ClientConfig::load(&path).ok()
    });
    // The release channel is resolved from its own sources, NOT from the
    // merged config: an env snapshot (`SC_SERVER_URL`) must not shadow a
    // channel recorded on disk. Precedence: --release-host flag >
    // SC_RELEASE_HOST > client.conf::release_host > legacy server channel.
    // The release channel is self-sufficient — it does not need the
    // registered omts URL, which is only the base of the server channel.
    let flag_channel = release_host_flag;
    let env_channel = std::env::var("SC_RELEASE_HOST").ok();
    let disk_channel = {
        let path = omtc_lib::config::ClientConfig::default_config_path();
        omtc_lib::config::ClientConfig::load(&path)
            .ok()
            .and_then(|c| c.release_host)
    };
    let nonempty = |s: Option<&String>| s.is_some_and(|v| !v.trim().is_empty());
    let has_explicit_release_host =
        nonempty(flag_channel.as_ref()) || nonempty(env_channel.as_ref()) || nonempty(disk_channel.as_ref());

    let platform = omt_common::metainfo::Metainfo::current_platform();

    // Resolve the release pubkey recorded at installation. metainfo v2 embeds
    // inline-signed per-binary manifests, and we MUST verify the signature
    // before trusting the sha256 we check the binary against.
    let config_path = omtc_lib::config::ClientConfig::default_config_path();
    let (release_pubkey_raw, release_pubkey_b64) = match resolve_release_pubkey(&config_path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[upgrade] could not resolve release pubkey: {e}");
            std::process::exit(1);
        }
    };

    // Built-in official release mirrors raced concurrently when release_host is unset.
    // `OMT_UPGRADE_MIRRORS` allows tests/operators to override (`label=url,...`) or disable (`off`).
    const BUILTIN_UPGRADE_MIRRORS: [(&str, &str); 3] = [
        (
            "github",
            "https://github.com/oh-my-term/release-omtc/releases/latest/download",
        ),
        (
            "gitee",
            "https://gitee.com/oh-my-term/release-omtc/releases/download/latest",
        ),
        (
            "gh-proxy",
            "https://gh-proxy.com/https://github.com/oh-my-term/release-omtc/releases/latest/download",
        ),
    ];

    let mirrors: Vec<(String, String)> = match std::env::var("OMT_UPGRADE_MIRRORS") {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("off")
                || trimmed.eq_ignore_ascii_case("none")
            {
                Vec::new()
            } else {
                trimmed
                    .split(',')
                    .enumerate()
                    .filter_map(|(idx, part)| {
                        let p = part.trim();
                        if p.is_empty() {
                            return None;
                        }
                        if let Some((lbl, url)) = p.split_once('=') {
                            let u = url.trim().trim_end_matches('/');
                            if u.is_empty() {
                                None
                            } else {
                                Some((lbl.trim().to_string(), u.to_string()))
                            }
                        } else {
                            Some((format!("mirror-{}", idx + 1), p.trim_end_matches('/').to_string()))
                        }
                    })
                    .collect()
            }
        }
        Err(_) => BUILTIN_UPGRADE_MIRRORS
            .iter()
            .map(|(l, u)| ((*l).to_string(), (*u).to_string()))
            .collect(),
    };

    let versioned = |base: String| match &flags.target {
        Some(v) => omt_common::metainfo::release_channel_for_version(&base, v)
            .expect("validated version"),
        None => base,
    };
    let (channel_base, layout, channel_source, plan) = if !has_explicit_release_host && !mirrors.is_empty() {
        let names: Vec<&str> = mirrors.iter().map(|(l, _)| l.as_str()).collect();
        eprintln!(
            "[upgrade] release_host unset; racing built-in mirrors concurrently ({})...",
            names.join(", ")
        );
        let mut set = tokio::task::JoinSet::new();
        for (label, base) in mirrors {
            let base = versioned(base);
            let target = flags.target.clone();
            let opts = omtc_lib::metainfo_upgrade::MetainfoUpgradeOpts {
                channel_base: base.clone(),
                artifact_layout: omtc_lib::metainfo_upgrade::ArtifactLayout::Flat,
                current_version: current_client_version(),
                platform: platform.clone(),
                release_pubkey_b64: release_pubkey_b64.clone(),
            };
            set.spawn(async move {
                let started = std::time::Instant::now();
                let res = tokio::task::spawn_blocking(move || {
                    let src = omtc_lib::updater::ReqwestSource::new(std::time::Duration::from_secs(20));
                    omtc_lib::metainfo_upgrade::plan_metainfo_target(&opts, &src, target.as_deref())
                })
                .await;
                let elapsed_ms = started.elapsed().as_millis();
                (label, base, elapsed_ms, res)
            });
        }
        let mut winner = None;
        let mut best_non_upgrade: Option<(String, String, u128, omtc_lib::metainfo_upgrade::MetainfoDecision)> = None;
        let mut mirror_errors: Vec<String> = Vec::new();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((label, base, elapsed_ms, Ok(Ok(plan)))) => {
                    if matches!(plan, omtc_lib::metainfo_upgrade::MetainfoDecision::UpgradeAvailable { .. }) {
                        eprintln!(
                            "[upgrade] fastest mirror with update: {label} ({elapsed_ms}ms) -> {base}"
                        );
                        winner = Some((
                            base,
                            omtc_lib::metainfo_upgrade::ArtifactLayout::Flat,
                            format!("auto mirror ({label})"),
                            plan,
                        ));
                        set.abort_all();
                        break;
                    }
                    // A fast stale mirror reporting UpToDate/Ahead/Unknown must not
                    // hide a newly published release on another mirror — keep waiting
                    // for all remaining mirrors (each bounded by its own request timeout)
                    // and short-circuit immediately if any reports UpgradeAvailable.
                    if best_non_upgrade.is_none() {
                        best_non_upgrade = Some((label, base, elapsed_ms, plan));
                    }
                }
                Ok((label, _base, _ms, Ok(Err(err)))) => {
                    mirror_errors.push(format!("{label}: {err}"));
                }
                Ok((label, _base, _ms, Err(err))) => {
                    mirror_errors.push(format!("{label}: task join error: {err}"));
                }
                Err(err) => {
                    mirror_errors.push(format!("mirror task error: {err}"));
                }
            }
        }
        if winner.is_none()
            && let Some((label, base, elapsed_ms, plan)) = best_non_upgrade
        {
            eprintln!(
                "[upgrade] fastest mirror responded: {label} ({elapsed_ms}ms) -> {base}"
            );
            winner = Some((
                base,
                omtc_lib::metainfo_upgrade::ArtifactLayout::Flat,
                format!("auto mirror ({label})"),
                plan,
            ));
        }
        if let Some(w) = winner {
            w
        } else if let Some(target) = &flags.target {
            eprintln!("[upgrade] no mirror supplied a valid signed upgrade to {target}");
            std::process::exit(1);
        } else {
            let legacy_server = cfg
                .as_ref()
                .map(|c| c.server_url_cache.trim().trim_end_matches('/').to_string())
                .unwrap_or_default();
            if legacy_server.is_empty() {
                eprintln!("[upgrade] all built-in mirrors failed:");
                for err in &mirror_errors {
                    eprintln!("  - {err}");
                }
                eprintln!("[upgrade] re-run `omtc upgrade` or pass `--release-host <url>`.");
                std::process::exit(1);
            }
            eprintln!(
                "[upgrade] all built-in mirrors failed ({}); falling back to server channel (release_host unset): {legacy_server}",
                mirror_errors.join("; ")
            );
            let opts = omtc_lib::metainfo_upgrade::MetainfoUpgradeOpts {
                channel_base: legacy_server.clone(),
                artifact_layout: omtc_lib::metainfo_upgrade::ArtifactLayout::Dist,
                current_version: current_client_version(),
                platform: platform.clone(),
                release_pubkey_b64: release_pubkey_b64.clone(),
            };
            let target = flags.target.clone();
            let plan_opts = opts.clone();
            let plan = match tokio::task::spawn_blocking(move || {
                let src = omtc_lib::updater::ReqwestSource::new(std::time::Duration::from_secs(30));
                omtc_lib::metainfo_upgrade::plan_metainfo_target(&plan_opts, &src, target.as_deref())
            })
            .await
            {
                Ok(Ok(p)) => p,
                Ok(Err(e)) => {
                    eprintln!("[upgrade] could not fetch {legacy_server}/metainfo.json: {e}");
                    print_rate_limit_hint(&e);
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("[upgrade] join task failed: {e}");
                    std::process::exit(1);
                }
            };
            (
                legacy_server,
                omtc_lib::metainfo_upgrade::ArtifactLayout::Dist,
                "server channel (release_host unset)".to_string(),
                plan,
            )
        }
    } else if !has_explicit_release_host {
        let legacy_server = cfg
            .as_ref()
            .map(|c| c.server_url_cache.trim().trim_end_matches('/').to_string())
            .unwrap_or_default();
        if legacy_server.is_empty() {
            eprintln!("[upgrade] no mirrors enabled and no server_url_cache configured; pass `--release-host <url>`.");
            std::process::exit(1);
        }
        eprintln!("[upgrade] checking server channel (release_host unset): {legacy_server}");
        let opts = omtc_lib::metainfo_upgrade::MetainfoUpgradeOpts {
            channel_base: legacy_server.clone(),
            artifact_layout: omtc_lib::metainfo_upgrade::ArtifactLayout::Dist,
            current_version: current_client_version(),
            platform: platform.clone(),
            release_pubkey_b64: release_pubkey_b64.clone(),
        };
        let target = flags.target.clone();
        let plan_opts = opts.clone();
        let plan = match tokio::task::spawn_blocking(move || {
            let src = omtc_lib::updater::ReqwestSource::new(std::time::Duration::from_secs(30));
            omtc_lib::metainfo_upgrade::plan_metainfo_target(&plan_opts, &src, target.as_deref())
        })
        .await
        {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => {
                eprintln!("[upgrade] could not fetch {legacy_server}/metainfo.json: {e}");
                print_rate_limit_hint(&e);
                std::process::exit(1);
            }
            Err(e) => {
                eprintln!("[upgrade] join task failed: {e}");
                std::process::exit(1);
            }
        };
        (
            legacy_server,
            omtc_lib::metainfo_upgrade::ArtifactLayout::Dist,
            "server channel (release_host unset)".to_string(),
            plan,
        )
    } else {
        let override_channel = flag_channel.clone().or(env_channel.clone());
        let (channel_base, layout) = omtc_lib::metainfo_upgrade::upgrade_channel_from_sources(
            override_channel.as_deref(),
            disk_channel.as_deref(),
            cfg.as_ref()
                .map(|c| c.server_url_cache.as_str())
                .unwrap_or(""),
        );
        if channel_base.is_empty() {
            eprintln!(
                "[upgrade] no upgrade channel configured: client.conf has neither\n\
                 [upgrade] release_host nor server_url_cache. Run `omtc register` first."
            );
            std::process::exit(1);
        }
        let channel_base = versioned(channel_base);
        let channel_source = if flag_channel.is_some() {
            "--release-host flag".to_string()
        } else if nonempty(env_channel.as_ref()) {
            "SC_RELEASE_HOST".to_string()
        } else {
            "client.conf release_host".to_string()
        };
        let metainfo_url = format!("{channel_base}/metainfo.json");
        let opts = omtc_lib::metainfo_upgrade::MetainfoUpgradeOpts {
            channel_base: channel_base.clone(),
            artifact_layout: layout,
            current_version: current_client_version(),
            platform: platform.clone(),
            release_pubkey_b64: release_pubkey_b64.clone(),
        };
        let target = flags.target.clone();
        let plan_opts = opts.clone();
        let plan = match tokio::task::spawn_blocking(move || {
            let src = omtc_lib::updater::ReqwestSource::new(std::time::Duration::from_secs(30));
            omtc_lib::metainfo_upgrade::plan_metainfo_target(&plan_opts, &src, target.as_deref())
        })
        .await
        {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => {
                eprintln!("[upgrade] could not fetch {metainfo_url}: {e}");
                eprintln!("[upgrade] upgrade channel: {channel_base} ({channel_source}).");
                eprintln!(
                    "[upgrade] re-run `omtc upgrade` to retry, or fix client.conf::release_host \
                     (see docs/deploy-omtc.md)."
                );
                print_rate_limit_hint(&e);
                std::process::exit(1);
            }
            Err(e) => {
                eprintln!("[upgrade] join task failed: {e}");
                std::process::exit(1);
            }
        };
        (channel_base, layout, channel_source, plan)
    };
    let _ = layout;

    use omtc_lib::metainfo_upgrade::MetainfoDecision;
    let (from, to, project_version, download_url, manifest_url, sha256) = match plan {
        MetainfoDecision::UpToDate(v) => {
            report_upgrade("current", None);
            println!("Already up to date (client {v}, {channel_source} reports same).");
            say_restart_holder_did_nothing(restart_holder);
            // The binary swap that brought THIS version in was driven by the
            // PREVIOUS binary's migrate code, which predates the gitea#29
            // launcher retirement — so the scheduled task may still point at
            // the retired launcher even though this binary is current. Run
            // the idempotent migration here (a re-upgrade of an already
            // current binary is exactly the retry path) before returning.
            crate::autostart::migrate_legacy_spelling();
            return;
        }
        MetainfoDecision::Ahead { current, published } => {
            report_upgrade("current", None);
            println!(
                "Local client {current} is newer than the build {channel_source} publishes \
                 ({published}). No downgrade performed."
            );
            // Same convergence point as UpToDate above: a binary newer than
            // the server's (manually staged, or the server rolled back)
            // may still carry a pre-gitea#29 scheduled task from whatever
            // placed it — run the idempotent migration before returning.
            crate::autostart::migrate_legacy_spelling();
            say_restart_holder_did_nothing(restart_holder);
            return;
        }
        MetainfoDecision::Unknown { current, published } => {
            eprintln!(
                "[upgrade] could not compare versions (current={current}, published={published}) \
                 from {channel_source}. Aborting."
            );
            std::process::exit(1);
        }
        MetainfoDecision::UpgradeAvailable {
            from,
            to,
            project_version,
            download_url,
            manifest_url,
            sha256,
            size: _,
        } => (
            from,
            to,
            project_version,
            download_url,
            manifest_url,
            sha256,
        ),
    };

    // 3. Prompt for confirmation (unless --yes).
    println!("{channel_source} advertises a new omtc build (channel: {channel_base}):");
    println!("  current: {from}");
    println!("  new:     {to}   (project {project_version})");
    println!("  source:  {download_url}");
    if !auto_yes {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let confirmed = omtc_lib::metainfo_upgrade::prompt_yes_no(
            "Apply upgrade now?",
            stdin.lock(),
            stdout.lock(),
        )
        .unwrap_or(false);
        if !confirmed {
            println!("Aborted (no changes).");
            say_restart_holder_did_nothing(restart_holder);
            return;
        }
    }

    // 4. Verify inline-signed manifest, then download + sha256-verify binary
    //    (blocking). Manifest signature is verified BEFORE we trust the
    //    sha256 we'll use to check the binary.
    let mf_url = manifest_url.clone();
    let dl_url = download_url.clone();
    let want_sha = sha256.clone();
    let pk_b64 = release_pubkey_b64.clone();
    let expected_version = to.clone();
    report_upgrade("downloading", None);
    let current_version_for_manifest = from.clone();
    println!("[upgrade] downloading {dl_url}");
    let verified_manifest = match tokio::task::spawn_blocking(move || {
        let src = omtc_lib::updater::ReqwestSource::new(std::time::Duration::from_secs(120));
        let verified_manifest = omtc_lib::metainfo_upgrade::fetch_and_verify_manifest_details(
            &src,
            &mf_url,
            &pk_b64,
            &want_sha,
            &expected_version,
            &current_version_for_manifest,
        )?;
        let binary_bytes = omtc_lib::metainfo_upgrade::fetch_and_verify_binary(
            &src,
            &dl_url,
            &verified_manifest.sha256,
        )?;
        Ok::<_, omtc_lib::updater::UpdateError>((verified_manifest, binary_bytes))
    })
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            eprintln!("[upgrade] download/verify failed: {e}");
            // The channel may have moved to a newer release between the
            // metainfo fetch and the artifact download (404 on the versioned
            // asset): a re-run re-resolves `latest` and re-verifies from the
            // top. Never retry the stale asset or widen the checks.
            eprintln!("[upgrade] retry the same command to re-resolve the channel (nothing was changed).");
            print_rate_limit_hint(&e);
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("[upgrade] join task failed: {e}");
            std::process::exit(1);
        }
    };
    let (verified_manifest, binary_bytes) = verified_manifest;

    // 5. Locate the on-disk binary.
    let exec_path = match std::env::current_exe() {
        Ok(p) => std::fs::canonicalize(p).unwrap_or_default(),
        Err(e) => {
            eprintln!("[upgrade] cannot find executable: {e}");
            std::process::exit(1);
        }
    };
    if let Ok(current_bytes) = std::fs::read(&exec_path)
        && current_bytes == binary_bytes
    {
        println!("On-disk bytes already match server build {to}; no swap needed.");
        report_upgrade("current", None);
        // Still run the (idempotent) autostart migration — a device that was
        // updated by hand (binary copied, no upgrade flow) never migrated.
        crate::autostart::migrate_legacy_spelling();
        say_restart_holder_did_nothing(restart_holder);
        return;
    }

    // 6. Atomic swap.
    let success_msg = format!("Updated omtc {from} → {to} (project {project_version}).");
    report_upgrade("installing", None);
    apply_binary_swap_or_exit(&exec_path, &binary_bytes, &success_msg);
    report_upgrade("activating", Some(&to));

    let current_pubkey = match resolve_release_pubkey(&config_path) {
        Ok((pk, _)) => pk,
        Err(_) => release_pubkey_raw,
    };
    if verified_manifest.next_pubkey != current_pubkey
        && let Err(e) = update_config_pubkey(&config_path, &verified_manifest.next_pubkey_b64)
    {
        eprintln!(
            "[upgrade] WARN: could not update client.conf::release_pubkey_b64 \
             after key rotation: {e}"
        );
    }

    // 7. One-shot autostart migration: entries written before 3.43.0 exec
    //    `omtc terminal daemon`, a spelling this binary no longer accepts —
    //    rewrite them to `omtc start` so the next reboot still brings the
    //    device online. Runs BEFORE the runtime swap because that step has
    //    early-return paths.
    crate::autostart::migrate_legacy_spelling();

    // 8. Restart holder if its protocol changed; trigger transport takeover.
    finish_runtime_swap(maybe_restart_holder_and_takeover(&exec_path, restart_holder));
    report_upgrade("installed", Some(&to));
}

#[cfg(windows)]
pub(super) fn windows_move(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let from: Vec<_> = from.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<_> = to.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both buffers are live, NUL-terminated paths. Never overwrite a
    // concurrent installation during promotion or rollback.
    if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(super) fn windows_swap_aside(
    exe: &std::path::Path,
    staged: &std::path::Path,
    mut move_file: impl FnMut(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) -> Result<std::path::PathBuf, String> {
    let mut rename = |from: &std::path::Path, to: &std::path::Path| {
        for delay in [40, 100, 200, 400] {
            match move_file(from, to) {
                Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                }
                result => return result,
            }
        }
        move_file(from, to)
    };
    let mut backup = exe.with_extension("old.exe");
    // A previous holder can still have the standard backup mapped. Reclaim
    // it when possible, otherwise reserve a distinct name for this upgrade.
    if let Err(e) = std::fs::remove_file(&backup)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        backup = staged.with_extension("old.exe");
    }
    rename(exe, &backup).map_err(|e| {
        format!("could not move running executable to {}: {e}", backup.display())
    })?;
    if let Err(e) = rename(staged, exe) {
        let rollback = match rename(&backup, exe) {
            Ok(()) => "previous executable restored".to_owned(),
            Err(err) => format!("rollback failed: {err}; previous executable at {}", backup.display()),
        };
        return Err(format!("could not install {}: {e}; {rollback}", staged.display()));
    }
    Ok(backup)
}

/// Atomic swap of the running binary. Exits the process with code 1 on
/// unrecoverable failure. Shared by both upgrade paths.
fn apply_binary_swap_or_exit(
    exec_path: &std::path::Path,
    binary_bytes: &[u8],
    success_message: &str,
) {
    // Unique tmp name (pid + in-process sequence): a crashed leftover can
    // never collide with THIS run's file, and the legacy fixed-name
    // `omtc.tmp` cleanup elsewhere can never delete a concurrent
    // upgrade's staging file (4.2.32 audit quality items).
    static SWAP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = SWAP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = exec_path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
    if let Err(e) = std::fs::write(&tmp_path, binary_bytes) {
        let _ = std::fs::remove_file(&tmp_path); // clear any partial staging bytes
        eprintln!("[self-update] write failed: {e}");
        std::process::exit(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755))
        {
            let _ = std::fs::remove_file(&tmp_path);
            eprintln!("[self-update] chmod failed: {e}");
            std::process::exit(1);
        }
        // Flush the staged bytes (after the mode is final) so a power cut
        // after the rename cannot leave a truncated binary behind.
        if let Err(e) = std::fs::File::open(&tmp_path).and_then(|f| f.sync_all()) {
            let _ = std::fs::remove_file(&tmp_path);
            eprintln!("[self-update] fsync failed: {e}");
            std::process::exit(1);
        }
    }
    let rename_ok = match std::fs::rename(&tmp_path, exec_path) {
        Ok(()) => {
            // Persist the rename itself before declaring success.
            #[cfg(unix)]
            {
                // The swap IS in effect; durability warnings must not be
                // silent, but neither fails the upgrade.
                let dir_sync = match exec_path.parent().map(std::fs::File::open) {
                    Some(Ok(dir)) => dir.sync_all().err(),
                    Some(Err(e)) => Some(e),
                    None => None,
                };
                if let Some(e) = dir_sync {
                    eprintln!("[self-update] warning: directory fsync failed: {e}");
                }
            }
            println!("{success_message}");
            true
        }
        Err(_first_err) => {
            #[cfg(windows)]
            {
                match windows_swap_aside(exec_path, &tmp_path, windows_move) {
                    Ok(backup) => {
                        println!("{success_message} (previous binary: {})", backup.display());
                        true
                    }
                    Err(error) => {
                        let _ = std::fs::remove_file(&tmp_path);
                        eprintln!("[self-update] replace {} failed: {_first_err}; {error}", exec_path.display());
                        false
                    }
                }
            }
            #[cfg(unix)]
            {
                let _ = std::fs::remove_file(&tmp_path);
                eprintln!("[self-update] rename failed: {_first_err}");
                false
            }
            #[cfg(not(any(unix, windows)))]
            {
                false
            }
        }
    };
    if !rename_ok {
        std::process::exit(1);
    }
}

/// One-line advice for the shared-host failure modes of the default channel
/// (GitHub release assets): 403/429 mean rate limiting or network policy, not
/// corruption — the fix is waiting/retrying, not lowering any check.
fn print_rate_limit_hint(err: &omtc_lib::updater::UpdateError) {
    let msg = err.to_string();
    if msg.contains("HTTP 403") || msg.contains("HTTP 429") {
        eprintln!(
            "[upgrade] hint: HTTP 403/429 from a shared release host usually means \
             rate limiting or a blocked network — retry later or point \
             client.conf::release_host at a mirror."
        );
    }
}

/// Load the release pubkey recorded at installation from `client.conf`.
/// Returns `(decoded_32_bytes, base64_string)`.
fn resolve_release_pubkey(config_path: &std::path::Path) -> Result<([u8; 32], String), String> {
    // An existing-but-unreadable config is an error, not "no pin" —
    // defaulting here masked the real failure (F-2 slow batch).
    let cfg = omtc_lib::config::ClientConfig::load_or_absent(config_path)?;
    if let Some(bytes) = cfg.decoded_release_pubkey()? {
        return Ok((bytes, cfg.release_pubkey_b64.clone().unwrap_or_default()));
    }

    Err(format!(
        "release_pubkey_b64 missing from {}; rerun the trusted setup-token installer, \
         or run `omtc init --release-pubkey <base64>` with the release key \
         from a trusted deployment channel before upgrading",
        config_path.display()
    ))
}

/// Rewrite `client.conf::release_pubkey_b64` to the rotated-to pubkey after a
/// verified `next_pubkey` rotation.
fn update_config_pubkey(config_path: &std::path::Path, new_b64: &str) -> Result<(), String> {
    // Read-modify-write: a read failure must ABORT the rotation, not save
    // a defaults-derived config that wipes the device identity and every
    // other recorded field (F-2 slow batch).
    let mut cfg = omtc_lib::config::ClientConfig::load_or_absent(config_path)?;
    cfg.release_pubkey_b64 = Some(new_b64.to_string());
    cfg.save(config_path)
}

pub(super) async fn cmd_upgrade_from_manifest(flags: &UpgradeArgs) {
    // The flags come from the one parser at the entry (`parse_upgrade_args`);
    // this path asks nothing that `--yes` would skip.
    let restart_holder = flags.restart_holder;
    let release_host_override: Option<String> = flags.release_host.clone();
    let disable_fallback = flags.no_release_fallback;
    let auto_yes_release_host = flags.yes_i_know_release_host; // tests only

    eprintln!(
        "[self-update] NOTE: --from-manifest uses the LEGACY bare-binary layout \
         (omtc-<os>-<arch> + omtc-<os>-<arch>.manifest.json at the channel \
         root). Modern flat channels publish versioned .gz artifacts consumed \
         via `omtc upgrade` instead; if this run fails with HTTP 404, the \
         channel does not carry the bare pair."
    );

    // 1. Load override state and the persistent release-host preference from
    // client.conf (a durable user intent — used without a confirmation
    // prompt, unlike a one-shot --release-host flag).
    let state_path = omtc_lib::updater::OverrideState::default_path();
    let mut state = match omtc_lib::updater::OverrideState::load_from(&state_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[self-update] ERROR: load overrides: {e}");
            std::process::exit(1);
        }
    };
    let default_host = omt_common::release_key::DEFAULT_RELEASE_HOST;
    let config_path = omtc_lib::config::ClientConfig::default_config_path();
    let config_pref = omtc_lib::config::ClientConfig::load(&config_path)
        .ok()
        .and_then(|c| c.release_host);
    // Same per-process override the metainfo path honors, so both upgrade
    // paths can't disagree about the channel — `effective_release_host` is
    // THE shared selection rule (env > disk, blank = unset, and the official
    // default host is a legitimate explicit choice, not filtered out).
    let env_pref = std::env::var("SC_RELEASE_HOST").ok();
    let persistent_pref = omtc_lib::metainfo_upgrade::effective_release_host(
        env_pref.as_deref(),
        config_pref.as_deref(),
    );

    // 2. Resolve release_host, prompting+persisting confirmation if overridden.
    // Precedence: --release-host flag > SC_RELEASE_HOST / client.conf
    // release_host > default.
    if let Some(pref) = persistent_pref.as_deref()
        && release_host_override.is_some()
        && release_host_override.as_deref() != Some(pref)
    {
        eprintln!(
            "[self-update] NOTE: --release-host overrides the recorded release_host preference: {pref}"
        );
    }
    let effective_host = match release_host_override.as_deref() {
        Some(url) if url == default_host => default_host.to_string(),
        Some(url) => {
            if !state.is_release_host_confirmed(url) {
                if auto_yes_release_host {
                    state.confirm_release_host(url);
                } else {
                    let stdin = std::io::stdin();
                    let stderr = std::io::stderr();
                    let confirmed = omtc_lib::updater::prompt_confirm_override(
                        url,
                        "--release-host",
                        stdin.lock(),
                        stderr.lock(),
                    )
                    .unwrap_or(false);
                    if !confirmed {
                        eprintln!("[self-update] override not confirmed; aborting.");
                        std::process::exit(1);
                    }
                    state.confirm_release_host(url);
                }
                if let Err(e) = state.save_to(&state_path) {
                    eprintln!("[self-update] WARN: could not persist override: {e}");
                }
            }
            url.to_string()
        }
        None => match persistent_pref.as_deref() {
            Some(pref) => {
                if env_pref.as_deref() == Some(pref) {
                    eprintln!("[self-update] using release_host from SC_RELEASE_HOST: {pref}");
                } else {
                    eprintln!("[self-update] using release_host from client.conf: {pref}");
                }
                pref.to_string()
            }
            None => default_host.to_string(),
        },
    };

    // 3. Prompt for --no-release-fallback the first time.
    if disable_fallback && !state.no_fallback_confirmed {
        if auto_yes_release_host {
            state.confirm_no_fallback();
        } else {
            let stdin = std::io::stdin();
            let stderr = std::io::stderr();
            let confirmed = omtc_lib::updater::prompt_confirm_override(
                "(disables canonical fallback)",
                "--no-release-fallback",
                stdin.lock(),
                stderr.lock(),
            )
            .unwrap_or(false);
            if !confirmed {
                eprintln!("[self-update] --no-release-fallback not confirmed; aborting.");
                std::process::exit(1);
            }
            state.confirm_no_fallback();
        }
        if let Err(e) = state.save_to(&state_path) {
            eprintln!("[self-update] WARN: could not persist override: {e}");
        }
    }

    // 4. Compute binary name.
    let os_name = std::env::consts::OS;
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    let binary_name = if os_name == "windows" {
        format!("omtc-{}-{}.exe", os_name, arch)
    } else {
        format!("omtc-{}-{}", os_name, arch)
    };

    // 4a. Resolve the release pubkey recorded at installation.
    let (release_pubkey, _release_pubkey_b64) = match resolve_release_pubkey(&config_path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[self-update] ERROR: {e}");
            std::process::exit(1);
        }
    };

    // 5. Run the verification pipeline.
    let opts = omtc_lib::updater::UpdateOpts {
        current_version: omt_common::version::CLIENT_BUILD.to_string(),
        release_host: effective_host.clone(),
        canonical_fallback: omt_common::release_key::CANONICAL_FALLBACK_URL.to_string(),
        allow_fallback: !disable_fallback,
        binary_name,
        release_pubkey,
    };

    let outcome = match tokio::task::spawn_blocking(move || {
        let src = omtc_lib::updater::ReqwestSource::new(std::time::Duration::from_secs(120));
        omtc_lib::updater::run_update(&opts, &src)
    })
    .await
    {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            eprintln!("[self-update] ERROR: {e}");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("[self-update] ERROR: join task failed: {e}");
            std::process::exit(1);
        }
    };

    // 6. Compare to current binary; skip if identical.
    let exec_path = match std::env::current_exe() {
        Ok(p) => std::fs::canonicalize(p).unwrap_or_default(),
        Err(e) => {
            eprintln!("[self-update] cannot find executable: {e}");
            std::process::exit(1);
        }
    };
    if let Ok(current_bytes) = std::fs::read(&exec_path)
        && current_bytes == outcome.binary_bytes
    {
        println!(
            "Already up to date (manifest version {} ≡ on-disk bytes)",
            outcome.manifest.version
        );
        say_restart_holder_did_nothing(restart_holder);
        return;
    }

    // 7. Atomic swap (shared with metainfo path).
    let success_msg = format!(
        "Updated to {}{}",
        outcome.manifest.version,
        if outcome.used_fallback {
            " [via canonical fallback — investigate your release_host]"
        } else {
            ""
        }
    );
    apply_binary_swap_or_exit(&exec_path, &outcome.binary_bytes, &success_msg);

    // 8. After a successful verified update, record the manifest's
    //    `next_pubkey` as the new trust anchor in
    //    `client.conf::release_pubkey_b64`. This is how in-band key rotation completes:
    //    a manifest signed by the CURRENT key announces the NEXT key; after
    //    verification, we adopt it.
    let rotated_pubkey = match outcome.manifest.decoded_next_pubkey() {
        Ok(pk) => pk,
        Err(e) => {
            eprintln!(
                "[self-update] WARN: could not decode next_pubkey from manifest \
                 ({e}); keeping previous trust anchor."
            );
            release_pubkey
        }
    };
    if rotated_pubkey != release_pubkey
        && let Err(e) = update_config_pubkey(&config_path, &outcome.manifest.next_pubkey)
    {
        eprintln!(
            "[self-update] WARN: could not update client.conf::release_pubkey_b64 \
             after key rotation: {e}"
        );
    }

    // 9. Restart holder if protocol changed; takeover transport.
    finish_runtime_swap(maybe_restart_holder_and_takeover(&exec_path, restart_holder));
}
