//! Persistent storage for the omtn mobile crate.
//!
//! * Android — JNI bridge to `com.ohmyterm.mobile.Storage`
//!   (EncryptedSharedPreferences). Gotchas (from P0.4 PoC):
//!
//!   1. `Env::find_class` does NOT see app classes from a native thread that
//!      was attached by JVM at runtime — it uses the system classloader. We
//!      must cache the `Storage` class via the activity's classloader
//!      (`getClassLoader`) and hold it as a `Global` for the process lifetime.
//!
//!   2. `init(ctx)` may be called multiple times (setup() race + first
//!      command); the Kotlin side is already idempotent; we still guard on the
//!      Rust side with `OnceLock` + double-check init.
//!
//!   3. tao owns the Android context. Use its current `AndroidContext` rather
//!      than the legacy `ndk-context` global removed by tao 0.35.
//!
//! * iOS — Keychain (B2-b step 8, contract b2b §5): one kSecClassGenericPassword
//!   item per key (service `cn.ohmyterm.omtn.storage`, account = the storage
//!   key, raw bytes via kSecValueData, kSecAttrAccessibleAfterFirstUnlock-
//!   ThisDeviceOnly — device-local, no iCloud/new-device migration, and
//!   entries survive an on-device uninstall/reinstall). The pre-Keychain file
//!   backend (`$HOME/Library/Application Support/omtn-storage`, one file per
//!   key, 0600) is migrated lazily per key — read file → write Keychain →
//!   verify readback → delete file; any failure keeps the file so the next
//!   call retries (idempotent; see `migrate_legacy_key`). Callers cannot
//!   tell the implementations apart: same keys, same byte values.
//!
//! All I/O runs on the calling thread (already blocking-pool in callers —
//! Tauri commands that use storage are wrapped in `tokio::task::spawn_blocking`).

#[cfg(target_os = "android")]
use std::sync::OnceLock;

#[cfg(target_os = "android")]
use jni::objects::{Global, JByteArray, JClass, JObject, JString, JValue};
#[cfg(target_os = "android")]
use jni::vm::JavaVM;
#[cfg(target_os = "android")]
use jni::{jni_sig, jni_str};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[cfg(target_os = "android")]
    #[error("JNI error: {0}")]
    Jni(String),
    #[cfg(target_os = "android")]
    #[error("master key permanently invalidated — device credential changed")]
    KeyInvalidated,
    #[error("not initialized — context not yet attached")]
    NotInitialized,
    #[error("io: {0}")]
    Io(String),
}

#[cfg(target_os = "android")]
impl From<jni::errors::Error> for StorageError {
    fn from(e: jni::errors::Error) -> Self {
        StorageError::Jni(e.to_string())
    }
}

#[cfg(target_os = "android")]
struct Cached {
    vm: JavaVM,
    storage_class: Global<JClass<'static>>,
}

#[cfg(target_os = "android")]
static CACHE: OnceLock<Cached> = OnceLock::new();

/// Call once from Tauri `setup()`. Obtains the `JavaVM` + activity classloader
/// from tao's Android context, caches the `Storage` class, and invokes
/// `Storage.init(ctx)`.
///
/// # Gotcha 1 — classloader
/// `Env::find_class` uses the **system** classloader on attached native threads
/// and cannot resolve app classes like `com.ohmyterm.mobile.Storage`.  We must go
/// through `activity.getClassLoader().loadClass(...)` and cache the resulting
/// `Class` object as a `Global`.
///
/// # Gotcha 2 — idempotency
/// Tauri's `setup()` callback may race the first Tauri command.  Both call
/// `init()`, so we guard with `OnceLock`; the Kotlin side has its own
/// double-checked init too.
///
/// # Gotcha 3 — context pointer
/// tao's `context_jobject` is the raw `Activity *`, which IS-A
/// `android.content.Context`, so we pass it directly to `Storage.init(ctx)`.
#[cfg(target_os = "android")]
pub fn init() -> Result<(), StorageError> {
    if CACHE.get().is_some() {
        return Ok(());
    }

    let ctx = tauri::tao::platform::android::prelude::main_android_context()
        .ok_or(StorageError::NotInitialized)?;
    let vm_ptr = ctx.java_vm as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() {
        return Err(StorageError::NotInitialized);
    }
    let activity_ptr = ctx.context_jobject as jni::sys::jobject;
    if activity_ptr.is_null() {
        return Err(StorageError::NotInitialized);
    }

    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    // The JNI body runs inside the attach closure (jni 0.22 API) so local refs
    // drop before we move `vm` into CACHE; only the Global class ref escapes.
    let storage_class = vm.attach_current_thread(|env| -> Result<_, StorageError> {
        // A Java exception left pending by an earlier JNI call on this thread
        // makes EVERY later call fail with "Java exception was thrown" — JNI
        // keeps throwing it into the next call. Clear it here so one failed
        // bridge call cannot wedge storage/asset/download init for the process.
        if env.exception_check() {
            let detail = take_pending_java_exception(env);
            tracing::warn!("cleared stale pending Java exception before storage init: {detail}");
        }
        let run = (|| -> Result<_, StorageError> {
            let activity = unsafe { JObject::from_raw(env, activity_ptr) };
            let step = |name: &'static str, error: jni::errors::Error| {
                StorageError::Jni(format!("{name}: {error}"))
            };
            // The activity's classloader is the only one that sees app classes
            // (JNI FindClass on an attached native thread uses the system
            // loader).
            let loader = env
                .call_method(
                    &activity,
                    jni_str!("getClassLoader"),
                    jni_sig!("()Ljava/lang/ClassLoader;"),
                    &[],
                )
                .map_err(|e| step("getClassLoader", e))?
                .l()
                .map_err(|e| step("getClassLoader.l", e))?;
            let class_name: JString = env.new_string("com.ohmyterm.mobile.Storage")?;
            let storage_class_local = env
                .call_method(
                    &loader,
                    jni_str!("loadClass"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                    &[JValue::Object(&class_name)],
                )
                .map_err(|e| step("loadClass", e))?
                .l()
                .map_err(|e| step("loadClass.l", e))?;
            let storage_class = env
                .new_cast_global_ref::<JClass>(&storage_class_local)
                .map_err(|e| step("new_cast_global_ref", e))?;

            // Call Storage.init(ctx) — activity IS-A Context, pass directly.
            env.call_static_method(
                &storage_class,
                jni_str!("init"),
                jni_sig!("(Landroid/content/Context;)V"),
                &[JValue::Object(&activity)],
            )
            .map_err(|e| step("init", e))?;
            Ok(storage_class)
        })();
        if run.is_err() && env.exception_check() {
            // jni surfaces only "Java exception was thrown"; report the real
            // class/message before clearing it, otherwise a storage failure at
            // startup is undiagnosable from field logs.
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                env.exception_catch()
            }));
            match caught {
                Ok(Ok(())) => tracing::warn!("storage init: no pending exception to report"),
                Ok(Err(error)) => tracing::error!("storage init java exception: {error}"),
                Err(_) => tracing::error!("storage init: exception_catch panicked"),
            }
        }
        run
    })?;

    let _ = CACHE.set(Cached { vm, storage_class });
    Ok(())
}

/// Take (and clear) the Java exception pending on this thread, rendered as
/// `class: message`. A pending exception poisons every later JNI call on the
/// same thread, so every failure path that reports one must clear it.
#[cfg(target_os = "android")]
fn take_pending_java_exception(env: &mut jni::Env<'_>) -> String {
    let Some(throwable) = env.exception_occurred() else {
        return "none".to_string();
    };
    let text = env
        .call_method(
            &throwable,
            jni_str!("toString"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        )
        .ok()
        .and_then(|value| value.l().ok())
        .and_then(|object| JString::cast_local(env, object).ok())
        .and_then(|text| text.try_to_string(env).ok())
        .unwrap_or_else(|| "<unreadable exception>".to_string());
    env.exception_clear();
    text
}

#[cfg(target_os = "android")]
fn ensure_init() -> Result<&'static Cached, StorageError> {
    if let Some(c) = CACHE.get() {
        return Ok(c);
    }
    init()?;
    CACHE.get().ok_or(StorageError::NotInitialized)
}

#[cfg(target_os = "android")]
pub fn set_secret(key: &str, value: &[u8]) -> Result<(), StorageError> {
    let c = ensure_init()?;
    c.vm.attach_current_thread(|env| -> Result<(), StorageError> {
        let jkey: JString = env.new_string(key)?;
        let jval = env.byte_array_from_slice(value)?;
        env.call_static_method(
            &c.storage_class,
            jni_str!("setSecret"),
            jni_sig!("(Ljava/lang/String;[B)V"),
            &[
                JValue::Object(&JObject::from(jkey)),
                JValue::Object(&JObject::from(jval)),
            ],
        )?;
        Ok(())
    })
}

#[cfg(target_os = "android")]
pub fn get_secret(key: &str) -> Result<Option<Vec<u8>>, StorageError> {
    let c = ensure_init()?;
    let bytes =
        c.vm.attach_current_thread(|env| -> Result<Option<Vec<u8>>, StorageError> {
            let jkey: JString = env.new_string(key)?;
            let obj = env
                .call_static_method(
                    &c.storage_class,
                    jni_str!("getSecret"),
                    jni_sig!("(Ljava/lang/String;)[B"),
                    &[JValue::Object(&JObject::from(jkey))],
                )?
                .l()?;
            if obj.is_null() {
                return Ok(None);
            }
            let arr = env.cast_local::<JByteArray>(obj)?;
            let bytes = env.convert_byte_array(&arr)?;
            Ok(Some(bytes))
        })?;
    Ok(bytes)
}

#[cfg(target_os = "android")]
pub fn remove_secret(key: &str) -> Result<(), StorageError> {
    let c = ensure_init()?;
    c.vm.attach_current_thread(|env| -> Result<(), StorageError> {
        let jkey: JString = env.new_string(key)?;
        env.call_static_method(
            &c.storage_class,
            jni_str!("removeSecret"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[JValue::Object(&JObject::from(jkey))],
        )?;
        Ok(())
    })
}

#[cfg(target_os = "android")]
pub fn has_key(key: &str) -> Result<bool, StorageError> {
    let c = ensure_init()?;
    let v =
        c.vm.attach_current_thread(|env| -> Result<bool, StorageError> {
            let jkey: JString = env.new_string(key)?;
            let v = env
                .call_static_method(
                    &c.storage_class,
                    jni_str!("hasKey"),
                    jni_sig!("(Ljava/lang/String;)Z"),
                    &[JValue::Object(&JObject::from(jkey))],
                )?
                .z()?;
            Ok(v)
        })?;
    Ok(v)
}

#[cfg(target_os = "android")]
pub fn consume_notice() -> Result<Option<String>, StorageError> {
    let c = ensure_init()?;
    c.vm.attach_current_thread(|env| -> Result<Option<String>, StorageError> {
        let obj = match env.call_static_method(
            &c.storage_class,
            jni_str!("consumeNotice"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        ) {
            Ok(v) => v.l()?,
            Err(e) => {
                if let Some(detail) = take_pending_exception(env) {
                    return Err(StorageError::Io(detail));
                }
                return Err(StorageError::Jni(e.to_string()));
            }
        };
        if obj.is_null() {
            return Ok(None);
        }
        let s = JString::cast_local(env, obj)?;
        Ok(Some(s.try_to_string(env)?))
    })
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

/// Read a file from the APK `assets/` directory via the Android `AssetManager`.
/// `name` is relative to `assets/` (e.g., `"web-bundle/bundle.tar.gz"`).
#[cfg(target_os = "android")]
pub fn read_asset(name: &str) -> Result<Vec<u8>, StorageError> {
    let c = ensure_init()?;
    c.vm.attach_current_thread(|env| -> Result<Vec<u8>, StorageError> {
        if env.exception_check() {
            let detail = take_pending_java_exception(env);
            tracing::warn!("cleared stale pending Java exception before asset read: {detail}");
        }
        let run = (|| -> Result<Vec<u8>, StorageError> {
        let ctx = tauri::tao::platform::android::prelude::main_android_context()
            .ok_or(StorageError::NotInitialized)?;
        let activity = unsafe { JObject::from_raw(env, ctx.context_jobject as jni::sys::jobject) };

        let assets = env
            .call_method(
                &activity,
                jni_str!("getAssets"),
                jni_sig!("()Landroid/content/res/AssetManager;"),
                &[],
            )?
            .l()?;
        let jname = env.new_string(name)?;
        let is = env
            .call_method(
                &assets,
                jni_str!("open"),
                jni_sig!("(Ljava/lang/String;)Ljava/io/InputStream;"),
                &[JValue::Object(&JObject::from(jname))],
            )?
            .l()?;

        // Read all bytes: loop reading into 8 KiB chunks until read() returns -1.
        let mut out = Vec::new();
        loop {
            let buf = env.new_byte_array(8192)?;
            let n = env
                .call_method(
                    &is,
                    jni_str!("read"),
                    jni_sig!("([B)I"),
                    &[JValue::Object(&buf)],
                )?
                .i()?;
            if n <= 0 {
                break;
            }
            let mut chunk = vec![0i8; n as usize];
            buf.get_region(env, 0, &mut chunk)?;
            out.extend(chunk.iter().map(|b| *b as u8));
        }
        env.call_method(&is, jni_str!("close"), jni_sig!("()V"), &[])?;
        Ok(out)
        })();
        if run.is_err() && env.exception_check() {
            let detail = take_pending_java_exception(env);
            tracing::warn!("asset read {name} java exception: {detail}");
        }
        run
    })
}

// ---- iOS implementation ----------------------------------------------------
// Keychain-backed secret storage (B2-b step 8, contract b2b §5). Everything
// below splits in three layers:
//
//   1. `migrate_legacy_key` + `MigrationStores` — the file→Keychain migration
//      state machine, free of any objc2 dependency so the host (Linux) test
//      run exercises the decision logic directly (`src/storage.rs` tests).
//   2. `mod keychain` — the thin objc2-security binding (SecItemAdd/
//      CopyMatching/Update/Delete over kSecClassGenericPassword items).
//   3. The public functions — Keychain is authoritative; the old per-key
//      files under $HOME/Library/Application Support/omtn-storage are only
//      read once for the lazy migration and deleted per key afterwards.
//      Unrelated files in that directory are never touched, and the (possibly
//      emptied) directory itself is deliberately never removed.

/// The two stores the migration state machine needs. Host-side tests provide
/// an in-memory implementation; the iOS build wires this up to the Keychain
/// (new backend) and the legacy file layout (old backend).
#[cfg(any(target_os = "ios", test))]
pub(crate) trait MigrationStores {
    /// Read a key from the new backend (Keychain). `Ok(None)` = miss.
    fn backend_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, StorageError>;
    /// Write a key into the new backend (upsert semantics).
    fn backend_set(&mut self, key: &str, value: &[u8]) -> Result<(), StorageError>;
    /// Remove a key from the new backend (absent = Ok, idempotent).
    fn backend_remove(&mut self, key: &str) -> Result<(), StorageError>;
    /// Read the pre-migration file for a key. `Ok(None)` = no such file
    /// (including "directory does not exist").
    fn legacy_read(&mut self, key: &str) -> Result<Option<Vec<u8>>, StorageError>;
    /// Delete the pre-migration file for a key (absent = Ok, idempotent).
    fn legacy_remove(&mut self, key: &str) -> Result<(), StorageError>;
}

/// Lazy per-key migration state machine (合同 b2b §5：读旧文件 → 写 Keychain →
/// 验证可读 → 删旧文件). Returns:
///
/// * `Ok(Some(bytes))` — the value this key must resolve to: the new backend
///   already had it, or the migration just completed.
/// * `Ok(None)` — the key exists in neither store.
/// * `Err` — migration failed midway; the legacy file is kept so the next
///   call retries from the same state (idempotent).
#[cfg(any(target_os = "ios", test))]
pub(crate) fn migrate_legacy_key<S: MigrationStores>(
    stores: &mut S,
    key: &str,
) -> Result<Option<Vec<u8>>, StorageError> {
    // 1) 新后端命中优先——旧文件即使还在也不动：OTA 回滚窗口里旧壳可能刚
    //    写过它，那属于旧壳自己的视图；新后端一旦有值就是权威。
    if let Some(value) = stores.backend_get(key)? {
        return Ok(Some(value));
    }
    // 2) 新后端 miss 且旧文件不存在 → 这个 key 从未存过。
    let legacy = match stores.legacy_read(key)? {
        Some(bytes) => bytes,
        None => return Ok(None),
    };
    // 3) 写新后端。失败 → 旧文件原样保留，返回 Err 让下次调用重试。
    stores.backend_set(key, &legacy)?;
    // 4) 回读校验字节一致。不一致 → 新后端里现在是坏值，必须清掉：否则
    //    下次调用在第 1 步直接命中坏值，永远不再重试。清理失败也照常返回
    //    Err（文件还在，重试会重新写入并再次校验）。
    match stores.backend_get(key)? {
        Some(readback) if readback == legacy => {}
        bad => {
            let _ = stores.backend_remove(key);
            let len = bad.map_or(0, |v| v.len());
            return Err(StorageError::Io(format!(
                "keychain migration readback mismatch (key {key:?}: wrote {} bytes, read back {len})",
                legacy.len()
            )));
        }
    }
    // 5) 删旧文件。失败 → 新后端已有校验过的正确值，但仍返回 Err（迁移未
    //    完成）；调用方下次在第 1 步命中该值，残留文件由 set_secret /
    //    remove_secret 的清理路径收尾——可重试、幂等。
    stores.legacy_remove(key)?;
    Ok(Some(legacy))
}

/// iOS: nothing to initialize — Keychain needs no directory and there is no
/// JVM context to attach.
#[cfg(target_os = "ios")]
pub fn init() -> Result<(), StorageError> {
    Ok(())
}

/// The pre-Keychain backend's file-name sanitization, kept verbatim so old
/// files are found under exactly the name the file backend wrote them.
#[cfg(any(target_os = "ios", test))]
fn legacy_file_name(key: &str) -> String {
    // Keep keys inside the safe filename subset so no path separator or
    // traversal can smuggle through a key.
    key.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => b,
            _ => b'_',
        })
        .map(char::from)
        .collect()
}

/// Path of a legacy (pre-Keychain) per-key file. Never creates anything —
/// after the migration the directory may legitimately not exist at all.
#[cfg(target_os = "ios")]
fn legacy_file_path(key: &str) -> Result<std::path::PathBuf, StorageError> {
    use std::path::PathBuf;
    // iOS processes get HOME= pointing at the app-sandbox container.
    let home = std::env::var_os("HOME").ok_or(StorageError::NotInitialized)?;
    Ok(PathBuf::from(home)
        .join("Library/Application Support/omtn-storage")
        .join(legacy_file_name(key)))
}

/// Thin objc2-security binding: one kSecClassGenericPassword item per key.
/// Values are raw bytes straight into kSecValueData (no NSString detour);
/// OSStatus failures map into `StorageError::Io` with the status as context
/// — no new error family.
#[cfg(target_os = "ios")]
mod keychain {
    use core::ptr;

    use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
    use objc2_security::{
        errSecDuplicateItem, errSecItemNotFound, errSecSuccess, kSecAttrAccessible,
        kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly, kSecAttrAccount, kSecAttrService,
        kSecClass, kSecClassGenericPassword, kSecReturnData, kSecValueData, SecItemAdd,
        SecItemCopyMatching, SecItemDelete, SecItemUpdate,
    };

    use super::StorageError;

    /// Keychain service (bundle-id style). Every omtn secret shares it; the
    /// account is the storage key. Changing the service = switching to a
    /// fresh, empty store (same rule the file backend had with its directory).
    const SERVICE: &str = "cn.ohmyterm.omtn.storage";

    /// objc2-security declares the kSec* constants as extern statics, so even
    /// reading the reference requires unsafe. SAFETY: they are Security
    /// framework constants — initialized by dyld before main and immutable
    /// for the process lifetime; reading them cannot race or alias.
    macro_rules! ksec {
        ($name:ident) => {{
            // SAFETY: see the macro doc above.
            unsafe { $name }
        }};
    }

    fn oserr(op: &str, key: &str, status: i32) -> StorageError {
        StorageError::Io(format!("{op}({key:?}): OSStatus {status}"))
    }

    fn base_query(
        service: &CFString,
        account: &CFString,
    ) -> CFRetained<CFDictionary<CFString, CFType>> {
        let values: [&CFType; 3] = [ksec!(kSecClassGenericPassword), service, account];
        CFDictionary::from_slices(
            &[
                ksec!(kSecClass),
                ksec!(kSecAttrService),
                ksec!(kSecAttrAccount),
            ],
            &values,
        )
    }

    pub(super) fn get(key: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let service = CFString::from_str(SERVICE);
        let account = CFString::from_str(key);
        let values: [&CFType; 4] = [
            ksec!(kSecClassGenericPassword),
            &*service,
            &*account,
            CFBoolean::new(true),
        ];
        let query = CFDictionary::from_slices(
            &[
                ksec!(kSecClass),
                ksec!(kSecAttrService),
                ksec!(kSecAttrAccount),
                ksec!(kSecReturnData),
            ],
            &values,
        );
        let mut result: *const CFType = ptr::null();
        // SAFETY: plain SecItemCopyMatching; `result` points at our stack
        // slot and is only dereferenced on errSecSuccess below.
        let status = unsafe { SecItemCopyMatching(query.as_opaque(), &mut result) };
        if status == errSecItemNotFound {
            return Ok(None);
        }
        if status != errSecSuccess {
            return Err(oserr("SecItemCopyMatching", key, status));
        }
        // kSecReturnData + kSecClassGenericPassword: the hit is a CFData the
        // caller owns ("Copy" semantics) — wrap the +1 reference in CFRetained
        // so it is released on drop.
        let retained = match ptr::NonNull::new(result.cast_mut()) {
            Some(p) => unsafe { CFRetained::from_raw(p) },
            None => {
                return Err(StorageError::Io(format!(
                    "SecItemCopyMatching({key:?}): success with null result"
                )))
            }
        };
        let data = retained.downcast::<CFData>().map_err(|_| {
            StorageError::Io(format!(
                "SecItemCopyMatching({key:?}): result is not CFData"
            ))
        })?;
        Ok(Some(data.to_vec()))
    }

    pub(super) fn set(key: &str, value: &[u8]) -> Result<(), StorageError> {
        let service = CFString::from_str(SERVICE);
        let account = CFString::from_str(key);
        let data = CFData::from_bytes(value);
        let values: [&CFType; 5] = [
            ksec!(kSecClassGenericPassword),
            &*service,
            &*account,
            ksec!(kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly),
            &*data,
        ];
        let attributes = CFDictionary::from_slices(
            &[
                ksec!(kSecClass),
                ksec!(kSecAttrService),
                ksec!(kSecAttrAccount),
                ksec!(kSecAttrAccessible),
                ksec!(kSecValueData),
            ],
            &values,
        );
        // SAFETY: plain SecItemAdd; we do not need the new item back.
        let status = unsafe { SecItemAdd(attributes.as_opaque(), ptr::null_mut()) };
        if status == errSecDuplicateItem {
            // Item exists (same service+account) → SecItemUpdate swaps the
            // value: upsert, same overwrite semantics the file backend's
            // create+truncate had. Accessibility keeps the value from the
            // first write (changing it would need delete+add, no benefit).
            let query = base_query(&service, &account);
            let update_values: [&CFType; 1] = [&*data];
            let update = CFDictionary::from_slices(&[ksec!(kSecValueData)], &update_values);
            // SAFETY: plain SecItemUpdate with the same-shape query.
            let status = unsafe { SecItemUpdate(query.as_opaque(), update.as_opaque()) };
            if status != errSecSuccess {
                return Err(oserr("SecItemUpdate", key, status));
            }
            return Ok(());
        }
        if status != errSecSuccess {
            return Err(oserr("SecItemAdd", key, status));
        }
        Ok(())
    }

    pub(super) fn remove(key: &str) -> Result<(), StorageError> {
        let service = CFString::from_str(SERVICE);
        let account = CFString::from_str(key);
        let query = base_query(&service, &account);
        // SAFETY: plain SecItemDelete.
        let status = unsafe { SecItemDelete(query.as_opaque()) };
        // absent = removed, idempotent — same as the file backend
        //（比较而非 match 模式：errSec* 是 C 风格小写常量，进模式位会触发
        // non_upper_case_globals 警告）
        if status == errSecSuccess || status == errSecItemNotFound {
            Ok(())
        } else {
            Err(oserr("SecItemDelete", key, status))
        }
    }
}

/// The production wiring of `MigrationStores`: new backend = Keychain,
/// legacy = the pre-Keychain file layout.
#[cfg(target_os = "ios")]
struct KeychainWithLegacyFiles;

#[cfg(target_os = "ios")]
impl MigrationStores for KeychainWithLegacyFiles {
    fn backend_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, StorageError> {
        keychain::get(key)
    }
    fn backend_set(&mut self, key: &str, value: &[u8]) -> Result<(), StorageError> {
        keychain::set(key, value)
    }
    fn backend_remove(&mut self, key: &str) -> Result<(), StorageError> {
        keychain::remove(key)
    }
    fn legacy_read(&mut self, key: &str) -> Result<Option<Vec<u8>>, StorageError> {
        match std::fs::read(legacy_file_path(key)?) {
            Ok(bytes) => Ok(Some(bytes)),
            // NotFound covers "file gone" and "directory gone" alike
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(e.to_string())),
        }
    }
    fn legacy_remove(&mut self, key: &str) -> Result<(), StorageError> {
        match std::fs::remove_file(legacy_file_path(key)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::Io(e.to_string())),
        }
    }
}

#[cfg(target_os = "ios")]
pub fn set_secret(key: &str, value: &[u8]) -> Result<(), StorageError> {
    keychain::set(key, value)?;
    // 写 Keychain 成功后顺带删同 key 旧文件——不留陈旧回退源。删除失败返回
    // Err（值已写成功，但清理未完成，重试是幂等的 upsert + 幂等的删除）。
    match std::fs::remove_file(legacy_file_path(key)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StorageError::Io(format!("legacy cleanup after set: {e}"))),
    }
}

#[cfg(target_os = "ios")]
pub fn get_secret(key: &str) -> Result<Option<Vec<u8>>, StorageError> {
    migrate_legacy_key(&mut KeychainWithLegacyFiles, key)
}

#[cfg(target_os = "ios")]
pub fn remove_secret(key: &str) -> Result<(), StorageError> {
    // 两边都删（Keychain 是权威，旧文件是迁移残留/回滚窗口产物）。
    keychain::remove(key)?;
    match std::fs::remove_file(legacy_file_path(key)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StorageError::Io(format!(
            "legacy cleanup after remove: {e}"
        ))),
    }
}

#[cfg(target_os = "ios")]
pub fn has_key(key: &str) -> Result<bool, StorageError> {
    // 与 get_secret 同一条迁移路径（合同要求 has_key 也推进迁移）；空值
    // key 的语义与文件后端一致：条目存在 = true。
    Ok(get_secret(key)?.is_some())
}

#[cfg(target_os = "ios")]
pub fn consume_notice() -> Result<Option<String>, StorageError> {
    // Same read-then-clear semantics as the Kotlin `consumeNotice`.
    const NOTICE_KEY: &str = "storage_notice";
    match get_secret(NOTICE_KEY)? {
        Some(bytes) => {
            let _ = remove_secret(NOTICE_KEY);
            Ok(String::from_utf8(bytes).ok())
        }
        None => Ok(None),
    }
}

/// Read a file from the app bundle's `assets/` folder-reference tree. The
/// executable lives directly inside `Foo.app/`, and folder-type resources keep
/// their directory structure, so `assets/web-bundle/bundle.bin` from the
/// project lands at `Foo.app/assets/web-bundle/bundle.bin` — resolvable with
/// plain std::fs, no NSBundle round-trip needed.
#[cfg(target_os = "ios")]
pub fn read_asset(name: &str) -> Result<Vec<u8>, StorageError> {
    let exe = std::env::current_exe().map_err(|e| StorageError::Io(e.to_string()))?;
    let app_root = exe.parent().ok_or(StorageError::NotInitialized)?;
    let path = app_root.join("assets").join(name);
    std::fs::read(&path).map_err(|e| StorageError::Io(format!("{}: {e}", path.display())))
}

// ---- 迁移状态机测试（host 侧，无 objc2 依赖）-------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 内存版双后端测试数据：`backend` 扮演 Keychain，`legacy` 扮演旧文件。
    /// 各失败开关用来在状态机的具体步骤上注入故障，验证「失败保留文件、
    /// 下次重试」的清理顺序；`sets_done` 用来把回读故障限定在「写入之后
    /// 的那次读」——第 1 步的 miss 探测不受影响。
    #[derive(Default)]
    struct MemoryStores {
        backend: std::collections::BTreeMap<String, Vec<u8>>,
        legacy: std::collections::BTreeMap<String, Vec<u8>>,
        sets_done: usize,
        fail_backend_set: bool,
        /// 写入后的回读返回坏值（模拟 Keychain 字节损坏）。
        corrupt_backend_readback: bool,
        /// 写入后的回读返回 None（模拟写入凭空丢失）。
        drop_backend_after_set: bool,
        fail_backend_remove: bool,
        fail_legacy_remove: bool,
    }

    impl MemoryStores {
        /// 第 1 步的探测读：不受「写入后故障」开关影响。
        fn probe_get(&self, key: &str) -> Option<Vec<u8>> {
            self.backend.get(key).cloned()
        }
    }

    impl MigrationStores for MemoryStores {
        fn backend_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, StorageError> {
            if self.sets_done > 0 {
                if self.corrupt_backend_readback {
                    self.corrupt_backend_readback = false;
                    return Ok(Some(vec![0xff; 7]));
                }
                if self.drop_backend_after_set {
                    self.drop_backend_after_set = false;
                    return Ok(None);
                }
            }
            Ok(self.probe_get(key))
        }
        fn backend_set(&mut self, key: &str, value: &[u8]) -> Result<(), StorageError> {
            if self.fail_backend_set {
                return Err(StorageError::Io("backend_set 注入失败".into()));
            }
            self.sets_done += 1;
            self.backend.insert(key.to_string(), value.to_vec());
            Ok(())
        }
        fn backend_remove(&mut self, key: &str) -> Result<(), StorageError> {
            if self.fail_backend_remove {
                return Err(StorageError::Io("backend_remove 注入失败".into()));
            }
            self.backend.remove(key);
            Ok(())
        }
        fn legacy_read(&mut self, key: &str) -> Result<Option<Vec<u8>>, StorageError> {
            Ok(self.legacy.get(key).cloned())
        }
        fn legacy_remove(&mut self, key: &str) -> Result<(), StorageError> {
            if self.fail_legacy_remove {
                return Err(StorageError::Io("legacy_remove 注入失败".into()));
            }
            self.legacy.remove(key);
            Ok(())
        }
    }

    #[test]
    fn miss_and_no_legacy_file_returns_none() {
        let mut stores = MemoryStores::default();
        assert_eq!(
            migrate_legacy_key(&mut stores, "web_base_url").unwrap(),
            None
        );
        assert!(stores.backend.is_empty());
    }

    #[test]
    fn keychain_hit_wins_and_leaves_legacy_file_alone() {
        // 回滚窗口场景：旧壳刚写过文件（值更新），新后端还有旧值——新后端
        // 命中即返回，绝不碰旧文件（那是旧壳的视图）。
        let mut stores = MemoryStores::default();
        stores
            .backend
            .insert("web_base_url".into(), b"keychain".to_vec());
        stores
            .legacy
            .insert("web_base_url".into(), b"newer-file-value".to_vec());

        let got = migrate_legacy_key(&mut stores, "web_base_url").unwrap();
        assert_eq!(got.as_deref(), Some(&b"keychain"[..]));
        // 旧文件原样保留，新后端值未被覆盖
        assert_eq!(stores.legacy["web_base_url"], b"newer-file-value".to_vec());
        assert_eq!(stores.backend["web_base_url"], b"keychain".to_vec());
    }

    #[test]
    fn legacy_file_migrates_to_backend_byte_exact() {
        // 二进制值（含非法 UTF-8 与 NUL）必须逐字节一致地迁移——Keychain
        // 走 kSecValueData，全程不经过字符串编码。
        let mut stores = MemoryStores::default();
        let payload = vec![0xde, 0xad, 0x00, 0xbe, 0xef, 0xff];
        stores
            .legacy
            .insert("identity_fingerprint".into(), payload.clone());

        let got = migrate_legacy_key(&mut stores, "identity_fingerprint").unwrap();
        assert_eq!(got, Some(payload.clone()));
        assert_eq!(stores.backend["identity_fingerprint"], payload);
        assert!(!stores.legacy.contains_key("identity_fingerprint"));
    }

    #[test]
    fn failed_backend_write_keeps_file_for_retry() {
        let mut stores = MemoryStores::default();
        stores
            .legacy
            .insert("web_base_url".into(), b"https://omts.example.com".to_vec());
        stores.fail_backend_set = true;

        assert!(migrate_legacy_key(&mut stores, "web_base_url").is_err());
        // 失败保留文件、新后端为空 → 下次调用从同一起点重试（幂等）
        assert!(stores.backend.is_empty());
        assert!(stores.legacy.contains_key("web_base_url"));

        stores.fail_backend_set = false;
        let got = migrate_legacy_key(&mut stores, "web_base_url").unwrap();
        assert_eq!(got.as_deref(), Some(&b"https://omts.example.com"[..]));
        assert!(stores.legacy.is_empty());
    }

    #[test]
    fn readback_mismatch_cleans_backend_and_errs() {
        // 回读字节不一致 → 清掉新后端里的坏值再报错：否则下次调用会在
        // 第 1 步命中坏值，永远不再重试。
        let mut stores = MemoryStores::default();
        stores
            .legacy
            .insert("proxy_url".into(), b"socks5://h:1080".to_vec());
        stores.corrupt_backend_readback = true;

        assert!(migrate_legacy_key(&mut stores, "proxy_url").is_err());
        assert!(stores.backend.is_empty(), "坏值必须被清掉");
        assert!(stores.legacy.contains_key("proxy_url"), "旧文件保留待重试");

        // 重试（无故障）收敛
        let got = migrate_legacy_key(&mut stores, "proxy_url").unwrap();
        assert_eq!(got.as_deref(), Some(&b"socks5://h:1080"[..]));
        assert!(stores.legacy.is_empty());
    }

    #[test]
    fn readback_none_keeps_file_and_errs() {
        let mut stores = MemoryStores::default();
        stores
            .legacy
            .insert("omta_update_config".into(), b"cfg".to_vec());
        stores.drop_backend_after_set = true;

        assert!(migrate_legacy_key(&mut stores, "omta_update_config").is_err());
        assert!(stores.legacy.contains_key("omta_update_config"));
    }

    #[test]
    fn failed_legacy_delete_errs_but_backend_has_verified_value() {
        // 删旧文件失败：新后端已持有校验过的值，但状态机如实报 Err——
        // 调用方下次在第 1 步命中该值；残留文件由 set/remove 的清理路径收尾。
        let mut stores = MemoryStores::default();
        stores
            .legacy
            .insert("storage_notice".into(), b"hello".to_vec());
        stores.fail_legacy_remove = true;

        assert!(migrate_legacy_key(&mut stores, "storage_notice").is_err());
        assert_eq!(stores.backend["storage_notice"], b"hello".to_vec());
        assert!(stores.legacy.contains_key("storage_notice"));

        // 下次调用直接命中新后端（不再走迁移步骤），旧文件留给清理路径
        let got = migrate_legacy_key(&mut stores, "storage_notice").unwrap();
        assert_eq!(got.as_deref(), Some(&b"hello"[..]));
        assert!(stores.legacy.contains_key("storage_notice"));
    }

    #[test]
    fn legacy_file_name_keeps_keys_inside_the_directory() {
        // 与文件后端同一张 sanitize 表：路径分隔符/穿越片段全部折叠成 _，
        // 正常的存储 key（含 identity_comment:<keyId> 的冒号形态）不逃逸目录。
        assert_eq!(legacy_file_name("web_base_url"), "web_base_url");
        assert_eq!(legacy_file_name("a/b\\c:d"), "a_b_c_d");
        assert_eq!(legacy_file_name(".."), ".."); // 单文件名内的 ..，无分隔符不构成穿越
        assert_eq!(
            legacy_file_name("identity_comment:abc123"),
            "identity_comment_abc123"
        );
        // 非法字节逐个折叠（多字节 UTF-8 每字节一个 _）：「空格 key」7 个
        // 非法字节 + key
        assert_eq!(legacy_file_name("空格 key"), "_______key");
    }
}
