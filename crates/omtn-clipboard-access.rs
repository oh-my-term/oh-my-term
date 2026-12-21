//! Native consent for reading the keyboard's clipboard history.

use crate::confirm_dialog::{DialogConfirm, confirm, system_prefers_chinese};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Manager;

static ALLOWED: AtomicBool = AtomicBool::new(false);
static CONSENT_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

const CONSENT_FILENAME: &str = "clipboard-history-consent.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardConsent {
    pub allowed: bool,
    pub just_prompted: bool,
}

pub fn local_shell_origin(url: &url::Url) -> bool {
    match url.scheme() {
        "http" | "https" => url.host_str() == Some("tauri.localhost"),
        "tauri" => url.host_str() == Some("localhost"),
        _ => false,
    }
}

pub fn local_terminal_entry(url: &url::Url) -> bool {
    local_shell_origin(url) && url.path() == "/terminal.html"
}

fn consent_file_path(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|dir| dir.join(CONSENT_FILENAME))
}

fn load_persisted_consent(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|raw| raw.trim() == "allow")
        .unwrap_or(false)
}

fn save_persisted_consent(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, "allow\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

pub async fn allow_clipboard_history(app: &tauri::AppHandle) -> Result<ClipboardConsent, String> {
    if ALLOWED.load(Ordering::Acquire) {
        return Ok(ClipboardConsent {
            allowed: true,
            just_prompted: false,
        });
    }
    let lock = CONSENT_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    if ALLOWED.load(Ordering::Acquire) {
        return Ok(ClipboardConsent {
            allowed: true,
            just_prompted: false,
        });
    }
    let consent_path = consent_file_path(app);
    if consent_path
        .as_deref()
        .is_some_and(load_persisted_consent)
    {
        ALLOWED.store(true, Ordering::Release);
        return Ok(ClipboardConsent {
            allowed: true,
            just_prompted: false,
        });
    }
    let dialog = if system_prefers_chinese() {
        DialogConfirm::zh(
            "允许读取剪贴板",
            "允许 Oh My Term 在你打开软键盘剪贴板面板时读取并保存本机剪贴板文本？（授权后将记住选择，无需重复确认）"
                .to_string(),
        )
    } else {
        DialogConfirm::en(
            "Allow clipboard history",
            "Allow Oh My Term to read and save clipboard text on this device when you open the keyboard clipboard panel? (Your choice will be remembered.)"
                .to_string(),
        )
    };
    let allowed = confirm(app, dialog).await?;
    if allowed {
        ALLOWED.store(true, Ordering::Release);
        if let Some(path) = consent_path.as_deref() {
            save_persisted_consent(path);
        }
    }
    Ok(ClipboardConsent {
        allowed,
        just_prompted: true,
    })
}

#[cfg(test)]
mod tests {
    use super::{load_persisted_consent, local_terminal_entry, save_persisted_consent};

    #[test]
    fn clipboard_requires_the_bundled_terminal_url() {
        for (url, allowed) in [
            ("tauri://localhost/terminal.html?split=1", true),
            ("http://tauri.localhost/terminal.html", true),
            ("https://tauri.localhost/terminal.html", true),
            ("https://tauri.localhost/admin.html", false),
            ("https://tauri.localhost.example/terminal.html", false),
            ("https://example.test/terminal.html", false),
            ("about:blank", false),
        ] {
            assert_eq!(local_terminal_entry(&url.parse().unwrap()), allowed);
        }
    }

    #[test]
    fn persisted_consent_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "omt-clip-consent-test-{}",
            std::process::id()
        ));
        let path = dir.join("clipboard-history-consent.v1");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!load_persisted_consent(&path));
        save_persisted_consent(&path);
        assert!(load_persisted_consent(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
