//! `clipboard_write_text` — native clipboard fallback for the omtn-android shell.
//!
//! The terminal selection copy overlay (web/src/js/terminal.js) prefers
//! `navigator.clipboard.writeText`, but Android WebView gates the async
//! clipboard API on focus/user-activation in ways that silently break
//! touch-driven copies. `shell_bridge.js::writeClipboardText` falls back to
//! this command via a try/catch invoke. Like `open_external_url`, the command
//! is feature-detected at runtime rather than gated on `OMTN_CONTRACT`, so a
//! newer omta can still OTA onto older omtn builds (web-only clipboard there).

/// Guard against absurd payloads reaching JNI (selections are bounded by the
/// visible buffer; 1 MiB is far beyond any sane copy).
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1 << 20;

/// Validate the text before handing it to the Android clipboard service.
///
/// Pure host-testable function, mirroring the `validate_external_url` pattern
/// so the bound is pinned by unit tests.
pub fn validate_clipboard_text(text: &str) -> Result<(), String> {
    if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return Err(format!(
            "clipboard text exceeds {} bytes",
            MAX_CLIPBOARD_TEXT_BYTES
        ));
    }
    Ok(())
}

#[cfg(target_os = "android")]
type ClipboardJniError = Box<dyn std::error::Error + Send + Sync>;

#[cfg(target_os = "android")]
fn with_clipboard_manager<T>(
    run: impl for<'local> FnOnce(
        &mut jni::Env<'local>,
        jni::objects::JObject<'local>,
        jni::objects::JObject<'local>,
    ) -> Result<T, ClipboardJniError>,
) -> Result<T, String> {
    use jni::objects::{JObject, JValue};
    use jni::vm::JavaVM;
    use jni::{jni_sig, jni_str};

    let ctx = tauri::tao::platform::android::prelude::main_android_context()
        .ok_or_else(|| "android context not available".to_string())?;
    let vm_ptr = ctx.java_vm as *mut jni::sys::JavaVM;
    let activity_ptr = ctx.context_jobject as jni::sys::jobject;
    if vm_ptr.is_null() || activity_ptr.is_null() {
        return Err("android activity context not available".to_string());
    }
    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    vm.attach_current_thread(|env| -> Result<T, ClipboardJniError> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let service_name = env.new_string("clipboard")?;
        let clipboard = env
            .call_method(
                &activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&service_name)],
            )?
            .l()?;
        run(env, activity, clipboard)
    })
    .map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
fn set_via_clipboard_manager(text: &str) -> Result<(), String> {
    use jni::objects::{JString, JValue};
    use jni::{jni_sig, jni_str};

    with_clipboard_manager(|env, _, clipboard_manager| {
        let label = env.new_string("omt")?;
        let text_jstr: JString = env.new_string(text)?;
        let clip_data_class = env.find_class(jni_str!("android/content/ClipData"))?;
        let clip = env
            .call_static_method(
                &clip_data_class,
                jni_str!("newPlainText"),
                jni_sig!(
                    "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"
                ),
                &[JValue::Object(&label), JValue::Object(&text_jstr)],
            )
            .map_err(|e| format!("ClipData.newPlainText failed: {e}"))?
            .l()?;

        // setPrimaryClip returns void — a wrong return-type signature aborts the
        // process under debug builds (CheckJNI), so this must stay "()V".
        env.call_method(
            &clipboard_manager,
            jni_str!("setPrimaryClip"),
            jni_sig!("(Landroid/content/ClipData;)V"),
            &[JValue::Object(&clip)],
        )
        .map_err(|e| format!("setPrimaryClip failed: {e}"))?;
        Ok(())
    })
}

#[cfg(target_os = "android")]
fn read_via_clipboard_manager(wait_for_focus: bool) -> Result<Option<String>, String> {
    use jni::objects::{JString, JValue};
    use jni::{jni_sig, jni_str};

    let attempts = if wait_for_focus { 20 } else { 1 };
    for attempt in 0..attempts {
        let mut focused = false;
        let result = with_clipboard_manager(|env, activity, clipboard| {
            // Android does not implement Tao's is_focused(). Ask the activity
            // itself, in addition to Android's own foreground clipboard policy.
            // Right after a native consent AlertDialog dismisses, hasWindowFocus()
            // can stay false for ~100-300ms while the window regains focus.
            focused = env
                .call_method(&activity, jni_str!("hasWindowFocus"), jni_sig!("()Z"), &[])?
                .z()?;
            if !focused {
                return Ok(None);
            }
            let clip = env
                .call_method(
                    &clipboard,
                    jni_str!("getPrimaryClip"),
                    jni_sig!("()Landroid/content/ClipData;"),
                    &[],
                )?
                .l()?;
            if clip.is_null()
                || env
                    .call_method(&clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?
                    .i()?
                    == 0
            {
                return Ok(None);
            }
            let item = env
                .call_method(
                    &clip,
                    jni_str!("getItemAt"),
                    jni_sig!("(I)Landroid/content/ClipData$Item;"),
                    &[JValue::Int(0)],
                )?
                .l()?;
            let text = env
                .call_method(
                    &item,
                    jni_str!("getText"),
                    jni_sig!("()Ljava/lang/CharSequence;"),
                    &[],
                )?
                .l()?;
            if text.is_null() {
                return Ok(None);
            }
            let value = env
                .call_method(
                    &text,
                    jni_str!("toString"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            let value = JString::cast_local(env, value)?.try_to_string(env)?;
            Ok(Some(value).filter(|text| text.len() <= MAX_CLIPBOARD_TEXT_BYTES))
        })?;
        if focused || attempt + 1 >= attempts {
            return Ok(result);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    Ok(None)
}

/// Read the current text from the foreground app's clipboard.
#[tauri::command]
pub async fn clipboard_read_text(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, String> {
    let terminal = |window: &tauri::WebviewWindow| {
        window.label() == "main"
            && window
                .url()
                .is_ok_and(|url| crate::clipboard_access::local_terminal_entry(&url))
    };
    if !terminal(&window) {
        return Ok(None);
    }
    let consent = crate::clipboard_access::allow_clipboard_history(&app).await?;
    if !consent.allowed || !terminal(&window) {
        return Ok(None);
    }

    #[cfg(target_os = "android")]
    {
        let wait_for_focus = consent.just_prompted;
        tokio::task::spawn_blocking(move || read_via_clipboard_manager(wait_for_focus))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(target_os = "ios")]
    {
        if consent.just_prompted {
            for _ in 0..20 {
                if window.is_focused().unwrap_or(false) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.run_on_main_thread(move || {
            use objc2_ui_kit::UIPasteboard;
            let text = (terminal(&window)
                && window.is_focused().unwrap_or(false))
                .then(|| unsafe { UIPasteboard::generalPasteboard().string() })
                .flatten()
                .map(|text| text.to_string())
                .filter(|text| text.len() <= MAX_CLIPBOARD_TEXT_BYTES);
            let _ = tx.send(text);
        })
        .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    Ok(None)
}

/// Write `text` to the system clipboard. The command ships in the mobile
/// crate; on other targets it validates and no-ops, matching how
/// `open_external_url` keeps a uniform registration surface.
#[tauri::command]
pub async fn clipboard_write_text(text: String) -> Result<(), String> {
    validate_clipboard_text(&text)?;
    #[cfg(target_os = "android")]
    {
        // JNI is blocking; run it off the async executor like the storage callers.
        tokio::task::spawn_blocking(move || set_via_clipboard_manager(&text))
            .await
            .map_err(|e| e.to_string())??;
        Ok(())
    }
    #[cfg(target_os = "ios")]
    {
        // TODO(omtn-ios): write through UIPasteboard via objc2. Until then the
        // write reports failure so omta surfaces it instead of silently
        // dropping a copy the user believes happened.
        Err("clipboard not yet supported on iOS".to_string())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_text() {
        assert!(validate_clipboard_text("docker ps -a").is_ok());
        assert!(validate_clipboard_text("multi\nline\nselection").is_ok());
        assert!(validate_clipboard_text("中文选区内容").is_ok());
        assert!(validate_clipboard_text("").is_ok());
    }

    #[test]
    fn rejects_oversized_text() {
        let huge = "x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1);
        let err = validate_clipboard_text(&huge).unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
        // Exactly at the bound is still fine.
        assert!(validate_clipboard_text(&"x".repeat(MAX_CLIPBOARD_TEXT_BYTES)).is_ok());
    }
}
