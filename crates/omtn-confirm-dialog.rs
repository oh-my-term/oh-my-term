//! Native system dialog for sensitive operations.
//!
//! Replaces the navigate-to-`native-confirm.html` round trip. That design
//! navigated the single main window away, which destroyed the invoking page
//! (terminal sessions, in-page workflow state) and required omta-side resume
//! code that only ever existed for identity import — authorize-pubkey could
//! never complete at all, because every retry mints a fresh nonce while the
//! armed approval slot is bound to the exact bytes the user saw.
//!
//! The system dialog keeps the #178 gesture property — page JS cannot click
//! a native dialog — WITHOUT leaving the page. The decision returns directly
//! to the awaiting invocation, which applies it inline against its own frozen
//! parameters: no global approval slots to race on, no page navigation, no
//! omta reload. Call sites compose already-resolved zh/en display text (the
//! system dialog has no webview to translate `nc_*` keys, and a per-site
//! dict would drift — same choice as the agent secret gates).
//!
//! Concurrency is busy-reject, not a queue (codex r2 P2-4): an unbounded
//! wait chain of gated invocations is a worse failure mode than an explicit
//! "one confirmation at a time", and a queue would hold frozen parameters
//! indefinitely. A dialog is never auto-dismissed, so the oneshot has a
//! generous timeout; a decision arriving after that timeout is discarded
//! (nothing was applied) and the busy flag is released.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

/// One confirmation at a time, process-wide. Checked with swap so two
/// concurrent gated invocations cannot both show a dialog.
static DIALOG_BUSY: AtomicBool = AtomicBool::new(false);

/// Upper bound on how long one dialog may hold the confirm channel. Longer
/// than any realistic user dwell on a modal, so it only fires when the
/// dialog backend died without invoking the callback.
const CONFIRM_DIALOG_TIMEOUT: Duration = Duration::from_secs(600);

/// Display-ready dialog texts. Call sites resolve `nc_*`/copy themselves via
/// [`system_prefers_chinese`] so the dialog carries no i18n keys.
pub struct DialogConfirm {
    pub title: String,
    pub message: String,
    pub ok_label: String,
    pub cancel_label: String,
}

impl DialogConfirm {
    pub fn zh(title: &str, message: String) -> Self {
        Self {
            title: title.to_string(),
            message,
            ok_label: "批准".to_string(),
            cancel_label: "取消".to_string(),
        }
    }

    pub fn en(title: &str, message: String) -> Self {
        Self {
            title: title.to_string(),
            message,
            ok_label: "Approve".to_string(),
            cancel_label: "Cancel".to_string(),
        }
    }
}

struct BusyGuard;

impl BusyGuard {
    fn acquire() -> Result<Self, String> {
        if DIALOG_BUSY.swap(true, Ordering::SeqCst) {
            return Err("another confirmation is already in progress".to_string());
        }
        Ok(BusyGuard)
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        DIALOG_BUSY.store(false, Ordering::SeqCst);
    }
}

/// Show the system confirm dialog and wait for the user's decision.
/// `Ok(true)` = approved, `Ok(false)` = declined/cancelled.
pub async fn confirm(app: &tauri::AppHandle, cfg: DialogConfirm) -> Result<bool, String> {
    let _guard = BusyGuard::acquire()?;
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    app.dialog()
        .message(cfg.message)
        .title(cfg.title)
        .buttons(MessageDialogButtons::OkCancelCustom(
            cfg.ok_label,
            cfg.cancel_label,
        ))
        .show(move |answer| {
            let _ = tx.send(answer);
        });
    match tokio::time::timeout(CONFIRM_DIALOG_TIMEOUT, rx).await {
        Ok(Ok(answer)) => Ok(answer),
        // Dialog backend died without answering (or the user took >10 min).
        // Nothing has been applied; the caller fails closed.
        Ok(Err(_)) => Err("confirmation dialog closed without an answer".to_string()),
        Err(_) => Err("confirmation dialog timed out".to_string()),
    }
}

#[cfg(target_os = "android")]
pub async fn confirm_with_remember(
    _app: &tauri::AppHandle,
    cfg: DialogConfirm,
    remember_label: String,
) -> Result<(bool, bool), String> {
    let _guard = BusyGuard::acquire()?;
    tauri::async_runtime::spawn_blocking(move || crate::peer_mobile_files::confirm_receive_android(cfg, remember_label))
        .await.map_err(|error| error.to_string())?
}

#[cfg(target_os = "ios")]
pub async fn confirm_with_remember(
    app: &tauri::AppHandle,
    cfg: DialogConfirm,
    remember_label: String,
) -> Result<(bool, bool), String> {
    use tauri_plugin_dialog::MessageDialogResult;

    let _guard = BusyGuard::acquire()?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(cfg.message)
        .title(cfg.title)
        .buttons(MessageDialogButtons::YesNoCancelCustom(
            cfg.ok_label.clone(), remember_label.clone(), cfg.cancel_label,
        ))
        .show_with_result(move |answer| { let _ = tx.send(answer); });
    let answer = tokio::time::timeout(CONFIRM_DIALOG_TIMEOUT, rx)
        .await.map_err(|_| "confirmation dialog timed out")?
        .map_err(|_| "confirmation dialog closed without an answer")?;
    Ok(match answer {
        MessageDialogResult::Custom(label) if label == remember_label => (true, true),
        MessageDialogResult::Custom(label) if label == cfg.ok_label => (true, false),
        _ => (false, false),
    })
}

/// System-dialog texts have no webview to translate them, so follow the OS
/// language (java.util.Locale via JNI — system classes, no app classloader
/// needed). Anything but zh stays English.
#[cfg(target_os = "android")]
pub(crate) fn system_prefers_chinese() -> bool {
    use jni::vm::JavaVM;
    use jni::{jni_sig, jni_str};
    let Some(ctx) = tauri::tao::platform::android::prelude::main_android_context() else {
        return false;
    };
    if ctx.java_vm.is_null() || ctx.context_jobject.is_null() {
        return false;
    }
    let vm = unsafe { JavaVM::from_raw(ctx.java_vm as *mut jni::sys::JavaVM) };
    vm.attach_current_thread(|env| -> jni::errors::Result<bool> {
        let locale_class = env.find_class(jni_str!("java/util/Locale"))?;
        let default = env
            .call_static_method(
                &locale_class,
                jni_str!("getDefault"),
                jni_sig!("()Ljava/util/Locale;"),
                &[],
            )?
            .l()?;
        let lang = env
            .call_method(
                &default,
                jni_str!("getLanguage"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        let lang = jni::objects::JString::cast_local(env, lang)?;
        Ok(lang.try_to_string(env)?.starts_with("zh"))
    })
    .unwrap_or(false)
}

/// iOS: this crate has no JNI surface there (jni is an android-only
/// dependency), so the system dialogs stay English until an iOS-specific
/// probe exists — the dialogs themselves still compile and work.
#[cfg(target_os = "ios")]
pub(crate) fn system_prefers_chinese() -> bool {
    false
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn system_prefers_chinese() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .is_some_and(|locale| locale.starts_with("zh"))
}

/// The renderer can request a probe, but a new destination must be
/// approved before native code makes the request.
pub async fn confirm_update_source_probe(app: &tauri::AppHandle, url: &str) -> Result<(), String> {
    let config = if system_prefers_chinese() {
        DialogConfirm::zh(
            "验证更新源",
            format!("允许应用连接到此地址以验证更新源？\n{url}"),
        )
    } else {
        DialogConfirm::en(
            "Verify update source",
            format!("Allow the app to connect to this URL to verify the update source?\n{url}"),
        )
    };
    if !confirm(app, config).await? {
        return Err("update source probe declined".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_guard_rejects_second_holder_and_releases_on_drop() {
        let _g = BusyGuard::acquire().expect("first acquire must succeed");
        assert!(
            BusyGuard::acquire().is_err(),
            "second acquire must busy-reject"
        );
        drop(_g);
        let _g2 = BusyGuard::acquire().expect("release on drop must reopen the channel");
    }

    #[test]
    fn dialog_texts_resolve_labels_by_language() {
        let zh = DialogConfirm::zh("t", "m".into());
        assert_eq!(zh.ok_label, "批准");
        let en = DialogConfirm::en("t", "m".into());
        assert_eq!(en.ok_label, "Approve");
    }
}
