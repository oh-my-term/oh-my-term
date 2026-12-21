//! `open_external_url` — mobile counterpart of the desktop shell command.
//!
//! The download modal and terminal URL links route clicks through
//! `openExternalUrl` (web/src/js/shell_bridge.js), which invokes this command on
//! mobile shells (contract ≥ 5). On Android the WebView has no
//! `DownloadListener`/`onCreateWindow`, so `window.open(target="_blank")` is a
//! silent no-op — we must hand the URL to the system ourselves via an
//! `ACTION_VIEW` intent, which lets the user's browser (or download handler)
//! fetch the artifact. Mirrors `crates/omtn-desktop/src/main.rs::open_external_url`.

/// Validate that `url` is an absolute http(s) URL.
///
/// Kept as a pure host-testable function (no Android/JNI) so the scheme guard
/// is pinned by unit tests. Mirrors the desktop validator verbatim.
pub fn validate_external_url(url: &str) -> Result<url::Url, String> {
    let parsed: url::Url = url.parse().map_err(|e: url::ParseError| e.to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("external URL must use http:// or https://".to_string());
    }
    Ok(parsed)
}

/// App Store links must bypass SFSafariViewController on iOS so UIApplication
/// hands them directly to the native App Store app instead of trapping them in
/// an in-app browser sheet.
pub fn ios_uses_system_open(url: &url::Url) -> bool {
    matches!(
        url.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("apps.apple.com" | "itunes.apple.com")
    )
}

/// Fire `ACTION_VIEW` for `url` on Android, letting the system browser/download
/// handler process it. Reuses tao's current Android context + the `jni` attach
/// pattern from `storage.rs`. Android framework classes (`android/net/Uri`,
/// `android/content/Intent`) live on the boot classpath, so `find_class` resolves
/// them directly from an attached native thread — no activity-classloader dance
/// (that workaround in `storage.rs` is only for app classes such as
/// `com.ohmyterm.mobile.Storage`).
#[cfg(target_os = "android")]
pub(super) fn open_via_intent(url: &str) -> Result<(), String> {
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
        // Uri.parse(url) → android.net.Uri
        let uri_class = env.find_class(jni_str!("android/net/Uri"))?;
        let url_jstr: JString = env.new_string(url)?;
        let uri = env
            .call_static_method(
                &uri_class,
                jni_str!("parse"),
                jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
                &[JValue::Object(&url_jstr)],
            )?
            .l()?;

        // new Intent(ACTION_VIEW, uri)
        let action = env.new_string("android.intent.action.VIEW")?;
        let intent_class = env.find_class(jni_str!("android/content/Intent"))?;
        let intent = env.new_object(
            &intent_class,
            jni_sig!("(Ljava/lang/String;Landroid/net/Uri;)V"),
            &[JValue::Object(&action), JValue::Object(&uri)],
        )?;

        // FLAG_ACTIVITY_NEW_TASK — required because we start from the application
        // context, not an Activity. android.content.Intent.FLAG_ACTIVITY_NEW_TASK.
        const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
        let _ = env.call_method(
            &intent,
            jni_str!("addFlags"),
            jni_sig!("(I)Landroid/content/Intent;"),
            &[JValue::Int(FLAG_ACTIVITY_NEW_TASK)],
        )?;

        // applicationContext.startActivity(intent). The Activity IS-A Context, but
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
            &[JValue::Object(&intent)],
        )?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Open `url` in the system handler. Android fires an `ACTION_VIEW` intent;
/// the mobile crate only ships on Android, so other targets are a no-op (the
/// desktop crate owns its own `open_external_url`).
#[tauri::command]
pub async fn open_external_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let parsed = validate_external_url(&url)?;
    #[cfg(not(target_os = "ios"))]
    let _ = &parsed;
    #[cfg(target_os = "android")]
    {
        // JNI is blocking; run it off the async executor like the storage callers.
        tokio::task::spawn_blocking(move || open_via_intent(&url))
            .await
            .map_err(|e| e.to_string())??;
    }
    #[cfg(target_os = "ios")]
    {
        // OAuth consent surface (Google plan B, Feishu) presented as an
        // SFSafariViewController ("inAppBrowser" is the opener plugin's
        // spelling): it sheets over our window with the system Done button,
        // so the user always has a visible way back — a full UIApplication
        // open switched to Safari and the only way back felt like killing
        // the app (TestFlight build-2 feedback). SFSafariViewController
        // shares Safari's cookie jar, so sign-in state carries over, and it
        // is an approved OAuth container (AppAuth-iOS's default). The
        // authorize flow completes inside the sheet and the page keeps
        // claiming the parked result by polling, so no shell-side resume is
        // needed. Trade-off accepted for now: universal links are inert
        // inside the sheet, so the Feishu native app is NOT pulled up from
        // here — revisit with a provider-aware presentation (or
        // ASWebAuthenticationSession + callback scheme) if that matters more
        // than the always-visible close button.
        use tauri_plugin_opener::OpenerExt;
        let target = if ios_uses_system_open(&parsed) {
            None
        } else {
            Some("inAppBrowser")
        };
        app.opener()
            .open_url(&url, target)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_os = "ios"))]
    let _ = &app;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_absolute_http_and_https_urls() {
        assert!(validate_external_url("https://example.com/dist/app.apk").is_ok());
        assert!(validate_external_url("http://10.0.0.1:8080/dist/app.zip").is_ok());
    }

    #[test]
    fn rejects_non_web_schemes() {
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("intent://x#Intent;scheme=zxing;end").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("data:text/html,<p>").is_err());
        assert!(validate_external_url("omt-web://localhost/terminal.html").is_err());
    }

    #[test]
    fn rejects_unparseable_input() {
        assert!(validate_external_url("not a url").is_err());
        assert!(validate_external_url("").is_err());
        assert!(validate_external_url("/dist/app.apk").is_err());
    }

    #[test]
    fn ios_routes_app_store_links_to_system_open() {
        let store = validate_external_url("https://apps.apple.com/app/id6812598428").unwrap();
        let itunes = validate_external_url("https://itunes.apple.com/app/id6812598428").unwrap();
        let web = validate_external_url("https://ohmyterm.com/").unwrap();
        assert!(ios_uses_system_open(&store));
        assert!(ios_uses_system_open(&itunes));
        assert!(!ios_uses_system_open(&web));
    }
}
