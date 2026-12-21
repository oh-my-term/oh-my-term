use crate::storage::StorageError;
use jni::objects::{Global, JClass, JObject, JString, JValue};
use jni::vm::JavaVM;
use jni::{jni_sig, jni_str};
use std::sync::OnceLock;

const BILLING_CLASS: &str = "com.ohmyterm.mobile.Billing";

pub(super) struct Cached {
    vm: JavaVM,
    class: Global<JClass<'static>>,
}

static CACHE: OnceLock<Cached> = OnceLock::new();

fn context_ptrs() -> Result<(*mut jni::sys::JavaVM, jni::sys::jobject), String> {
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
    Ok((vm_ptr, activity_ptr))
}

pub(super) fn ensure_init() -> Result<&'static Cached, String> {
    if let Some(c) = CACHE.get() {
        return Ok(c);
    }
    let (vm_ptr, activity_ptr) = context_ptrs()?;
    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    let class = vm
        .attach_current_thread(|env| -> Result<Global<JClass<'static>>, StorageError> {
            let activity = unsafe { JObject::from_raw(env, activity_ptr) };
            // The app classloader pattern (see storage.rs gotcha 1):
            // find_class on an attached thread only sees the system
            // classloader, so resolve Billing through the activity.
            let loader = env
                .call_method(
                    &activity,
                    jni_str!("getClassLoader"),
                    jni_sig!("()Ljava/lang/ClassLoader;"),
                    &[],
                )?
                .l()?;
            let name: JString = env.new_string(BILLING_CLASS)?;
            let class_local = env
                .call_method(
                    &loader,
                    jni_str!("loadClass"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                    &[JValue::Object(&name)],
                )?
                .l()?;
            let class: JClass = env.cast_local::<JClass>(class_local)?;
            // Billing.init(ctx) — idempotent on the Kotlin side; it
            // also seeds Storage (the entitlement blob lives there).
            env.call_static_method(
                &class,
                jni_str!("init"),
                jni_sig!("(Landroid/content/Context;)V"),
                &[JValue::Object(&activity)],
            )?;
            Ok(env.new_cast_global_ref::<JClass>(&class)?)
        })
        .map_err(|e| e.to_string())?;
    let cached = Cached { vm, class };
    // Lost the race with a concurrent init: the existing entry wins.
    let _ = CACHE.set(cached);
    Ok(CACHE.get().expect("set above"))
}

/// Blocking owned-purchase refresh envelope
/// `{"status":…,"entitlement":…,"error":…}`; `strict` (restore) never
/// reports success from a cache (gitea #10 Android parity plan).
pub(super) fn refresh_blocking(timeout_ms: u64, strict: bool) -> Result<String, String> {
    let cached = ensure_init()?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<String, StorageError> {
            let obj = env
                .call_static_method(
                    &cached.class,
                    jni_str!("refreshBlocking"),
                    jni_sig!("(JZ)Ljava/lang/String;"),
                    &[
                        JValue::Long(timeout_ms as i64),
                        JValue::Bool(strict),
                    ],
                )?
                .l()?;
            if obj.is_null() {
                return Err(StorageError::Io(
                    "Billing.refreshBlocking returned null".to_string(),
                ));
            }
            let s = JString::cast_local(env, obj)?;
            Ok(s.try_to_string(env)?)
        })
        .map_err(|e| e.to_string())
}

/// Blocking purchase flow (gitea #10): waits for the flow's REAL
/// terminal state — a post-purchase owned query confirmed the product
/// and committed the snapshot before `ok` ever releases the waiter.
pub(super) fn purchase_blocking(
    product_id: &str,
    timeout_ms: u64,
) -> Result<String, String> {
    let (vm_ptr, activity_ptr) = context_ptrs()?;
    let cached = ensure_init()?;
    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    vm.attach_current_thread(|env| -> Result<String, StorageError> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let id: JString = env.new_string(product_id)?;
        let obj = env
            .call_static_method(
                &cached.class,
                jni_str!("purchaseBlocking"),
                jni_sig!(
                    "(Landroid/app/Activity;Ljava/lang/String;J)Ljava/lang/String;"
                ),
                &[
                    JValue::Object(&activity),
                    JValue::Object(&id),
                    JValue::Long(timeout_ms as i64),
                ],
            )?
            .l()?;
        if obj.is_null() {
            return Err(StorageError::Io(
                "Billing.purchaseBlocking returned null".to_string(),
            ));
        }
        let s = JString::cast_local(env, obj)?;
        Ok(s.try_to_string(env)?)
    })
    .map_err(|e| e.to_string())
}

/// Current committed snapshot envelope — cheap, no Play interaction
/// (the background poller reads it between real refreshes).
pub(super) fn snapshot() -> Result<String, String> {
    let cached = ensure_init()?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<String, StorageError> {
            let obj = env
                .call_static_method(
                    &cached.class,
                    jni_str!("snapshot"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            if obj.is_null() {
                return Err(StorageError::Io(
                    "Billing.snapshot returned null".to_string(),
                ));
            }
            let s = JString::cast_local(env, obj)?;
            Ok(s.try_to_string(env)?)
        })
        .map_err(|e| e.to_string())
}

/// Local-only reset (the Android twin of iOS `debug_reset`): wipe the
/// Kotlin-side persisted blob + in-memory fold, commit a fresh free doc
/// with a bumped revision. Envelope `{"status":"ok","entitlement":{…}}`
/// ("busy" while a purchase flow is live). Play-side truth is untouched.
pub(super) fn reset() -> Result<String, String> {
    let cached = ensure_init()?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<String, StorageError> {
            let obj = env
                .call_static_method(
                    &cached.class,
                    jni_str!("reset"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            if obj.is_null() {
                return Err(StorageError::Io(
                    "Billing.reset returned null".to_string(),
                ));
            }
            let s = JString::cast_local(env, obj)?;
            Ok(s.try_to_string(env)?)
        })
        .map_err(|e| e.to_string())
}

/// Store catalog `{"status":…,"products":[{"id","title","price"}…],…}`.
pub(super) fn products_blocking(timeout_ms: u64) -> Result<String, String> {
    let cached = ensure_init()?;
    cached
        .vm
        .attach_current_thread(|env| -> Result<String, StorageError> {
            let obj = env
                .call_static_method(
                    &cached.class,
                    jni_str!("productsBlocking"),
                    jni_sig!("(J)Ljava/lang/String;"),
                    &[JValue::Long(timeout_ms as i64)],
                )?
                .l()?;
            if obj.is_null() {
                return Err(StorageError::Io(
                    "Billing.productsBlocking returned null".to_string(),
                ));
            }
            let s = JString::cast_local(env, obj)?;
            Ok(s.try_to_string(env)?)
        })
        .map_err(|e| e.to_string())
}
