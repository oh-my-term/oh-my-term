use crate::{auth, write_bootstrap_password_file};
use omt_common::models::{OAuthProvider, User, UserOAuthLink};

/// Move provider callbacks off legacy omts handlers and onto the trusted
/// static callback page. Only exact, deployment-owned legacy URLs are
/// rewritten; administrator-supplied callbacks on another origin are left
/// untouched.
pub(super) async fn migrate_legacy_oauth_callbacks(
    store: &omts_storage::Store,
    server_url: &str,
    url_prefix: &str,
) -> Result<usize, String> {
    let base = format!("{}{}", server_url.trim_end_matches('/'), url_prefix);
    let providers = store
        .list_oauth_providers()
        .await
        .map_err(|e| format!("could not list OAuth providers: {e}"))?;
    let mut changed = 0;

    for mut provider in providers {
        let valid_id = !provider.id.is_empty()
            && provider.id.len() <= 64
            && provider
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid_id {
            continue;
        }

        let canonical = format!("{base}/oauth-callback/{}", provider.id);
        let legacy_auth_callback = format!("{base}/auth/callback");
        let legacy_provider_callback = format!("{base}/auth/oauth/callback/{}", provider.id);
        let legacy_static_callback = format!("{base}/oauth-callback/browser/{}", provider.id);
        let is_legacy = |value: &str| {
            value == legacy_auth_callback
                || value == legacy_provider_callback
                || value == legacy_static_callback
        };

        let mut provider_changed = false;
        if is_legacy(&provider.redirect_uri) {
            provider.redirect_uri.clone_from(&canonical);
            provider_changed = true;
        }
        for target_list in [
            &mut provider.redirect_uris.browser,
            &mut provider.redirect_uris.desktop,
            &mut provider.redirect_uris.android,
        ] {
            for redirect in target_list.iter_mut() {
                if is_legacy(redirect) {
                    redirect.clone_from(&canonical);
                    provider_changed = true;
                }
            }
        }

        if provider_changed {
            // Keep the compatibility column aligned with the first browser
            // candidate when an old row had no useful value in that column.
            if provider.redirect_uri.is_empty() {
                if let Some(first) = provider.redirect_uris.browser.first() {
                    provider.redirect_uri.clone_from(first);
                }
            }
            store
                .update_oauth_provider(&provider)
                .await
                .map_err(|e| format!("could not update OAuth provider {}: {e}", provider.id))?;
            changed += 1;
        }
    }

    Ok(changed)
}

pub(super) async fn run_migration(
    store: &omts_storage::Store,
    crypto: Option<&omt_common::crypto::CryptoService>,
    feishu_app_id: &str,
    feishu_app_secret: &str,
    feishu_redirect_uri: &str,
    feishu_allowed_user: &str,
    bootstrap_password_dir: &str,
) {
    // Check if already migrated
    match store.count_users().await {
        Ok(count) if count > 0 => return,
        Err(e) => {
            tracing::error!("[MIGRATION] failed to count users: {}", e);
            return;
        }
        _ => {}
    }

    // Username for the initial admin account — env-overridable so operators
    // can match their own identity without an immediate SQL rename. Defaults
    // to "admin" for backward compatibility with existing deployments.
    let admin_username = std::env::var("SC_ADMIN_USERNAME").unwrap_or_else(|_| "admin".to_string());

    tracing::info!(
        "[MIGRATION] No users found, creating initial admin user '{}'...",
        admin_username
    );

    // Allow operators to inject the initial password out-of-band so it never
    // touches stdout/tracing. Otherwise we generate one and write it to a
    // 0600 file next to the DB BEFORE creating the user — if we cannot write
    // the file, we abort rather than leaking the plaintext via stderr (which
    // journald/docker/k8s collect alongside tracing logs). The operator can
    // recover by setting OMT_BOOTSTRAP_ADMIN_PASSWORD and retrying.
    let (password, bootstrap_file) = match std::env::var("OMT_BOOTSTRAP_ADMIN_PASSWORD") {
        Ok(p) if !p.is_empty() => (p, None),
        _ => {
            let p = auth::generate_random_password(12);
            let body = format!(
                "# oh-my-term initial admin credentials\nusername: {}\npassword: {}\n# Read this file, log in, then DELETE it.\n",
                admin_username, p
            );
            match write_bootstrap_password_file(bootstrap_password_dir, &body) {
                Ok(path) => (p, Some(path)),
                Err(e) => {
                    eprintln!(
                        "ERROR: [MIGRATION] could not write bootstrap password file: {e}. \
                         Refusing to print the password through stdout/stderr/tracing \
                         (which log shippers collect). Re-run with \
                         OMT_BOOTSTRAP_ADMIN_PASSWORD=<your-chosen-password> set, \
                         or fix the filesystem so the file can be created inside {bootstrap_password_dir:?}."
                    );
                    std::process::exit(2);
                }
            }
        }
    };
    let password_hash = match auth::hash_password(&password) {
        Ok(h) => h,
        Err(e) => {
            tracing::error!("[MIGRATION] failed to hash password: {}", e);
            return;
        }
    };
    let admin_id = auth::generate_token()[..16].to_string();
    let now = chrono::Utc::now();

    let admin = User {
        id: admin_id.clone(),
        username: admin_username.clone(),
        display_name: "Administrator".to_string(),
        email: String::new(),
        password_hash,
        role: "admin".to_string(),
        totp_secret_encrypted: String::new(),
        totp_enabled: false,
        status: "active".to_string(),
        auth_version: 0,
        created_at: now,
        updated_at: now,
        file_relay_policy: None,
        file_relay_bps: None,
        p2p_relay_deny: false,
        last_login_at: None,
        disabled_at: None,
        inactivity_exempt: false,
        pending_recovery_hint: None,
    };

    if let Err(e) = store.create_user(&admin).await {
        tracing::error!("[MIGRATION] failed to create admin user: {}", e);
        return;
    }

    // Tracing logs only ever reference *where* the password lives, never the
    // value itself. The file was already written successfully above (or the
    // operator supplied OMT_BOOTSTRAP_ADMIN_PASSWORD out-of-band) — both paths
    // keep plaintext out of stdout/stderr/tracing.
    if let Some(path) = bootstrap_file {
        tracing::warn!(
            "[MIGRATION] Created admin user '{}'. Initial password written to {} (mode 0600). Read it, log in, then DELETE the file.",
            admin_username,
            path.display()
        );
    } else {
        tracing::info!(
            "[MIGRATION] Created admin user '{}' (password supplied via OMT_BOOTSTRAP_ADMIN_PASSWORD).",
            admin_username
        );
    }

    // Create Feishu OAuth provider if configured
    if !feishu_app_id.is_empty() {
        if let Some(cs) = crypto {
            let encrypted_secret = match cs.encrypt(feishu_app_secret) {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!("[MIGRATION] failed to encrypt feishu app_secret: {}", e);
                    String::new()
                }
            };

            let provider_id = "feishu".to_string();
            let provider = OAuthProvider {
                id: provider_id.clone(),
                display_name: "Feishu".to_string(),
                provider_type: "feishu".to_string(),
                app_id: feishu_app_id.to_string(),
                app_secret_encrypted: encrypted_secret,
                redirect_uri: feishu_redirect_uri.to_string(),
                redirect_uris: omt_common::models::OAuthRedirectUris::from_legacy(
                    feishu_redirect_uri,
                ),
                native_callback_supported: false,
                native_callback_registered: false,
                enabled: true,
                config_json: "{}".to_string(),
                native_scope_confirmed: false,
                created_at: now,
                updated_at: now,
            };

            if let Err(e) = store.create_oauth_provider(&provider).await {
                tracing::error!("[MIGRATION] failed to create feishu oauth provider: {}", e);
            } else {
                tracing::info!("[MIGRATION] Created Feishu OAuth provider");

                // Link admin user to feishu if allowed_user is set
                if !feishu_allowed_user.is_empty() {
                    let link = UserOAuthLink {
                        id: auth::generate_token()[..16].to_string(),
                        user_id: admin_id.clone(),
                        provider_id,
                        external_user_id: feishu_allowed_user.to_string(),
                        external_username: admin_username.clone(),
                        created_at: now,
                    };
                    if let Err(e) = store.create_user_oauth_link(&link).await {
                        tracing::error!("[MIGRATION] failed to create feishu oauth link: {}", e);
                    } else {
                        tracing::info!(
                            "[MIGRATION] Linked admin user to Feishu open_id={}",
                            feishu_allowed_user
                        );
                    }
                }
            }
        } else {
            tracing::warn!(
                "[MIGRATION] Feishu app_id is set but crypto is not configured; skipping OAuth provider creation"
            );
        }
    }

    // Backfill user_id for existing devices/sessions/audits.
    match store.backfill_user_id(&admin_id).await {
        Ok((devices, sessions, audits)) => {
            tracing::info!(
                "[MIGRATION] Backfilled user_id for {} devices, {} sessions, {} audit entries",
                devices,
                sessions,
                audits
            );
        }
        Err(e) => {
            tracing::error!("[MIGRATION] backfill_user_id failed: {}", e);
        }
    }

    // Cleanup legacy config keys
    let _ = store.set_config("feishu_allowed_user", "").await;
    let _ = store.set_config("reg_token_hash", "").await;
    tracing::info!("[MIGRATION] Migration complete.");
}
