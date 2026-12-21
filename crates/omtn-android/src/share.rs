//! `share_text` — hand the identity backup envelope to the Android system
//! share sheet.
//!
//! omta builds the backup JSON in the WebView, but Android WebView has no
//! `DownloadListener`, so a blob `a[download]` click is a silent no-op (same
//! reason `external_url.rs` exists). `ACTION_SEND` via `Intent.createChooser`
//! lets the user pick any target — "Save to file", a cloud drive, etc. Mirrors
//! the JNI pattern of `external_url.rs`.

/// Ceiling on shared text size. The identity backup envelope is ~1 KiB; 2 MiB
/// is a generous cap that keeps a buggy caller from flooding a Binder
/// transaction — validated BEFORE any intent extra is built.
pub const MAX_SHARE_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// Validate share text and mime type. Kept as a pure host-testable function
/// (no Android/JNI) so the guard is pinned by unit tests. Mirrors
/// `validate_external_url`.
pub fn validate_share_payload(text: &str, mime: &str) -> Result<(), String> {
    if text.is_empty() {
        return Err("share text must not be empty".to_string());
    }
    if text.len() > MAX_SHARE_TEXT_BYTES {
        return Err("share text too large".to_string());
    }
    let valid_mime_char = |c: char| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '/' | '-' | '+')
    };
    if mime.is_empty() || !mime.chars().all(valid_mime_char) {
        return Err("invalid share mime type".to_string());
    }
    Ok(())
}

/// Fire `ACTION_SEND` for `text` on Android via the system chooser. Reuses
/// tao's current Android context + the `jni` attach pattern from
/// `external_url.rs`; all classes
/// (`android/content/Intent`) are on the boot classpath, so `find_class`
/// resolves directly from an attached native thread.
#[cfg(target_os = "android")]
fn share_via_intent(text: &str, title: &str, mime: &str) -> Result<(), String> {
    use jni::objects::{JObject, JString, JValue};
    use jni::vm::JavaVM;
    use jni::{jni_sig, jni_str};

    let ctx = tauri::tao::platform::android::prelude::main_android_context()
        .ok_or_else(|| "android context not available".to_string())?;
    let vm_ptr = ctx.java_vm as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() {
        return Err("android JavaVM not available".to_string());
    }
    let activity_ptr = ctx.context_jobject as jni::sys::jobject;
    if activity_ptr.is_null() {
        return Err("android activity context not available".to_string());
    }

    // The whole JNI body runs inside the attach closure (jni 0.22 API) —
    // local refs (JObject/JString) cannot escape it.
    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        // new Intent("android.intent.action.SEND")
        let action = env.new_string("android.intent.action.SEND")?;
        let intent_class = env.find_class(jni_str!("android/content/Intent"))?;
        let intent = env.new_object(
            &intent_class,
            jni_sig!("(Ljava/lang/String;)V"),
            &[JValue::Object(&action)],
        )?;

        // intent.putExtra("android.intent.extra.TEXT", text); intent.setType(mime)
        let extra_key = env.new_string("android.intent.extra.TEXT")?;
        let text_jstr: JString = env.new_string(text)?;
        env.call_method(
            &intent,
            jni_str!("putExtra"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;"),
            &[JValue::Object(&extra_key), JValue::Object(&text_jstr)],
        )?;
        let mime_jstr: JString = env.new_string(mime)?;
        // NOTE: setType returns the Intent (builder chain), NOT void — a ")V"
        // signature throws NoSuchMethodError on-device (host tests can't catch it;
        // same class of bug as the CheckJNI incidents in AGENTS.md).
        env.call_method(
            &intent,
            jni_str!("setType"),
            jni_sig!("(Ljava/lang/String;)Landroid/content/Intent;"),
            &[JValue::Object(&mime_jstr)],
        )?;

        // chooser = Intent.createChooser(intent, title)
        let title_jstr: JString = env.new_string(title)?;
        let chooser = env
            .call_static_method(
                &intent_class,
                jni_str!("createChooser"),
                jni_sig!(
                    "(Landroid/content/Intent;Ljava/lang/CharSequence;)Landroid/content/Intent;"
                ),
                &[JValue::Object(&intent), JValue::Object(&title_jstr)],
            )?
            .l()?;

        // FLAG_ACTIVITY_NEW_TASK — required because we start from the application
        // context, not an Activity. android.content.Intent.FLAG_ACTIVITY_NEW_TASK.
        const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
        env.call_method(
            &chooser,
            jni_str!("addFlags"),
            jni_sig!("(I)Landroid/content/Intent;"),
            &[JValue::Int(FLAG_ACTIVITY_NEW_TASK)],
        )?;

        // applicationContext.startActivity(chooser). The Activity IS-A Context, but
        // going through the application context makes the NEW_TASK requirement
        // uniform across launch sites.
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let app_ctx = env
            .call_method(
                &activity,
                jni_str!("getApplicationContext"),
                jni_sig!("()Landroid/content/Context;"),
                &[],
            )?
            .l()?;
        env.call_method(
            &app_ctx,
            jni_str!("startActivity"),
            jni_sig!("(Landroid/content/Intent;)V"),
            &[JValue::Object(&chooser)],
        )?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Share `text` through the system chooser. Android fires an `ACTION_SEND`
/// intent; on other targets the command is host-stubbed like the identity
/// commands (the mobile crate only ships on Android).
#[tauri::command]
pub async fn share_text(text: String, title: String, mime: String) -> Result<(), String> {
    validate_share_payload(&text, &mime)?;
    #[cfg(target_os = "android")]
    {
        let title = {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                "omt backup".to_string()
            } else {
                trimmed.to_string()
            }
        };
        // JNI is blocking; run it off the async executor like the storage callers.
        tokio::task::spawn_blocking(move || share_via_intent(&text, &title, &mime))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(target_os = "ios")]
    {
        // TODO(omtn-ios): present UIActivityViewController via objc2. The
        // share sheet is used for backup export on mobile; failing loudly
        // (rather than silently) until the native presentation lands.
        let _ = (title, mime);
        Err(format!(
            "share not yet supported on iOS ({} bytes)",
            text.len()
        ))
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (text, title, mime);
        Err("not supported on host".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_payload() {
        assert!(
            validate_share_payload("{\"type\":\"omt-identity-backup\"}", "application/json")
                .is_ok()
        );
        assert!(validate_share_payload("hello", "text/plain").is_ok());
    }

    #[test]
    fn rejects_empty_text() {
        assert!(validate_share_payload("", "application/json").is_err());
    }

    #[test]
    fn rejects_oversized_text() {
        let big = "x".repeat(MAX_SHARE_TEXT_BYTES + 1);
        assert!(validate_share_payload(&big, "application/json").is_err());
    }

    #[test]
    fn rejects_bad_mime() {
        assert!(validate_share_payload("hello", "").is_err());
        // spaces / parameters / uppercase are outside the accepted charset
        assert!(validate_share_payload("hello", "application/json; charset=utf-8").is_err());
        assert!(validate_share_payload("hello", "APPLICATION/JSON").is_err());
        assert!(validate_share_payload("hello", "text/plain\n").is_err());
    }

    // Intent builder methods chain and return the Intent; calling them with a
    // ")V" signature throws NoSuchMethodError on-device (crashed ace on first
    // run — host tests can't see JNI signatures, so pin them here).
    #[test]
    fn jni_intent_signatures_are_pinned() {
        let src = include_str!("share.rs");
        for expected in [
            // putExtra(String, String)
            "\"(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;\"",
            // setType(String)
            "\"(Ljava/lang/String;)Landroid/content/Intent;\"",
            // Intent.createChooser(Intent, CharSequence)
            "\"(Landroid/content/Intent;Ljava/lang/CharSequence;)Landroid/content/Intent;\"",
            // addFlags(int)
            "\"(I)Landroid/content/Intent;\"",
            // Context.startActivity(Intent)
            "\"(Landroid/content/Intent;)V\"",
            // Context.getApplicationContext()
            "\"()Landroid/content/Context;\"",
        ] {
            assert!(
                src.contains(expected),
                "share.rs must keep the on-device-verified JNI signature {expected}"
            );
        }
    }
}
