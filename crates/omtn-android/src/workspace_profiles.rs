use serde::{Deserialize, Serialize};

use crate::omtn_workspace;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Account {
    pub id: String,
    pub name: String,
    pub web_base_url: String,
    user_id: String,
    pub role: String,
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Serialize)]
pub struct AccountView {
    id: String,
    name: String,
    web_base_url: String,
    role: String,
    needs_sign_in: bool,
}

impl From<Account> for AccountView {
    fn from(account: Account) -> Self {
        Self {
            id: account.id,
            name: account.name,
            web_base_url: account.web_base_url,
            role: account.role,
            needs_sign_in: account.token.is_none(),
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
const ACCOUNTS: &str = "workspace_accounts";
#[cfg(any(target_os = "android", target_os = "ios"))]
static ACCOUNTS_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(any(target_os = "android", target_os = "ios"))]
fn load() -> Result<Vec<Account>, String> {
    match crate::storage::get_secret(ACCOUNTS).map_err(|error| error.to_string())? {
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
        None => Ok(Vec::new()),
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn load() -> Result<Vec<Account>, String> {
    Ok(Vec::new())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn update<T>(change: impl FnOnce(&mut Vec<Account>) -> Result<T, String>) -> Result<T, String> {
    let _guard = ACCOUNTS_WRITE.lock().map_err(|error| error.to_string())?;
    let mut accounts = load()?;
    let result = change(&mut accounts)?;
    let bytes = serde_json::to_vec(&accounts).map_err(|error| error.to_string())?;
    crate::storage::set_secret(ACCOUNTS, &bytes).map_err(|error| error.to_string())?;
    Ok(result)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn update<T>(_change: impl FnOnce(&mut Vec<Account>) -> Result<T, String>) -> Result<T, String> {
    Err("profile storage is available on mobile only".into())
}

// Older mobile installs have a first account in the workspace WebView's
// storage. Move its credential out before the draft pins a different server
// in that WebView. The draft never receives the old account credential.
#[cfg(any(target_os = "android", target_os = "ios"))]
const LEGACY_AUTH_STASH: &str = "workspace_legacy_auth_stash";

#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn stash_legacy_auth(token: String) -> Result<(), String> {
    let Some(root) = crate::mobile_legacy_account_url() else {
        return Ok(());
    };
    if token.is_empty() || token.len() > 8192 {
        return Err("invalid legacy account credential".into());
    }
    let bytes = serde_json::to_vec(&(root, token)).map_err(|error| error.to_string())?;
    crate::storage::set_secret(LEGACY_AUTH_STASH, &bytes).map_err(|error| error.to_string())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn forget_legacy_auth() -> Result<(), String> {
    crate::storage::remove_secret(LEGACY_AUTH_STASH).map_err(|error| error.to_string())
}

#[tauri::command]
pub fn mobile_profile_restore_legacy_auth(
    window: tauri::WebviewWindow,
    acknowledged: bool,
) -> Result<Option<String>, String> {
    require_workspace(&window)?;
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = acknowledged;
        Ok(None)
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        if acknowledged {
            forget_legacy_auth()?;
            return Ok(None);
        }
        let Some(bytes) =
            crate::storage::get_secret(LEGACY_AUTH_STASH).map_err(|error| error.to_string())?
        else {
            return Ok(None);
        };
        let (root, token): (String, String) =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if crate::mobile_legacy_account_url().as_deref() != Some(&root) {
            forget_legacy_auth()?;
            return Ok(None);
        }
        Ok(Some(token))
    }
}

pub(crate) fn account(id: &str) -> Result<Account, String> {
    load()?
        .into_iter()
        .find(|account| account.id == id)
        .ok_or("profile not found".into())
}

pub(crate) fn require_workspace(window: &tauri::WebviewWindow) -> Result<(), String> {
    let url = window.url().map_err(|error| error.to_string())?;
    let is_terminal = url.as_str().split('?').next()
        == Some(&format!("{}/terminal.html", crate::local_omta_origin()));
    if window.label() != "main"
        || !is_terminal
        || url
            .query_pairs()
            .any(|(key, _)| key == "profileLogin" || key == "profileDraft")
    {
        return Err("the command requires the workspace".into());
    }
    Ok(())
}

pub(crate) async fn verify_account(
    root: &str,
    token: &str,
) -> Result<(String, String, String), String> {
    if token.is_empty() || token.len() > 8192 {
        return Err("invalid account credential".into());
    }
    let (status, data) = omtn_workspace::account_request(
        root,
        token,
        "GET",
        "/auth/status",
        None,
        &crate::proxy_config::egress_for_updater(),
    )
    .await?;
    if !status.is_success() {
        return Err("profile sign-in could not be verified".into());
    }
    let user_id = match &data["user_id"] {
        serde_json::Value::String(id) if !id.is_empty() => id.clone(),
        serde_json::Value::Number(id) => id.to_string(),
        _ => return Err("profile sign-in did not identify an account".into()),
    };
    let username = data["username"].as_str().unwrap_or(&user_id).to_owned();
    let role = data["role"].as_str().unwrap_or("user").to_owned();
    Ok((user_id, username, role))
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn save_account(
    id: String,
    root: String,
    token: String,
    user_id: String,
    username: &str,
    role: String,
    alias: Option<String>,
) -> Result<(), String> {
    let custom_name = alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 128 && !s.chars().any(char::is_control))
        .map(str::to_owned);
    update(|accounts| {
        if let Some(existing) = accounts
            .iter_mut()
            .find(|account| account.web_base_url == root && account.user_id == user_id)
        {
            let existing_id = existing.id.clone();
            existing.token = Some(token);
            existing.role = role;
            if let Some(name) = custom_name {
                existing.name = name;
            }
            bump_profile_auth_gen(&existing_id);
            return Ok(());
        }
        if accounts.len() >= 32 {
            return Err("profile list is full".into());
        }
        let url = url::Url::parse(&root).map_err(|error| error.to_string())?;
        let name = custom_name.unwrap_or_else(|| {
            format!(
                "{username} · {}{}",
                url.host_str().unwrap_or("omts"),
                url.path().trim_end_matches('/')
            )
        });
        accounts.push(Account {
            id,
            name,
            web_base_url: root,
            user_id,
            role,
            token: Some(token),
        });
        Ok(())
    })
}

#[tauri::command]
pub fn profile_workspace_list(window: tauri::WebviewWindow) -> Result<Vec<AccountView>, String> {
    require_workspace(&window)?;
    Ok(load()?.into_iter().map(Into::into).collect())
}

#[tauri::command]
pub fn mobile_profile_rename(
    window: tauri::WebviewWindow,
    profile_id: String,
    name: String,
) -> Result<(), String> {
    require_workspace(&window)?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err("invalid profile name".into());
    }
    update(|accounts| {
        let account = accounts
            .iter_mut()
            .find(|account| account.id == profile_id)
            .ok_or("profile not found")?;
        account.name = name.to_owned();
        Ok(())
    })
}

#[tauri::command]
pub async fn mobile_profile_remove(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    profile_id: String,
) -> Result<(), String> {
    require_workspace(&window)?;
    let name = if profile_id == "default" {
        crate::mobile_legacy_account_url().ok_or("profile not found")?
    } else {
        account(&profile_id)?.name
    };
    let question = if crate::confirm_dialog::system_prefers_chinese() {
        crate::confirm_dialog::DialogConfirm::zh(
            "移除账号",
            format!("从此设备移除 {name} 的账号和登录状态？"),
        )
    } else {
        crate::confirm_dialog::DialogConfirm::en(
            "Remove account",
            format!("Remove {name} and its sign-in from this device?"),
        )
    };
    if !crate::confirm_dialog::confirm(&app, question).await? {
        return Err("cancelled by user".into());
    }
    let _guard = crate::connections::LOCAL_CONNECTION_ADMISSION.lock().await;
    if profile_id == "default" {
        crate::remove_mobile_legacy_account()?;
        crate::connections::close_all_connections();
    } else {
        update(|accounts| {
            accounts.retain(|account| account.id != profile_id);
            Ok(())
        })?;
        bump_profile_auth_gen(&profile_id);
        crate::connections::close_connections_for_scope(&profile_id);
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    crate::peer::close_profile_sessions(&app, &profile_id);
    Ok(())
}

static PROFILE_AUTH_GEN: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::OnceLock::new();

static LAST_RENEW_ATTEMPT: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
> = std::sync::OnceLock::new();

pub(crate) fn profile_auth_gen(profile_id: &str) -> u64 {
    PROFILE_AUTH_GEN
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(profile_id)
        .copied()
        .unwrap_or(0)
}

fn bump_profile_auth_gen(profile_id: &str) {
    let mut map = PROFILE_AUTH_GEN
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(profile_id.to_string()).or_insert(0);
    *entry = entry.wrapping_add(1);
    if let Some(renew_map) = LAST_RENEW_ATTEMPT.get() {
        renew_map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(profile_id);
    }
}

fn should_attempt_renew(profile_id: &str) -> bool {
    let mut map = LAST_RENEW_ATTEMPT
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if let Some(prev) = map.get(profile_id) {
        if now.duration_since(*prev) < std::time::Duration::from_secs(6 * 3600) {
            return false;
        }
    }
    map.insert(profile_id.to_string(), now);
    true
}

fn valid_jwt_token(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 8192
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

async fn maybe_renew_mobile_workspace_jwt(
    profile_id: &str,
    web_base_url: &str,
    token: &str,
    gen_before: u64,
) -> Result<(), String> {
    if !should_attempt_renew(profile_id) {
        return Ok(());
    }
    let Ok((status, body)) = omtn_workspace::account_request(
        web_base_url,
        token,
        "POST",
        "/api/v1/auth/renew",
        None,
        &crate::proxy_config::egress_for_updater(),
    )
    .await
    else {
        return Ok(());
    };
    if !status.is_success() {
        return Ok(());
    }
    let Some(renewed) = body
        .get("token")
        .and_then(|v| v.as_str())
        .filter(|t| valid_jwt_token(t))
        .map(str::to_owned)
    else {
        return Ok(());
    };
    if profile_auth_gen(profile_id) != gen_before {
        return Ok(());
    }
    update(|accounts| {
        if let Some(current) = accounts.iter_mut().find(|x| x.id == profile_id) {
            if current.token.as_deref() == Some(token) {
                current.token = Some(renewed);
            }
        }
        Ok(())
    })
}

async fn request(
    profile_id: &str,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let gen_before = profile_auth_gen(profile_id);
    let profile = account(profile_id)?;
    let Some(token) = profile.token else {
        return Ok(serde_json::json!({ "status": 401, "data": null }));
    };
    let (status, mut data) = omtn_workspace::account_request(
        &profile.web_base_url,
        &token,
        method,
        path,
        body,
        &crate::proxy_config::egress_for_updater(),
    )
    .await?;
    if omtn_workspace::is_auth_session_invalid(method, path, status, &data) {
        let _guard = crate::connections::LOCAL_CONNECTION_ADMISSION.lock().await;
        let changed = update(|accounts| {
            let Some(current) = accounts.iter_mut().find(|x| x.id == profile_id) else {
                return Ok(false);
            };
            if current.token.as_deref() == Some(&token) {
                current.token = None;
                return Ok(true);
            }
            Ok(false)
        })?;
        if changed {
            bump_profile_auth_gen(profile_id);
            crate::connections::close_connections_for_scope(profile_id);
        }
    } else if profile_auth_gen(profile_id) != gen_before || account(profile_id)?.token.is_none() {
        return Err("account context changed while the request was in progress".into());
    } else if status.is_success() {
        // Trigger throttled native sliding JWT renewal via dedicated `/api/v1/auth/renew`
        // (never exposed to WebView JS; storage write failures are surfaced cleanly).
        if let Err(err) =
            maybe_renew_mobile_workspace_jwt(profile_id, &profile.web_base_url, &token, gen_before)
                .await
        {
            return Err(format!("failed to persist renewed account token: {err}"));
        }
        // Re-check auth generation AFTER the renewal await so a logout/account switch
        // that raced with renewal never returns stale business data to WebView JS.
        if profile_auth_gen(profile_id) != gen_before || account(profile_id)?.token.is_none() {
            return Err("account context changed while the request was in progress".into());
        }
        if method == "GET" && path.split('?').next() == Some("/auth/status") {
            data = serde_json::json!({
                "user_id": data.get("user_id").cloned().unwrap_or(serde_json::Value::Null),
                "username": data.get("username").cloned().unwrap_or(serde_json::Value::Null),
                "role": data.get("role").cloned().unwrap_or(serde_json::Value::Null),
            });
        }
    }
    Ok(serde_json::json!({ "status": status.as_u16(), "data": data }))
}

#[tauri::command]
pub async fn profile_workspace_request(
    window: tauri::WebviewWindow,
    profile_id: String,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    require_workspace(&window)?;
    if !omtn_workspace::allowed_request(&method, &path) {
        return Err("unsupported workspace request".into());
    }
    request(&profile_id, &method, &path, body).await
}

// The WebView URL carries an opaque selection created after role
// verification. Only this native handler can rebind the Admin surface.
static ADMIN_SELECTION: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

pub(crate) fn clear_admin_selection() {
    if let Ok(mut selection) = ADMIN_SELECTION.lock() {
        *selection = None;
    }
}

#[tauri::command]
pub async fn mobile_profile_open_admin(
    window: tauri::WebviewWindow,
    profile_id: String,
) -> Result<(), String> {
    require_workspace(&window)?;
    let source = window.url().map_err(|error| error.to_string())?;
    let gen_before = profile_auth_gen(&profile_id);
    let profile = account(&profile_id)?;
    let token = profile.token.as_deref().ok_or("profile needs sign-in")?;
    let (_, _, role) = verify_account(&profile.web_base_url, token).await?;
    if role != "admin"
        || profile_auth_gen(&profile_id) != gen_before
        || account(&profile_id)?.token.is_none()
        || window.url().map_err(|error| error.to_string())? != source
    {
        return Err("admin access required".into());
    }
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|error| error.to_string())?;
    let nonce = format!("{:032x}", u128::from_be_bytes(nonce));
    let mut url = url::Url::parse(&format!("{}/admin.html", crate::local_omta_origin()))
        .map_err(|error| error.to_string())?;
    url.query_pairs_mut()
        .append_pair("profile", &profile_id)
        .append_pair("selection", &nonce);
    *ADMIN_SELECTION.lock().map_err(|error| error.to_string())? = Some((profile_id, nonce));
    crate::connections::close_all_connections();
    window.navigate(url).map_err(|error| {
        clear_admin_selection();
        error.to_string()
    })
}

#[tauri::command]
pub async fn mobile_profile_admin_request(
    window: tauri::WebviewWindow,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let url = window.url().map_err(|error| error.to_string())?;
    if window.label() != "main"
        || url.as_str().split('?').next()
            != Some(&format!("{}/admin.html", crate::local_omta_origin()))
    {
        return Err("admin requests require the selected Admin page".into());
    }
    let profile_id = url
        .query_pairs()
        .find_map(|(key, value)| (key == "profile").then_some(value))
        .ok_or("no account profile selected")?
        .into_owned();
    let nonce = url
        .query_pairs()
        .find_map(|(key, value)| (key == "selection").then_some(value))
        .ok_or("no Admin selection")?;
    if !ADMIN_SELECTION
        .lock()
        .map_err(|error| error.to_string())?
        .as_ref()
        .is_some_and(|(id, chosen)| id == &profile_id && chosen == nonce.as_ref())
    {
        return Err("Admin selection has expired".into());
    }
    let endpoint = path.strip_prefix("/api/v1/admin/");
    if (method != "GET" || path != "/auth/status")
        && (path.len() > 512
            || !matches!(method.as_str(), "GET" | "POST" | "PUT" | "DELETE")
            || !endpoint.is_some_and(|path| path.split('/').all(omtn_workspace::valid_identifier)))
    {
        return Err("unsupported admin request".into());
    }
    request(&profile_id, &method, &path, body).await
}
