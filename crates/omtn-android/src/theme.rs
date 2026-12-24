//! Native surface updates for the optional omtn color-theme capability.
//!
//! The Android WebView does not expose Tauri's desktop window background/theme
//! operations. The small JNI bridge below calls a public method on the app's
//! `MainActivity`; that method performs all view and system-bar mutations on
//! Android's UI thread.

use crate::omtn_theme::ThemeRequest;

#[cfg(target_os = "android")]
fn apply_android_theme(theme: ThemeRequest) -> Result<(), String> {
    use jni::objects::{JObject, JValue};
    use jni::vm::JavaVM;
    use jni::{jni_sig, jni_str};

    type AttachError = Box<dyn std::error::Error + Send + Sync>;

    let context = tauri::tao::platform::android::prelude::main_android_context()
        .ok_or_else(|| "android context not available".to_string())?;
    let vm_ptr = context.java_vm as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() {
        return Err("android JavaVM not available".to_string());
    }
    let activity_ptr = context.context_jobject as jni::sys::jobject;
    if activity_ptr.is_null() {
        return Err("android activity context not available".to_string());
    }

    // The JNI body stays inside the attach closure so all local references are
    // released before the thread detaches.
    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    vm.attach_current_thread(move |env| -> Result<(), AttachError> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let applied = env.call_method(
            &activity,
            jni_str!("applyOmtnTheme"),
            jni_sig!("(ZIII)V"),
            &[
                JValue::Bool(theme.dark),
                JValue::Int(theme.background.argb()),
                JValue::Int(theme.foreground.argb()),
                JValue::Int(theme.accent.argb()),
            ],
        );
        // A Java exception must be cleared before detaching or a later JNI
        // call on the attached worker thread can observe the stale exception.
        if applied.is_err() {
            let _ = env.exception_clear();
        }
        applied.map_err(|error| format!("MainActivity.applyOmtnTheme failed: {error}"))?;
        Ok(())
    })
    .map_err(|error| error.to_string())
}

/// Apply a validated theme through the platform-specific native mechanism.
pub async fn apply_native_theme(
    window: &tauri::WebviewWindow,
    theme: ThemeRequest,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = window;
        // JNI attachment and method dispatch can block, so keep them off the
        // async executor. MainActivity posts the actual view work to its UI
        // thread before returning from the Java method.
        tokio::task::spawn_blocking(move || apply_android_theme(theme))
            .await
            .map_err(|error| error.to_string())??;
        return Ok(());
    }

    #[cfg(target_os = "ios")]
    {
        return apply_ios_theme(window, theme).await;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        // The mobile crate's host target exists for source and command tests;
        // desktop rendering is implemented by omtn-desktop.
        let _ = (window, theme);
        Ok(())
    }
}

#[cfg(target_os = "ios")]
async fn apply_ios_theme(
    window: &tauri::WebviewWindow,
    theme: ThemeRequest,
) -> Result<(), String> {
    use tokio::sync::oneshot;

    let (tx, rx) = oneshot::channel::<Result<(), String>>();
    let dispatched = window.with_webview(move |wv| {
        let outcome = (|| unsafe {
            use objc2::rc::Retained;
            use objc2::runtime::AnyObject;
            use objc2::{class, msg_send};

            // UIUserInterfaceStyleLight = 1, UIUserInterfaceStyleDark = 2.
            let style: isize = if theme.dark { 2 } else { 1 };
            let r = f64::from(theme.background.red) / 255.0;
            let g = f64::from(theme.background.green) / 255.0;
            let b = f64::from(theme.background.blue) / 255.0;
            let color: Retained<AnyObject> = msg_send![
                class!(UIColor),
                colorWithRed: r,
                green: g,
                blue: b,
                alpha: 1.0f64
            ];

            let wk = &*(wv.inner() as *const AnyObject);
            let _: () = msg_send![wk, setOverrideUserInterfaceStyle: style];
            let _: () = msg_send![wk, setBackgroundColor: &*color];

            let scroll_view: Retained<AnyObject> = msg_send![wk, scrollView];
            let _: () = msg_send![&*scroll_view, setBackgroundColor: &*color];

            let superview: Option<Retained<AnyObject>> = msg_send![wk, superview];
            if let Some(ref sv) = superview {
                let _: () = msg_send![&**sv, setBackgroundColor: &*color];
            }

            let ui_window: Option<Retained<AnyObject>> = msg_send![wk, window];
            if let Some(ref win) = ui_window {
                let _: () = msg_send![&**win, setOverrideUserInterfaceStyle: style];
                let _: () = msg_send![&**win, setBackgroundColor: &*color];
            }
            Ok(())
        })();
        let _ = tx.send(outcome);
    });
    dispatched.map_err(|error| format!("iOS theme dispatch failed: {error}"))?;
    rx.await
        .map_err(|_| "iOS theme main-thread callback dropped".to_string())?
}
