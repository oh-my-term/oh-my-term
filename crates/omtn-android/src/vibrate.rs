//! `vibrate` — haptic feedback capability for the omtn-android shell.
//!
//! omta's only haptic channel is `navigator.vibrate`, which the Android
//! WebView implements through the app's own `Vibrator` service access: it
//! silently no-ops unless the APK holds `android.permission.VIBRATE` (the
//! permission was never declared before 3.61.3, so every `navigator.vibrate`
//! call site — long-press selection, soft keyboard, session actions — has
//! always been silent on omtn-android). This command exposes the native
//! Vibrator so omta can drive haptics without depending on the WebView API.
//!
//! Introduced as a reusable mechanism with NO omta call site yet (3.61.3):
//! like `clipboard_write_text` / `open_external_url`, it is feature-detected
//! at runtime (try/catch invoke) rather than gated on `OMTN_CONTRACT`, so a
//! newer omta can still OTA onto older omtn builds (no haptics there).

/// Guard against absurd durations (haptic ticks are single-digit ms; the
/// longest useful pattern is a notification-style buzz).
pub const MAX_VIBRATE_MS: u32 = 10_000;

/// Validate the requested duration before handing it to the Vibrator service.
///
/// Pure host-testable function, mirroring the `validate_clipboard_text`
/// pattern so the bound is pinned by unit tests.
pub fn validate_vibrate_duration(duration_ms: u32) -> Result<(), String> {
    if duration_ms == 0 {
        return Err("vibrate duration must be > 0".to_string());
    }
    if duration_ms > MAX_VIBRATE_MS {
        return Err(format!("vibrate duration exceeds {MAX_VIBRATE_MS} ms"));
    }
    Ok(())
}

/// Fire one haptic tick of `duration_ms` via `Vibrator.vibrate(long)`.
///
/// Reuses tao's current Android context + the `jni` attach pattern from
/// `clipboard.rs`. `Context.VIBRATOR_SERVICE` ("vibrator") resolves on every
/// supported API level (deprecated at 31, still functional); the plain
/// `vibrate(long)` overload wraps into a `VibrationEffect` internally.
#[cfg(target_os = "android")]
fn vibrate_via_vibrator_service(duration_ms: u32) -> Result<(), String> {
    use jni::objects::{JObject, JValue};
    use jni::vm::JavaVM;
    use jni::{jni_sig, jni_str};

    type AttachError = Box<dyn std::error::Error + Send + Sync>;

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

    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    vm.attach_current_thread(move |env| -> Result<(), AttachError> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let service_name = env.new_string("vibrator")?;
        let vibrator = env
            .call_method(
                &activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&service_name)],
            )
            .map_err(|e| format!("getSystemService(VIBRATOR) failed: {e}"))?
            .l()?;

        // vibrate(long) returns void — a wrong return-type signature aborts
        // the process under debug builds (CheckJNI), so this must stay "(J)V".
        let fired = env.call_method(
            &vibrator,
            jni_str!("vibrate"),
            jni_sig!("(J)V"),
            &[JValue::Long(i64::from(duration_ms))],
        );
        // A failure here is a thrown Java exception (e.g. SecurityException
        // without VIBRATE); clear it before detaching so it cannot poison
        // the next JNI call on this thread.
        if fired.is_err() {
            let _ = env.exception_clear();
        }
        fired.map_err(|e| format!("Vibrator.vibrate failed: {e}"))?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Fire one haptic tick. The command ships in the mobile crate; on other
/// targets it validates and no-ops, matching how `clipboard_write_text`
/// keeps a uniform registration surface.
#[tauri::command]
pub async fn vibrate(duration_ms: u32) -> Result<(), String> {
    validate_vibrate_duration(duration_ms)?;
    #[cfg(target_os = "android")]
    {
        // JNI is blocking; run it off the async executor like the clipboard callers.
        tokio::task::spawn_blocking(move || vibrate_via_vibrator_service(duration_ms))
            .await
            .map_err(|e| e.to_string())??;
        Ok(())
    }
    #[cfg(target_os = "ios")]
    {
        // TODO(omtn-ios): drive UIImpactFeedbackGenerator via objc2. Until
        // then the call reports failure so a future omta caller can
        // feature-detect and fall back instead of assuming haptics fired.
        Err("vibrate not yet supported on iOS".to_string())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = duration_ms;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_haptic_tick_durations() {
        assert!(validate_vibrate_duration(1).is_ok());
        assert!(validate_vibrate_duration(15).is_ok());
        assert!(validate_vibrate_duration(MAX_VIBRATE_MS).is_ok());
    }

    #[test]
    fn rejects_zero_and_oversized_durations() {
        assert!(validate_vibrate_duration(0).is_err());
        let err = validate_vibrate_duration(MAX_VIBRATE_MS + 1).unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
    }
}
