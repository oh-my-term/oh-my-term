//! Mobile bridges for peer transfer (gitea #19 Phase 3).
//!
//! The system picker returns a `content://` URI on Android; the send path
//! needs a file path, so `PeerSource.copyToCache` copies exactly the picked
//! document into the app cache (no broad storage permission). iOS and
//! desktop-style file URLs convert through `FilePath::into_path`.
//!
//! The same Java object also owns the Wi-Fi `MulticastLock` that mDNS
//! browsing needs on Android (the Wi-Fi stack drops inbound multicast frames
//! for apps that do not hold one).

use std::path::PathBuf;

use tauri_plugin_dialog::FilePath;

#[cfg(not(target_os = "android"))]
pub(crate) fn stage_picked_file(
    _app: &tauri::AppHandle,
    picked: FilePath,
) -> Option<PathBuf> {
    picked.into_path().ok()
}

#[cfg(target_os = "android")]
pub(crate) fn stage_picked_file(
    _app: &tauri::AppHandle,
    picked: FilePath,
) -> Option<PathBuf> {
    match picked {
        FilePath::Path(path) => Some(path),
        FilePath::Url(url) => android_copy_to_cache(&url.to_string())
            .ok()
            .map(PathBuf::from),
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) fn set_multicast_enabled(_enabled: bool) {}

#[cfg(target_os = "android")]
pub(crate) fn set_multicast_enabled(enabled: bool) {
    if let Err(error) = android_set_multicast(enabled) {
        // Discovery still works on networks that deliver multicast anyway;
        // the lock is best-effort, so a failure must not stop the daemon.
        tracing::debug!(%error, "peer: Wi-Fi multicast lock unavailable");
    }
}

#[cfg(target_os = "android")]
#[derive(Debug)]
enum JniError {
    Jni(String),
    Message(String),
}

#[cfg(target_os = "android")]
impl From<jni::errors::Error> for JniError {
    fn from(error: jni::errors::Error) -> Self {
        JniError::Jni(error.to_string())
    }
}

#[cfg(target_os = "android")]
impl From<String> for JniError {
    fn from(message: String) -> Self {
        JniError::Message(message)
    }
}

#[cfg(target_os = "android")]
impl std::fmt::Display for JniError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JniError::Jni(message) | JniError::Message(message) => f.write_str(message),
        }
    }
}

#[cfg(target_os = "android")]
mod android {
    use jni::objects::{Global, JClass, JObject, JString, JValue};
    use jni::sys::jobject;
    use jni::JavaVM;
    use std::sync::OnceLock;

    use super::JniError;

    // Global (not raw jobject) refs: the cache is a process static, so both
    // entries must be Send + Sync; jni 0.22 renamed GlobalRef to Global.
    pub(super) struct Cached {
        pub(super) vm: JavaVM,
        pub(super) class: Global<JClass<'static>>,
        pub(super) context: Global<JObject<'static>>,
    }

    pub(super) fn cached() -> Result<&'static Cached, JniError> {
        static CACHE: OnceLock<Cached> = OnceLock::new();
        if let Some(cached) = CACHE.get() {
            return Ok(cached);
        }
        let ctx = tauri::tao::platform::android::prelude::main_android_context()
            .ok_or_else(|| JniError::Message("no Android context".to_string()))?;
        let vm_ptr = ctx.java_vm as *mut jni::sys::JavaVM;
        if vm_ptr.is_null() {
            return Err(JniError::Message("no JavaVM".to_string()));
        }
        let activity_ptr = ctx.context_jobject as jobject;
        if activity_ptr.is_null() {
            return Err(JniError::Message("no Activity".to_string()));
        }
        let vm = unsafe { JavaVM::from_raw(vm_ptr) };
        let (class, context) = vm.attach_current_thread(|env| -> Result<_, JniError> {
            let activity = unsafe { JObject::from_raw(env, activity_ptr) };
            let loader = env
                .call_method(
                    &activity,
                    jni::jni_str!("getClassLoader"),
                    jni::jni_sig!("()Ljava/lang/ClassLoader;"),
                    &[],
                )?
                .l()?;
            let name: JString = env.new_string("com.ohmyterm.mobile.PeerSource")?;
            let local = env
                .call_method(
                    &loader,
                    jni::jni_str!("loadClass"),
                    jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                    &[JValue::Object(&name)],
                )?
                .l()?;
            Ok((
                env.new_cast_global_ref::<JClass>(&local)?,
                env.new_global_ref(&activity)?,
            ))
        })?;
        let _ = CACHE.set(Cached {
            vm: vm.clone(),
            class,
            context,
        });
        CACHE
            .get()
            .ok_or_else(|| JniError::Message("PeerSource cache init failed".to_string()))
    }
}

#[cfg(target_os = "android")]
fn android_copy_to_cache(uri: &str) -> Result<String, String> {
    use jni::objects::JString;

    let cached = android::cached().map_err(|e| e.to_string())?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<_, JniError> {
            let activity = cached.context.as_obj();
            let juri: JString = env.new_string(uri)?;
            let value = env
                .call_static_method(
                    &*cached.class,
                    jni::jni_str!("copyToCache"),
                    jni::jni_sig!(
                        "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"
                    ),
                    &[jni::objects::JValue::Object(activity), jni::objects::JValue::Object(&juri)],
                )?
                .l()?;
            let text = JString::cast_local(env, value)?;
            Ok(text.try_to_string(env)?)
        })
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
fn android_set_multicast(enabled: bool) -> Result<(), String> {
    use jni::objects::JValue;

    let cached = android::cached().map_err(|e| e.to_string())?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<_, JniError> {
            env.call_static_method(
                &*cached.class,
                jni::jni_str!("setMulticastEnabled"),
                jni::jni_sig!("(Landroid/content/Context;Z)V"),
                &[
                    JValue::Object(cached.context.as_obj()),
                    JValue::Bool(enabled),
                ],
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
pub(crate) fn open_private_received(path: &std::path::Path, mime: &str) -> Result<(), String> {
    use jni::objects::JValue;
    if mime == "application/octet-stream" {
        return Err("save_file_open_blocked: unknown file format".to_string());
    }
    let cached = android::cached().map_err(|e| e.to_string())?;
    let opened = cached.vm.attach_current_thread(|env| -> Result<bool, JniError> {
        let path = env.new_string(path.to_string_lossy())?;
        let mime = env.new_string(mime)?;
        Ok(env.call_static_method(
            &*cached.class,
            jni::jni_str!("openReceived"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z"),
            &[JValue::Object(cached.context.as_obj()), JValue::Object(&path), JValue::Object(&mime)],
        )?.z()?)
    }).map_err(|error| error.to_string())?;
    opened.then_some(()).ok_or_else(|| "no viewer for this file".to_string())
}

#[cfg(target_os = "android")]
pub(crate) fn confirm_receive_android(
    cfg: crate::confirm_dialog::DialogConfirm,
    remember: String,
) -> Result<(bool, bool), String> {
    use jni::objects::JValue;
    let cached = android::cached().map_err(|error| error.to_string())?;
    let choice = cached.vm.attach_current_thread(|env| -> Result<i32, JniError> {
        let title = env.new_string(cfg.title)?;
        let message = env.new_string(cfg.message)?;
        let accept = env.new_string(cfg.ok_label)?;
        let cancel = env.new_string(cfg.cancel_label)?;
        let remember = env.new_string(remember)?;
        Ok(env.call_static_method(
            &*cached.class,
            jni::jni_str!("confirmReceive"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I"),
            &[
                JValue::Object(cached.context.as_obj()), JValue::Object(&title), JValue::Object(&message),
                JValue::Object(&accept), JValue::Object(&cancel), JValue::Object(&remember),
            ],
        )?.i()?)
    }).map_err(|error| error.to_string())?;
    Ok((choice == 1 || choice == 2, choice == 2))
}

#[cfg(target_os = "ios")]
pub(crate) async fn open_received_ios(app: &tauri::AppHandle, path: PathBuf, reveal: bool) -> Result<(), String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(present_received_ios(path, reveal));
    }).map_err(|error| error.to_string())?;
    rx.await.map_err(|error| error.to_string())?
}

#[cfg(target_os = "ios")]
fn present_received_ios(path: PathBuf, reveal: bool) -> Result<(), String> {
    use objc2::{runtime::AnyObject, MainThreadMarker, MainThreadOnly};
    use objc2_foundation::{NSArray, NSString, NSURL};
    use objc2_ui_kit::{UIActivityViewController, UIApplication, UIDocumentPickerMode, UIDocumentPickerViewController};

    let marker = MainThreadMarker::new().ok_or("not on the main thread")?;
    #[allow(deprecated)]
    let window = UIApplication::sharedApplication(marker).keyWindow().ok_or("no active window")?;
    let mut host = window.rootViewController().ok_or("no active view")?;
    while let Some(presented) = host.presentedViewController() {
        host = presented;
    }
    if reveal {
        let folder = path.parent().ok_or("received file has no folder")?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(&folder.to_string_lossy()));
        let folders = NSArray::from_retained_slice(&[NSString::from_str("public.item")]);
        #[allow(deprecated)]
        let picker = UIDocumentPickerViewController::initWithDocumentTypes_inMode(
            UIDocumentPickerViewController::alloc(marker), &folders, UIDocumentPickerMode::Open,
        );
        picker.setDirectoryURL(Some(&url));
        host.presentViewController_animated_completion(&picker, true, None);
    } else {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let items = NSArray::from_slice(&[&*url as &AnyObject]);
        // A native activity sheet hands the file URL to a user-selected viewer.
        let sheet = unsafe {
            UIActivityViewController::initWithActivityItems_applicationActivities(
                UIActivityViewController::alloc(marker), &items, None,
            )
        };
        if let Some(popover) = sheet.popoverPresentationController() {
            let view = host.view().ok_or("no active view")?;
            popover.setSourceView(Some(&view));
            popover.setSourceRect(view.bounds());
        }
        host.presentViewController_animated_completion(&sheet, true, None);
    }
    Ok(())
}
