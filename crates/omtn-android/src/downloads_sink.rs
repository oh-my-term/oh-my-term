//! JNI bridge to `com.ohmyterm.mobile.DownloadsSink` — the native APK
//! download pipeline's final placement step (omtn `apk-installer` feature).
//! Commits a VERIFIED staging file into the system Downloads collection via
//! MediaStore (API 29+, no storage permissions: the app owns its own
//! pending entries).
//!
//! Same constraints as `storage.rs`:
//! 1. `Env::find_class` cannot see app classes from attached native
//!    threads — cache the class via the activity's classloader in `init()`.
//! 2. `init()` may be called from setup() and the first command; guard with
//!    `OnceLock` (the Kotlin side is idempotent too).
//! 3. Use tao's current `AndroidContext`, not the legacy ndk-context global.
//!
//! Callers run on the blocking pool (the shared installer command wraps
//! this in `tokio::task::spawn_blocking`), so `attach_current_thread` is
//! the right entry for every call.

#[cfg(target_os = "android")]
use std::io::Read;
#[cfg(target_os = "android")]
use std::path::Path;
#[cfg(target_os = "android")]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "android")]
use jni::objects::{Global, JClass, JObject, JString, JValue};
#[cfg(target_os = "android")]
use jni::vm::JavaVM;
#[cfg(target_os = "android")]
use jni::{jni_sig, jni_str};

#[cfg(target_os = "android")]
#[derive(Debug, thiserror::Error)]
pub enum DownloadsSinkError {
    #[error("JNI error: {0}")]
    Jni(String),
    #[error("{0}")]
    Java(String),
    #[error("io: {0}")]
    Io(String),
    #[error("not initialized — context not yet attached")]
    NotInitialized,
}

#[cfg(target_os = "android")]
impl From<jni::errors::Error> for DownloadsSinkError {
    fn from(e: jni::errors::Error) -> Self {
        DownloadsSinkError::Jni(e.to_string())
    }
}

#[cfg(target_os = "android")]
struct Cached {
    vm: JavaVM,
    sink_class: Global<JClass<'static>>,
}

#[cfg(target_os = "android")]
static CACHE: std::sync::OnceLock<Cached> = std::sync::OnceLock::new();

#[cfg(target_os = "android")]
static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

/// Call once from Tauri `setup()` (alongside `storage::init`). Caches the
/// JavaVM + the `DownloadsSink` class obtained through the activity's
/// classloader, and forwards `DownloadsSink.init(ctx)`.
#[cfg(target_os = "android")]
pub fn init() -> Result<(), DownloadsSinkError> {
    if CACHE.get().is_some() {
        return Ok(());
    }
    let ctx = tauri::tao::platform::android::prelude::main_android_context()
        .ok_or(DownloadsSinkError::NotInitialized)?;
    let vm_ptr = ctx.java_vm as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() {
        return Err(DownloadsSinkError::NotInitialized);
    }
    let activity_ptr = ctx.context_jobject as jni::sys::jobject;
    if activity_ptr.is_null() {
        return Err(DownloadsSinkError::NotInitialized);
    }
    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    let sink_class = vm.attach_current_thread(|env| -> Result<_, DownloadsSinkError> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let loader = env
            .call_method(
                &activity,
                jni_str!("getClassLoader"),
                jni_sig!("()Ljava/lang/ClassLoader;"),
                &[],
            )?
            .l()?;
        let class_name: JString = env.new_string("com.ohmyterm.mobile.DownloadsSink")?;
        let class_local = env
            .call_method(
                &loader,
                jni_str!("loadClass"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                &[JValue::Object(&class_name)],
            )?
            .l()?;
        let sink_class = env.new_cast_global_ref::<JClass>(&class_local)?;

        // Forward the Kotlin-side init (captures applicationContext) BEFORE
        // the class is cached — every later entry point requires it
        // (activity IS-A Context, pass directly; same as storage.rs).
        env.call_static_method(
            &sink_class,
            jni_str!("init"),
            jni_sig!("(Landroid/content/Context;)V"),
            &[JValue::Object(&activity)],
        )?;
        Ok(sink_class)
    })?;
    let _ = CACHE.set(Cached { vm, sink_class });
    Ok(())
}

#[cfg(target_os = "android")]
fn ensure_init() -> Result<&'static Cached, DownloadsSinkError> {
    init()?;
    CACHE.get().ok_or(DownloadsSinkError::NotInitialized)
}

#[cfg(target_os = "android")]
fn take_pending_exception(env: &mut jni::Env<'_>) -> Option<String> {
    if !env.exception_check() {
        return None;
    }
    let throwable = env.exception_occurred()?;
    env.exception_clear();
    let obj = env
        .call_method(
            &throwable,
            jni_str!("toString"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        )
        .and_then(|v| v.l())
        .ok()?;
    let s = JString::cast_local(env, obj).ok()?;
    s.try_to_string(env).ok()
}

/// Best-effort Java method invocation: pending exceptions become
/// `DownloadsSinkError::Java` with the Kotlin-side message.
#[cfg(target_os = "android")]
macro_rules! call_static {
    ($env:expr, $class:expr, $name:expr, $sig:expr, $($args:expr),*) => {{
        $env.call_static_method($class, $name, $sig, &[$($args),*]).map_err(|e| {
            if let Some(detail) = take_pending_exception($env) {
                DownloadsSinkError::Java(detail)
            } else {
                DownloadsSinkError::Jni(e.to_string())
            }
        })
    }};
}

#[cfg(target_os = "android")]
fn mime_type_for(artifact_key: &str) -> &'static str {
    let lower = artifact_key.to_ascii_lowercase();
    if lower.ends_with(".apk") {
        "application/vnd.android.package-archive"
    } else if lower.ends_with(".zip") {
        "application/zip"
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        "application/gzip"
    } else {
        "application/octet-stream"
    }
}

/// Commit the verified staging file into the system Downloads collection.
/// Returns the user-visible location (`Download/<name>`). The staging file
/// itself is removed by the caller (shared save command) either way.
#[cfg(target_os = "android")]
pub fn commit_to_downloads(staging_path: &Path, artifact_key: &str) -> Result<String, String> {
    let cached = ensure_init().map_err(|e| e.to_string())?;
    let handle = format!("dl-{}", NEXT_HANDLE.fetch_add(1, Ordering::Relaxed));
    let mime = mime_type_for(artifact_key);
    let result = (|| -> Result<String, DownloadsSinkError> {
        let mut file =
            std::fs::File::open(staging_path).map_err(|e| DownloadsSinkError::Io(e.to_string()))?;
        cached.vm.attach_current_thread(|env| -> Result<String, DownloadsSinkError> {
            let jhandle: JString = env.new_string(&handle)?;
            let jname: JString = env.new_string(artifact_key)?;
            let jmime: JString = env.new_string(mime)?;
            call_static!(
                env,
                &cached.sink_class,
                jni_str!("open"),
                jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
                JValue::Object(&JObject::from(jhandle)),
                JValue::Object(&JObject::from(jname)),
                JValue::Object(&JObject::from(jmime))
            )?;

            let commit = |env: &mut jni::Env<'_>, ok: bool| -> Result<(), DownloadsSinkError> {
                let jhandle: JString = env.new_string(&handle)?;
                let call = call_static!(
                    env,
                    &cached.sink_class,
                    jni_str!("close"),
                    jni_sig!("(Ljava/lang/String;Z)Ljava/lang/String;"),
                    JValue::Object(&JObject::from(jhandle)),
                    JValue::Bool(ok)
                );
                match call {
                    Ok(_) => Ok(()),
                    // Best-effort rollback: if the rollback close itself
                    // failed there is nothing more to do about it.
                    Err(DownloadsSinkError::Java(_detail)) if !ok => Ok(()),
                    Err(e) => Err(e),
                }
            };

            let mut chunk = [0u8; 64 * 1024];
            loop {
                let read = file
                    .read(&mut chunk)
                    .map_err(|e| DownloadsSinkError::Io(e.to_string()))?;
                if read == 0 {
                    break;
                }
                let jhandle: JString = env.new_string(&handle)?;
                let jbytes = env.byte_array_from_slice(&chunk[..read])?;
                if let Err(e) = call_static!(
                    env,
                    &cached.sink_class,
                    jni_str!("write"),
                    jni_sig!("(Ljava/lang/String;[B)V"),
                    JValue::Object(&JObject::from(jhandle)),
                    JValue::Object(&JObject::from(jbytes))
                ) {
                    // Failure mid-stream: delete the pending entry so no
                    // half-written file shows up in Downloads.
                    let _ = commit(env, false);
                    return Err(e);
                }
            }
            commit(env, true)?;
            Ok(format!("Download/{artifact_key}"))
        })
    })();

    // A Rust-side error after open() may have left a live pending entry —
    // roll it back best-effort.
    if result.is_err() {
        let _ = cached
            .vm
            .attach_current_thread(|env| -> Result<(), DownloadsSinkError> {
                let jhandle: JString = env.new_string(&handle)?;
                let _ = call_static!(
                    env,
                    &cached.sink_class,
                    jni_str!("close"),
                    jni_sig!("(Ljava/lang/String;Z)V"),
                    JValue::Object(&JObject::from(jhandle)),
                    JValue::Bool(false)
                );
                Ok(())
            });
    }
    result.map_err(|e| e.to_string())
}

#[cfg(not(target_os = "android"))]
pub fn commit_to_downloads(_staging_path: &Path, _artifact_key: &str) -> Result<String, String> {
    Err("not supported on host".to_string())
}

// --- Files tab save bridge (oh-my-term#30): chunked placement API ---
// Unlike commit_to_downloads (one staging file streamed in a single call),
// the save_file commands drive the sink one IPC hop at a time: begin opens
// the IS_PENDING row, write_chunk appends, finish commits or rolls back.
// open_saved/open_downloads back the completion modal's actions.

/// Open a pending Downloads row (Kotlin `open`), rejecting below Q.
/// Returns the row's content URI: MediaStore may rename the row on a
/// display-name collision, so the URI — not the requested name — is the
/// row's identity for the later "open file" action.
#[cfg(target_os = "android")]
pub fn begin(handle: &str, display_name: &str, mime: &str) -> Result<String, String> {
    let cached = ensure_init().map_err(|e| e.to_string())?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<String, DownloadsSinkError> {
            let jhandle: JString = env.new_string(handle)?;
            let jname: JString = env.new_string(display_name)?;
            let jmime: JString = env.new_string(mime)?;
            let ret = call_static!(
                env,
                &cached.sink_class,
                jni_str!("open"),
                jni_sig!(
                    "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"
                ),
                JValue::Object(&JObject::from(jhandle)),
                JValue::Object(&JObject::from(jname)),
                JValue::Object(&JObject::from(jmime))
            )?;
            let juri = ret
                .l()
                .map_err(|e| DownloadsSinkError::Jni(e.to_string()))?;
            let uri = JString::cast_local(env, juri)
                .map_err(|e| DownloadsSinkError::Jni(e.to_string()))?
                .try_to_string(env)
                .map_err(|e| DownloadsSinkError::Jni(e.to_string()))?;
            Ok(uri.to_string())
        })
        .map_err(|e| e.to_string())
}

/// Append one decoded chunk to the pending row.
#[cfg(target_os = "android")]
pub fn write_chunk(handle: &str, bytes: &[u8]) -> Result<(), String> {
    let cached = ensure_init().map_err(|e| e.to_string())?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<(), DownloadsSinkError> {
            let jhandle: JString = env.new_string(handle)?;
            let jbytes = env.byte_array_from_slice(bytes)?;
            call_static!(
                env,
                &cached.sink_class,
                jni_str!("write"),
                jni_sig!("(Ljava/lang/String;[B)V"),
                JValue::Object(&JObject::from(jhandle)),
                JValue::Object(&JObject::from(jbytes))
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())
}

/// Commit (ok=true) or roll back (ok=false) the pending row. Returns the
/// row's FINAL display name after a publish (MediaStore renames on
/// collision); empty after a rollback.
#[cfg(target_os = "android")]
pub fn finish(handle: &str, ok: bool) -> Result<String, String> {
    let cached = ensure_init().map_err(|e| e.to_string())?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<String, DownloadsSinkError> {
            let jhandle: JString = env.new_string(handle)?;
            let ret = call_static!(
                env,
                &cached.sink_class,
                jni_str!("close"),
                jni_sig!("(Ljava/lang/String;Z)Ljava/lang/String;"),
                JValue::Object(&JObject::from(jhandle)),
                JValue::Bool(ok)
            )?;
            let jname = ret
                .l()
                .map_err(|e| DownloadsSinkError::Jni(e.to_string()))?;
            let name = JString::cast_local(env, jname)
                .map_err(|e| DownloadsSinkError::Jni(e.to_string()))?
                .try_to_string(env)
                .map_err(|e| DownloadsSinkError::Jni(e.to_string()))?;
            Ok(name.to_string())
        })
        .map_err(|e| e.to_string())
}

/// ACTION_VIEW the committed file by its retained row URI — identity from
/// the URI, never a display-name re-query (a collision rename would make
/// the name resolve to a stale row).
#[cfg(target_os = "android")]
pub fn open_saved(row_uri: &str, mime: &str) -> Result<(), String> {
    let cached = ensure_init().map_err(|e| e.to_string())?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<(), DownloadsSinkError> {
            let juri: JString = env.new_string(row_uri)?;
            let jmime: JString = env.new_string(mime)?;
            call_static!(
                env,
                &cached.sink_class,
                jni_str!("openSaved"),
                jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                JValue::Object(&JObject::from(juri)),
                JValue::Object(&JObject::from(jmime))
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())
}

/// Resolve the user-visible path of a file published in the Downloads collection.
#[cfg(target_os = "android")]
pub fn local_download_path(name: &str) -> std::path::PathBuf {
    let path = ensure_init().ok().and_then(|cached| {
        cached.vm.attach_current_thread(|env| -> Result<String, DownloadsSinkError> {
            let name = env.new_string(name)?;
            let value = call_static!(
                env, &cached.sink_class, jni_str!("localDownloadPath"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                JValue::Object(&name)
            )?.l()?;
            Ok(JString::cast_local(env, value)?.try_to_string(env)?)
        }).ok()
    });
    path.map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from("Download").join(name))
}

/// Check whether a committed MediaStore Downloads row still exists on device.
#[cfg(target_os = "android")]
pub fn saved_exists(row_uri: &str) -> bool {
    let Ok(cached) = ensure_init() else {
        return false;
    };
    cached
        .vm
        .attach_current_thread(|env| -> Result<bool, DownloadsSinkError> {
            let juri: JString = env.new_string(row_uri)?;
            let val = call_static!(
                env,
                &cached.sink_class,
                jni_str!("savedExists"),
                jni_sig!("(Ljava/lang/String;)Z"),
                JValue::Object(&JObject::from(juri))
            )?;
            Ok(val.z().unwrap_or(false))
        })
        .unwrap_or(false)
}

/// Jump to the system Downloads collection (the Android "reveal").
#[cfg(target_os = "android")]
pub fn open_downloads() -> Result<(), String> {
    let cached = ensure_init().map_err(|e| e.to_string())?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<(), DownloadsSinkError> {
            // Zero-arg call: the call_static! macro's `&[$($args),*]` cannot
            // infer the element type of an empty array, so this is a direct
            // invocation with an explicit empty slice.
            env.call_static_method(
                &cached.sink_class,
                jni_str!("openDownloads"),
                jni_sig!("()V"),
                &[] as &[JValue],
            )
            .map_err(|e| {
                if let Some(detail) = take_pending_exception(env) {
                    DownloadsSinkError::Java(detail)
                } else {
                    DownloadsSinkError::Jni(e.to_string())
                }
            })?;
            Ok(())
        })
        .map_err(|e| e.to_string())
}

/// Host stubs: the save_file commands compile off-Android (host tests,
/// iOS builds) but the sink is Android-only — same symmetry as
/// commit_to_downloads above.
#[cfg(not(target_os = "android"))]
pub fn begin(_handle: &str, _display_name: &str, _mime: &str) -> Result<(), String> {
    Err("not supported on host".to_string())
}

#[cfg(not(target_os = "android"))]
pub fn write_chunk(_handle: &str, _bytes: &[u8]) -> Result<(), String> {
    Err("not supported on host".to_string())
}

#[cfg(not(target_os = "android"))]
pub fn finish(_handle: &str, _ok: bool) -> Result<(), String> {
    Err("not supported on host".to_string())
}

#[cfg(not(target_os = "android"))]
pub fn open_saved(_display_name: &str, _mime: &str) -> Result<(), String> {
    Err("not supported on host".to_string())
}

#[cfg(not(target_os = "android"))]
pub fn open_downloads() -> Result<(), String> {
    Err("not supported on host".to_string())
}

#[cfg(not(target_os = "android"))]
pub fn saved_exists(_row_uri: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn host_build_has_no_android_sink() {
        // Host-stub symmetry: the shared save command compiles everywhere,
        // and its Android placement step is the only platform seam.
        assert_eq!(
            super::commit_to_downloads(std::path::Path::new("/tmp/x"), "a.apk"),
            Err("not supported on host".to_string())
        );
    }

    #[cfg(target_os = "android")]
    #[test]
    fn mime_types_cover_the_artifact_families() {
        assert_eq!(
            super::mime_type_for("omtn-android-v1.0.0.apk"),
            "application/vnd.android.package-archive"
        );
        assert_eq!(super::mime_type_for("bundle.zip"), "application/zip");
        assert_eq!(
            super::mime_type_for("bundle.app.tar.gz"),
            "application/gzip"
        );
        assert_eq!(super::mime_type_for("blob.bin"), "application/octet-stream");
    }
}
