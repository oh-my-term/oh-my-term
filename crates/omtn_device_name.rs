//! 连接密钥的默认设备名（identity comment 兜底）。
//!
//! 全新安装的连接密钥没有 comment（legacy pem 路径静默生成，注册表路径
//! 的 comment 也只在用户显式起名时写入），授权弹窗、setup 向导和
//! authorized_keys 里因此出现无名密钥。本模块提供各平台的设备展示名
//! 作为读侧兜底：iOS = UIDevice.name（用户给设备起的名字，如
//! "xxx 的 iPad"）、Android = Build.MODEL、桌面 = hostname。用户显式
//! 设置的 comment（per-key 或 legacy）永远优先；这里只补空。
//!
//! 挂载：omtn-android 与 omtn-desktop 各自 `#[path]` 引入（见两壳入口）。
//! 名字经 comment 同款约束清洗（无换行、≤128 chars）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

// 两段式缓存（不是 OnceLock::get_or_init）：iOS 的 UIDevice 只能主线程
// 访问，而 comment 兜底的调用点都在工作线程——OnceLock 在非主线程首调
// 会把 None 永久初始化。RESOLVED 只在真正取到过平台值（或非 iOS 平台
// 惰性求值完成）后置位；iOS 的首次解析由 setup 的 prime 完成（早于一切
// identity 读）。
static NAME: Mutex<Option<String>> = Mutex::new(None);
static RESOLVED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
static TEST_NAME: Mutex<Option<String>> = Mutex::new(None);

#[cfg(test)]
pub fn set_for_test(name: Option<&str>) {
    *TEST_NAME.lock().unwrap() = name.map(|s| s.to_string());
}

/// 启动期（主线程）预热。iOS 上 UIDevice 是 MainThreadOnly，setup 回调
/// 先于任何 identity 读，在这里完成首次解析；其余平台是普通惰性求值
/// （omtn-desktop 挂载同一模块但从不调它——hostname 任意线程可取）。
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub fn prime_from_main_thread() {
    let _ = device_display_name();
}

/// 当前平台的设备展示名（已按 comment 约束清洗），不可得时 None。
pub fn device_display_name() -> Option<String> {
    #[cfg(test)]
    if let Some(injected) = TEST_NAME.lock().unwrap().clone() {
        return sanitize_device_name(&injected);
    }
    if !RESOLVED.load(Ordering::Relaxed) {
        #[cfg(target_os = "ios")]
        {
            // 主线程标记拿不到 = prime 还没跑：保持未解析状态等 setup，
            // 绝不在工作线程上把 None 缓存死。
            if objc2::MainThreadMarker::new().is_none() {
                return None;
            }
        }
        let value = compute();
        *NAME.lock().unwrap() = value.clone();
        RESOLVED.store(true, Ordering::Relaxed);
        return value;
    }
    NAME.lock().unwrap().clone()
}

fn compute() -> Option<String> {
    #[cfg(target_os = "ios")]
    {
        ios_device_name()
    }
    #[cfg(target_os = "android")]
    {
        android_model_name()
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        host_hostname()
    }
}

// 与 identity.rs sanitize_comment 同一约束（换行拒绝、128 chars 上限），
// 设备名来源不会主动包含换行，这里防御性清洗而不是报错。
fn sanitize_device_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .take(128)
        .filter(|c| *c != '\n' && *c != '\r')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(target_os = "ios")]
fn ios_device_name() -> Option<String> {
    use objc2::MainThreadMarker;
    use objc2_ui_kit::UIDevice;

    let mtm = MainThreadMarker::new()?;
    let name = UIDevice::currentDevice(mtm).name().to_string();
    sanitize_device_name(&name)
}

#[cfg(target_os = "android")]
fn android_model_name() -> Option<String> {
    use jni::objects::JString;
    use jni::vm::JavaVM;
    use jni::{jni_str, jni_sig};

    let ctx = tauri::tao::platform::android::prelude::main_android_context()?;
    let vm_ptr = ctx.java_vm as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() {
        return None;
    }
    // Build 在 boot classpath 上，attached 线程直接读静态字段即可
    //（同 external_url.rs 的 Uri/Intent 模式）。
    let vm = unsafe { JavaVM::from_raw(vm_ptr) };
    let result = vm.attach_current_thread(|env| -> jni::errors::Result<String> {
        let model = env
            .get_static_field(
                jni_str!("android/os/Build"),
                jni_str!("MODEL"),
                jni_sig!(java.lang.String),
            )?
            .l()?;
        let java_string = unsafe { JString::from_raw(env, model.as_raw()) };
        java_string.try_to_string(env)
    });
    match result {
        Ok(name) => sanitize_device_name(&name),
        Err(_) => None,
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn host_hostname() -> Option<String> {
    let hostname = gethostname::gethostname();
    sanitize_device_name(hostname.to_str()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 单函数串行断言：注入走全局 TEST_NAME，并行测试下拆开互扰。
    #[test]
    fn injected_names_are_sanitized_and_bounded() {
        set_for_test(Some("  Test iPad \n"));
        assert_eq!(device_display_name().as_deref(), Some("Test iPad"));
        let long = "x".repeat(300);
        set_for_test(Some(&long));
        assert_eq!(
            device_display_name().map(|n| n.chars().count()),
            Some(128)
        );
        set_for_test(None);
    }
}
