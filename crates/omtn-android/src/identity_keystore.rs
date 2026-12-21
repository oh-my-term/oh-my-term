//! Mobile identity keystore (gitea#5 B2-b step 2): the `identity_keys/`
//! directory, the `identity_registry.json` store file, and the legacy
//! `identity.pem` migration. Contract: `release/docs/contracts/
//! connection-keys-b2b.md` §2 (registry shape + write lock) and §4
//! (migration order).
//!
//! Everything takes the data-dir ROOT as a parameter — the mobile callers
//! pass `app_data_dir()`, the tests pass a temp dir (the host has no app
//! data dir; same host-testable pattern as `proxy_config.rs`). The registry
//! semantics themselves live in the shared `crate::identity_registry`
//! (hoisted B2-b step 1); this module owns WHERE mobile stores it and the
//! transaction discipline around writes.

use std::path::{Path, PathBuf};

use rand_core::RngCore as _;

use crate::identity_key::Identity;
use crate::identity_registry::{self as registry, IdentityKeyEntry, RegistryStore};

/// Process-wide identity-store write lock (contract §2: one registry/
/// keystore mutation transaction in flight — same semantics as the desktop
/// `omta_config_write_lock`, poison-recovering because a panicked writer
/// leaves the FILES consistent: every mutation is tmp+rename atomic and
/// re-validates the old state under the lock before applying).
pub(crate) fn identity_store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ─── layout ───────────────────────────────────────────────────────────────────

pub fn keys_dir(root: &Path) -> PathBuf {
    root.join("identity_keys")
}

pub fn registry_path(root: &Path) -> PathBuf {
    root.join("identity_registry.json")
}

/// Per-key file, deliberately NOT named `.pem` (issue #5 定稿裁决: the
/// extension would mislead — the protected form is a binary container, the
/// plaintext form is PEM-by-content but keyed by keyId, not by extension).
pub fn key_file_path(root: &Path, key_id: &str) -> PathBuf {
    keys_dir(root).join(format!("{key_id}.key"))
}

// ─── store read/write ────────────────────────────────────────────────────────

/// The persisted store, or an EMPTY store when no registry file exists yet
/// (fresh install / pre-B2-b upgrade: single-key compatibility state). A
/// present-but-corrupt file is corruption: Err, never rebuild (contract §3
/// discipline carried over from B2-a).
pub fn read_store(root: &Path) -> Result<RegistryStore, String> {
    let path = registry_path(root);
    if !path.exists() {
        return Ok(RegistryStore {
            keys: Vec::new(),
            default_key_id: None,
            bindings: serde_json::Map::new(),
            default_version: 0,
            binding_versions: serde_json::Map::new(),
        });
    }
    let cfg = registry::read_config_strict_at(Some(&path))?
        .ok_or_else(|| "identity registry vanished mid-read".to_string())?;
    registry::read_store(&cfg)
}

/// Atomically persist `store` (per-key tmp + rename, 0600). The CALLER must
/// hold [`identity_store_write_lock`] and has re-validated the old state —
/// this fn is the mechanical write half of the transaction, kept separate so
/// mutation flows read→validate→mutate→write under one guard. The mobile
/// protected markers (contract b2b §1.1) are preserved verbatim: the shared
/// writer rebuilds the JSON from the frozen shape and would drop them, so
/// they are re-read from the live file and re-injected here. Mutations that
/// CHANGE a key's protection pass the markers explicitly via
/// [`write_store_with_markers`].
pub fn write_store(root: &Path, store: &RegistryStore) -> Result<(), String> {
    let markers = read_protected_markers(root)?;
    match write_store_with_markers(root, store, &markers)? {
        AtomicWriteOutcome::Durable => {}
        AtomicWriteOutcome::RenamedDurabilityUnconfirmed(reason) => {
            tracing::warn!("identity registry: in place but directory sync unconfirmed ({reason})");
        }
    }
    Ok(())
}

// ─── protected markers (contract b2b §1.1) ─────────────────────────────────────
//
// The registry's per-key `protected` marker must agree with the key file's
// actual form (`OMTK` container vs plaintext PEM); a mismatch is
// `key_file_invalid` at load/unlock time. Storage shape: an additive
// top-level `identity_key_protected` map in the same registry JSON — the
// same additive-bookkeeping precedent as `identity_default_version` /
// `identity_binding_versions` (the frozen snake_case entry shape stays
// untouched, so the shared parser/writer never sees the field). Absent =
// plaintext (every migrated legacy key); only `true` is ever written.

/// Per-key protected markers, keyed by keyId (`true` = the key file is a
/// passphrase container).
pub type ProtectedMarkers = std::collections::BTreeMap<String, bool>;

const MARKERS_KEY: &str = "identity_key_protected";

/// Write `store` plus explicit protected markers (the registration and
/// set-protection flows, which change a key's form; everything else uses the
/// marker-preserving [`write_store`]). Same lock discipline as `write_store`.
/// The PEM-retirement evidence and the deferred old-key todo are re-read from
/// the live file and re-injected (the shared writer would drop them), with
/// the re-register-revokes rule of [`write_store_with_markers_and_retired_ops`]
/// applied; a successful write then runs the deferred-cleanup pass in the
/// same critical section ([`commit_registry_locked`] — codex r5 P2：每笔
/// 注册表事务的公共收口).
pub(crate) fn write_store_with_markers(
    root: &Path,
    store: &RegistryStore,
    markers: &ProtectedMarkers,
) -> Result<AtomicWriteOutcome, String> {
    let ops = read_pem_retired_ops(root)?;
    let todo = read_key_retire_todo(root)?;
    commit_registry_locked(root, store, markers, &ops, &todo)
}

/// The per-key protected markers from the registry JSON (empty when no
/// registry exists yet). Strict: a present-but-malformed map is corruption,
/// never silently "no markers" — a wrong marker would misroute load errors.
pub fn read_protected_markers(root: &Path) -> Result<ProtectedMarkers, String> {
    let path = registry_path(root);
    if !path.exists() {
        return Ok(ProtectedMarkers::new());
    }
    let cfg = registry::read_config_strict_at(Some(&path))?
        .ok_or_else(|| "identity registry vanished mid-read".to_string())?;
    read_protected_markers_from_cfg(&cfg)
}

fn read_protected_markers_from_cfg(cfg: &serde_json::Value) -> Result<ProtectedMarkers, String> {
    let Some(raw) = cfg.get(MARKERS_KEY) else {
        return Ok(ProtectedMarkers::new());
    };
    match raw {
        serde_json::Value::Null => Ok(ProtectedMarkers::new()),
        serde_json::Value::Object(map) => {
            let mut markers = ProtectedMarkers::new();
            for (key_id, value) in map {
                let protected = value.as_bool().ok_or_else(|| {
                    format!("identity config corrupt: {MARKERS_KEY}[{key_id}] is not a boolean")
                })?;
                // codex r7 P2：成员名必须是产品 keyId（这把钥的 16 字节摘要
                // 截短的 22 字符 base64url）——与另两个加性字段同一校验。
                // 名字无法解码成 keyId 的表无法被完整理解，不能授权任何
                // 清理；只认值类型不够（名字坏、布尔值合法也必须 corrupt）。
                if !is_canonical_key_id(key_id) {
                    return Err(format!(
                        "identity config corrupt: {MARKERS_KEY} key {key_id} is not a canonical keyId"
                    ));
                }
                markers.insert(key_id.clone(), protected);
            }
            Ok(markers)
        }
        other => Err(format!("identity config corrupt: {MARKERS_KEY} is {other}")),
    }
}

// ─── key file material ───────────────────────────────────────────────────────

/// The OpenSSH public-key line for `identity`, parsed by the shared registry
/// with `ssh_key::PublicKey::from_openssh`.
pub fn pubkey_ssh_line(identity: &Identity) -> String {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    let key = identity.public_key();
    let label = match key.algorithm() {
        omt_common::identity_signature::IdentitySignatureAlgorithm::Ed25519 => "ssh-ed25519",
        omt_common::identity_signature::IdentitySignatureAlgorithm::EcdsaP384Sha384 => {
            "ecdsa-sha2-nistp384"
        }
    };
    format!("{label} {}", STANDARD.encode(key.openssh_blob()))
}

/// The raw `string alg + string key` SSH public-key blob — the keyId preimage
/// (contract b2a §1.1, same construction as `Identity::ssh_fingerprint`).
fn ssh_wire_blob(identity: &Identity) -> Vec<u8> {
    identity.public_key().openssh_blob()
}

pub fn key_id_of(identity: &Identity) -> String {
    registry::key_id_from_wire_blob(&ssh_wire_blob(identity))
}

/// codex r4 P2：keyId 的唯一合法形态——16 字节 SHA-256 摘要截短的无填充
/// base64url（`identity_registry.rs::key_id_from_wire_blob` 的唯一产出，
/// 22 个字符、字母表 `A-Za-z0-9-_`）。严格解码 + 重编码比对：路径成分、
/// 填充、标准 base64 异形（`+/`）和任意垃圾都过不去。用于把不可信的
/// keyId 文本（待办文件、注册表记账字段）变成拼路径/比对前的硬前提。
fn is_canonical_key_id(id: &str) -> bool {
    use base64::Engine as _;
    /// SHA-256 摘要参与 keyId 的截短长度（identity_registry.rs [..16]）。
    const KEY_ID_BYTES: usize = 16;
    match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(id) {
        Ok(raw) if raw.len() == KEY_ID_BYTES => {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw) == id
        }
        _ => false,
    }
}

mod legacy;
pub use legacy::*;

/// The additive registry field holding the explicit PEM-retirement
/// evidence: `{ "<keyId>": "<op>" }`. Mobile-only bookkeeping on the SAME
/// JSON as the registry (the `identity_key_protected` precedent): the
/// shared writer would drop it, so every mobile write re-injects it, and
/// the shared readers ignore it.
const PEM_RETIRED_KEY: &str = "identity_pem_retired";

/// keyId → which explicit operation destroyed it (`"remove"`, `"replace"`).
pub type PemRetiredOps = std::collections::BTreeMap<String, String>;

/// The explicit PEM-retirement evidence from the registry JSON. Strict:
/// a present-but-malformed map or a non-canonical keyId is corruption
/// (`Err`, same discipline as [`read_protected_markers`]) — an unparseable
/// evidence must never silently read as "no evidence", because the scan
/// would then act on a registry whose own bookkeeping it could not check
/// (codex r4 P2：r3-n 的 `v4:?` 漏洞——非规范 ID 被当成「另一把钥」放行
/// ——在这里从机制上不可能：非规范值直接 corrupt，永不参与授权).
pub(crate) fn read_pem_retired_ops(root: &Path) -> Result<PemRetiredOps, String> {
    let path = registry_path(root);
    if !path.exists() {
        return Ok(PemRetiredOps::new());
    }
    let cfg = registry::read_config_strict_at(Some(&path))?
        .ok_or_else(|| "identity registry vanished mid-read".to_string())?;
    read_pem_retired_ops_from_cfg(&cfg)
}

fn read_pem_retired_ops_from_cfg(cfg: &serde_json::Value) -> Result<PemRetiredOps, String> {
    let Some(raw) = cfg.get(PEM_RETIRED_KEY) else {
        return Ok(PemRetiredOps::new());
    };
    match raw {
        serde_json::Value::Null => Ok(PemRetiredOps::new()),
        serde_json::Value::Object(map) => {
            let mut ops = PemRetiredOps::new();
            for (key_id, value) in map {
                let op = value.as_str().ok_or_else(|| {
                    format!("identity config corrupt: {PEM_RETIRED_KEY}[{key_id}] is not an operation name")
                })?;
                check_operation_name(op, PEM_RETIRED_KEY, key_id)?;
                if !is_canonical_key_id(key_id) {
                    return Err(format!(
                        "identity config corrupt: {PEM_RETIRED_KEY} key {key_id} is not a canonical keyId"
                    ));
                }
                ops.insert(key_id.clone(), op.to_string());
            }
            Ok(ops)
        }
        other => Err(format!("identity config corrupt: {PEM_RETIRED_KEY} is {other}")),
    }
}

/// codex r5 P2（发现 3）：操作名只认产品实际写出的两种。其他任何值——
/// `unknown`、空串、大小写变体、将来的新名——都是损坏或来源不明，阻止
/// 清理并给诊断（corrupt），绝不当成显式删除授权。
fn check_operation_name(op: &str, field: &str, key_id: &str) -> Result<(), String> {
    if op != "remove" && op != "replace" {
        return Err(format!(
            "identity config corrupt: {field}[{key_id}] has an unrecognized operation name {op:?} — only \"remove\" and \"replace\" authorize a deletion"
        ));
    }
    Ok(())
}

/// The one registry write that carries EXPLICIT retirement evidence AND the
/// deferred old-key retire todo (the explicit removal/replacement flows arm
/// both). Everything else goes through [`write_store_with_markers`], which
/// re-reads both fields from the live file and re-injects them. The caller
/// holds the write lock. This is the PLAIN write half — it never runs the
/// deferred-cleanup pass; use [`commit_registry_locked`] at a transaction
/// boundary for that (codex r5 P2：副作用不得提前进入尚有后续步骤的事务，
/// 且消费本身要写表，不能递归触发).
///
/// The injection applies the revocation rule: an entry naming a keyId that
/// is registered in `store` is dropped from BOTH fields — re-registering a
/// key revokes the evidence and its retire todo IN THE SAME COMMIT. There is
/// deliberately no separate revoke step: here evidence, todo and registry
/// membership can never disagree.
pub(crate) fn write_store_with_markers_and_retired_ops(
    root: &Path,
    store: &RegistryStore,
    markers: &ProtectedMarkers,
    retired_ops: &PemRetiredOps,
    retire_todo: &KeyRetireTodo,
) -> Result<AtomicWriteOutcome, String> {
    // 「登记即撤销」：重新登记的 keyId 的记账与待办随本提交消失。
    let mut ops: PemRetiredOps = retired_ops
        .iter()
        .filter(|(key_id, _)| !store.keys.iter().any(|entry| entry.key_id == **key_id))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    ops.retain(|key_id, _| is_canonical_key_id(key_id));
    let mut todo: KeyRetireTodo = retire_todo
        .iter()
        .filter(|(key_id, _)| !store.keys.iter().any(|entry| entry.key_id == **key_id))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    todo.retain(|key_id, _| is_canonical_key_id(key_id));
    let mut cfg = serde_json::Map::<String, serde_json::Value>::new().into();
    registry::write_store_to_config(&mut cfg, store);
    if let Some(value) = cfg.as_object_mut() {
        let map: serde_json::Map<String, serde_json::Value> = markers
            .iter()
            .filter(|(_, &protected)| protected)
            .map(|(key_id, protected)| (key_id.clone(), serde_json::Value::Bool(*protected)))
            .collect();
        if !map.is_empty() {
            value.insert(MARKERS_KEY.to_string(), serde_json::Value::Object(map));
        }
        let op_map: serde_json::Map<String, serde_json::Value> = ops
            .iter()
            .map(|(key_id, op)| (key_id.clone(), serde_json::Value::String(op.clone())))
            .collect();
        if !op_map.is_empty() {
            value.insert(PEM_RETIRED_KEY.to_string(), serde_json::Value::Object(op_map));
        }
        let todo_map: serde_json::Map<String, serde_json::Value> = todo
            .iter()
            .map(|(key_id, entry)| (key_id.clone(), serde_json::to_value(entry).expect("serializable todo entry")))
            .collect();
        if !todo_map.is_empty() {
            value.insert(KEY_RETIRE_TODO_KEY.to_string(), serde_json::Value::Object(todo_map));
        }
    }
    let bytes = serde_json::to_vec_pretty(&cfg)
        .map_err(|e| format!("identity registry serialize failed: {e}"))?;
    write_private_atomic(&registry_path(root), "identity_registry.json.tmp", &bytes)
}

/// codex r5 P2：每笔注册表事务的收口——原子写成功（rename 已落盘，含
/// 目录同步未确认的形态）后，在同一写锁临界区内消费历史待办。所有写注册
/// 表的出口都经过这里，替代逐出口手工接线（r4 只接了备注更新）；消费
/// 内部自己写表走 plain 版，不会递归触发本函数。
pub(crate) fn commit_registry_locked(
    root: &Path,
    store: &RegistryStore,
    markers: &ProtectedMarkers,
    retired_ops: &PemRetiredOps,
    retire_todo: &KeyRetireTodo,
) -> Result<AtomicWriteOutcome, String> {
    let outcome = write_store_with_markers_and_retired_ops(root, store, markers, retired_ops, retire_todo)?;
    process_retire_todo_locked(root);
    Ok(outcome)
}

// ─── deferred old-key retire todo, registry-carried (codex r5) ────────────────
//
// 一个不可逆删除的授权只能来自「此刻这份注册表」自己的记录，且必须指明
// 删的是哪一个文件实例。旧 key 的延后清理因此记账进注册表
// （[`KEY_RETIRE_TODO_KEY`]，与 PEM 记账同一先例、同一次原子写、同一
// 「登记即撤销」注入层），每条绑定旧 key 文件的实例身份（inode / 长度 /
// 修改时间）；独立的 `identity_retire_todo` 文件不再写也不再按它删任何
// 东西——已经存在的（分支内测试构建留下的）只写一条说明日志，文件留着。

/// keyId → 延后清理条目（操作名 + 要删的旧文件实例）。
pub type KeyRetireTodo = std::collections::BTreeMap<String, KeyRetireTodoEntry>;

/// One deferred old-key cleanup: which explicit operation retired the key,
/// and WHICH file instance it wants gone.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyRetireTodoEntry {
    pub op: String,
    pub file: RetireFileInstance,
}

/// The instance identity of the exact old key file a todo entry names:
/// inode, length and mtime from `symlink_metadata`. A same-path file that
/// is NOT this instance (a re-imported key written over the path, a file
/// restored from a backup) never matches, so the cleanup is voided instead
/// of deleting material a later transaction created.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetireFileInstance {
    pub inode: u64,
    pub len: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: i32,
}

/// `symlink_metadata` as a comparable instance identity: `Ok(None)` = the
/// path has no file (nothing to clean up), `Err` = the instance cannot be
/// read (permission, transient I/O, unsupported platform) — codex r6 P2:
/// swallowing that error into `None` let an explicit removal report success
/// while the old private key stayed on disk with no todo to clean it up.
/// Callers must fail the retirement BEFORE committing when this is `Err`.
pub(crate) fn file_instance(path: &Path) -> Result<Option<RetireFileInstance>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(md) => instance_of_metadata(&md).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "key file instance unreadable ({}): {e} — the retirement is not committed and can be retried",
            path.display()
        )),
    }
}

/// [`RetireFileInstance`] from an already-taken `symlink_metadata`（消费时
/// 用同一次 stat 比对，避免双重取元数据的 TOCTOU 窗口）. `Err` = this
/// platform cannot express a reliable instance: the consumer keeps the todo
/// (no deletion) instead of comparing against a made-up identity.
fn instance_of_metadata(md: &std::fs::Metadata) -> Result<RetireFileInstance, String> {
    let mtime = md
        .modified()
        .map_err(|e| format!("key file modification time unavailable: {e}"))?;
    let (secs, nanos) = match mtime.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos() as i32),
        Err(e) => {
            let d = e.duration();
            (-(d.as_secs() as i64), -(d.subsec_nanos() as i32))
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(RetireFileInstance {
            inode: md.ino(),
            len: md.len(),
            mtime_secs: secs,
            mtime_nanos: nanos,
        })
    }
    // codex r6 P2（移动 crate 的 Windows host 构建）：`MetadataExt::ino()`
    // 只在 Unix 存在。没有可靠 inode 的平台不能表达「同一个文件实例」——
    // 明确报错：arm 在退役提交前失败（恢复后可重试），消费端保留待办、
    // 不删任何东西。绝不拿一个会误配的伪实例去授权删除。
    #[cfg(not(unix))]
    {
        let _ = (secs, nanos);
        Err("file instance identity is unavailable on this platform (no inode)".to_string())
    }
}

/// Arm the deferred cleanup for `key_id`'s OLD key file: records the exact
/// instance currently on disk. A file that is not there needs no cleanup and
/// arms nothing. `Err` (instance unreadable) must abort the retirement
/// before its registry commit — caller holds the write lock.
pub(crate) fn arm_key_retire_todo(
    todo: &mut KeyRetireTodo,
    root: &Path,
    key_id: &str,
    op: &'static str,
) -> Result<(), String> {
    if let Some(file) = file_instance(&key_file_path(root, key_id))? {
        todo.insert(
            key_id.to_string(),
            KeyRetireTodoEntry {
                op: op.to_string(),
                file,
            },
        );
    }
    Ok(())
}

const KEY_RETIRE_TODO_KEY: &str = "identity_key_retire_todo";

/// The deferred old-key cleanup todo from the registry JSON. Strict: a
/// malformed map, a non-canonical keyId, an unknown operation name or an
/// incomplete file instance is corruption (`Err`) — an entry this code
/// cannot fully understand must never authorize a deletion.
pub(crate) fn read_key_retire_todo(root: &Path) -> Result<KeyRetireTodo, String> {
    let path = registry_path(root);
    if !path.exists() {
        return Ok(KeyRetireTodo::new());
    }
    let cfg = registry::read_config_strict_at(Some(&path))?
        .ok_or_else(|| "identity registry vanished mid-read".to_string())?;
    read_key_retire_todo_from_cfg(&cfg)
}

fn read_key_retire_todo_from_cfg(cfg: &serde_json::Value) -> Result<KeyRetireTodo, String> {
    let Some(raw) = cfg.get(KEY_RETIRE_TODO_KEY) else {
        return Ok(KeyRetireTodo::new());
    };
    match raw {
        serde_json::Value::Null => Ok(KeyRetireTodo::new()),
        serde_json::Value::Object(map) => {
            let mut todo = KeyRetireTodo::new();
            for (key_id, value) in map {
                if !is_canonical_key_id(key_id) {
                    return Err(format!(
                        "identity config corrupt: {KEY_RETIRE_TODO_KEY} key {key_id} is not a canonical keyId"
                    ));
                }
                let entry: KeyRetireTodoEntry = serde_json::from_value(value.clone())
                    .map_err(|e| {
                        format!(
                            "identity config corrupt: {KEY_RETIRE_TODO_KEY}[{key_id}] is not a valid retire todo entry ({e})"
                        )
                    })?;
                check_operation_name(&entry.op, KEY_RETIRE_TODO_KEY, key_id)?;
                validate_file_instance(&entry.file, key_id)?;
                todo.insert(key_id.clone(), entry);
            }
            Ok(todo)
        }
        other => Err(format!("identity config corrupt: {KEY_RETIRE_TODO_KEY} is {other}")),
    }
}

/// codex r6 P2（发现 3）：实例字段的可表示范围。写入端
/// （[`instance_of_metadata`]）只会产生 |nanos| < 1e9 且秒/纳秒同号
/// （秒为 0 时不约束）的值；解析端此前只检查整数类型，构造
/// `mtime_nanos = 1000000000` 这类写入端不可能产生的值能进表，让整轮
/// 清理继续并消费别的条目。非法字段 = 整表 corrupt（不删任何东西）。
fn validate_file_instance(file: &RetireFileInstance, key_id: &str) -> Result<(), String> {
    const NANOS_PER_SEC: i32 = 1_000_000_000;
    if file.mtime_nanos <= -NANOS_PER_SEC || file.mtime_nanos >= NANOS_PER_SEC {
        return Err(format!(
            "identity config corrupt: {KEY_RETIRE_TODO_KEY}[{key_id}] has an out-of-range mtime_nanos ({}) — the writer never produces |nanos| >= 1000000000",
            file.mtime_nanos
        ));
    }
    // 写入端对 epoch 之前的时刻用带符号的秒+纳秒（同号）；秒为 0 时
    // 纳秒可正可负。别的一切组合都是写入端不可能产出的值。
    let sign_ok = file.mtime_secs == 0
        || (file.mtime_secs > 0 && file.mtime_nanos >= 0)
        || (file.mtime_secs < 0 && file.mtime_nanos <= 0);
    if !sign_ok {
        return Err(format!(
            "identity config corrupt: {KEY_RETIRE_TODO_KEY}[{key_id}] has inconsistent mtime_secs/mtime_nanos signs ({} / {})",
            file.mtime_secs, file.mtime_nanos
        ));
    }
    Ok(())
}

/// ONE consistent read of the registry file for every deletion decision
/// (codex r6 P1): the shared store plus ALL THREE mobile additive fields
/// (protected markers, PEM retirement evidence, table-carried old-key todo).
///
/// Before this snapshot existed the PEM scan read the shared store and the
/// evidence, but the ordinary branch read the markers separately, the
/// explicit branch read neither markers nor todo, and the boot migration
/// skipped the markers — so a registry whose additive field was corrupt
/// could still authorize a PEM deletion. Parsing all four parts from the
/// SAME parsed JSON (one file read, under the identity write lock) makes
/// "the registry says so" mean one thing, and any malformed field surfaces
/// as `Err` before a deletion decision. `None` = no registry file.
///
/// The shared invariants are NOT validated here: callers keep their
/// existing ordering (a specific Kept reason before the invariant gate, and
/// [`confirm_keystore_state_confirmed`] before every unlink), but they all
/// validate THIS `store` instance.
pub(crate) struct RegistrySnapshot {
    pub store: RegistryStore,
    pub markers: ProtectedMarkers,
    pub retired_ops: PemRetiredOps,
    pub retire_todo: KeyRetireTodo,
}

pub(crate) fn read_registry_snapshot(
    root: &Path,
) -> Result<Option<RegistrySnapshot>, String> {
    let path = registry_path(root);
    if !path.exists() {
        return Ok(None);
    }
    let cfg = registry::read_config_strict_at(Some(&path))?
        .ok_or_else(|| "identity registry vanished mid-read".to_string())?;
    Ok(Some(RegistrySnapshot {
        store: registry::read_store(&cfg)?,
        markers: read_protected_markers_from_cfg(&cfg)?,
        retired_ops: read_pem_retired_ops_from_cfg(&cfg)?,
        retire_todo: read_key_retire_todo_from_cfg(&cfg)?,
    }))
}

// ─── private-file write ──────────────────────────────────────────────────────

/// Persist a key file's raw bytes (container or plaintext PEM — the form is
/// the caller's choice, the registry marker must agree) atomically with 0600
/// via the per-key tmp file (contract b2b §2: 逐 key 独立临时文件). A
/// durability hiccup after the rename keeps the key (warn-logged), per
/// codex r3-m P1.
/// Write a key file. `Ok(Some(reason))` = the rename is in place but the
/// keys-directory sync could not be confirmed (codex r3-n P1): the caller
/// must not run cleanups that depend on this write before confirming it.
pub(crate) fn write_key_file(
    root: &Path,
    key_id: &str,
    data: &[u8],
) -> Result<Option<String>, String> {
    Ok(match write_private_atomic(
        &key_file_path(root, key_id),
        &format!(".{key_id}.tmp"),
        data,
    )? {
        AtomicWriteOutcome::Durable => None,
        AtomicWriteOutcome::RenamedDurabilityUnconfirmed(reason) => {
            tracing::warn!("key file {key_id}: in place but directory sync unconfirmed ({reason})");
            Some(reason)
        }
    })
}

// ─── deferred old-key cleanup (codex r5：待办入注册表 + 文件实例绑定) ─────────
//
// 一个不可逆删除的授权只能来自「此刻这份注册表」自己的记录（完整校验
// 通过，含移动壳加性字段），并且要指明删的是哪一个文件实例。注册表以外
// 记下的任何东西——独立的待办文件、旧的文件标记——都只是提示，不能单独
// 授权删除；认不出来源的一律留下并写日志。延后清理的条目记账进注册表
// （[`KEY_RETIRE_TODO_KEY`]），与授权那次退役同一次原子写提交、重新登记
// 同一提交撤销；独立的 `identity_retire_todo` 文件不再写、不再读、不再
// 按它删任何东西。

fn retire_todo_path(root: &Path) -> PathBuf {
    root.join("identity_retire_todo")
}

/// Re-run the directory open+fsync pair for `dir` once (codex r3-n P1: a
/// transient failure is resolved right here without bothering the user).
pub(crate) fn confirm_dir_sync(dir: &Path) -> bool {
    match std::fs::File::open(dir) {
        Ok(f) => f.sync_all().is_ok(),
        Err(_) => false,
    }
}

/// codex r4 P1/P2 + r5 6(a)：删除类清理（旧 key 文件、PEM）共用的前置确认
/// ——「经过确认的磁盘状态」一次定义：
/// 1. 注册表文件确实在盘上（缺失 ≠ 空表——读成空表会让任何「注册表不再
///    引用」的判断失真，codex 实验：仅缺注册表时补做删掉了旧默认钥）；
/// 2. 注册表非空且结构有效（`validate_invariants`）；
/// 3. 注册表登记的每个 key 文件存在且可读（结构校验不检查登记文件——
///    codex 实验：保留新注册表、新 key 的目录项丢失时，这一步是唯一的
///    拦截点）；
/// 4. 注册表目录与密钥目录的目录项同步都已确认（掉电回滚窗口已关）。
///
/// 任一项不明 → `Err`（说明原因），调用方必须保留旧文件与待办。
/// 调用方持身份写锁。
pub(crate) fn confirm_keystore_state_confirmed(
    root: &Path,
    store: &RegistryStore,
) -> Result<(), String> {
    if !registry_path(root).exists() {
        return Err("the registry file itself is missing".to_string());
    }
    if store.keys.is_empty() {
        return Err("the registry holds no key".to_string());
    }
    registry::validate_invariants(store)
        .map_err(|e| format!("registry invariants failed ({e})"))?;
    for entry in &store.keys {
        match std::fs::read(key_file_path(root, &entry.key_id)) {
            Ok(bytes) if !bytes.is_empty() => {}
            Err(e) => {
                return Err(format!(
                    "key file of {} is missing or unreadable ({e})",
                    entry.key_id
                ))
            }
            Ok(_) => return Err(format!("key file of {} is empty", entry.key_id)),
        }
    }
    if !confirm_dir_sync(root) {
        return Err("the data-directory sync is still unconfirmed".to_string());
    }
    if !confirm_dir_sync(&keys_dir(root)) {
        return Err("the keys-directory sync is still unconfirmed".to_string());
    }
    Ok(())
}

/// 已废弃的独立待办文件说明日志只发一次（启动 + 每笔确认写入都会路过
/// 补做，不能刷屏）。
fn warn_legacy_todo_file_once(root: &Path) {
    static WARNED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    let path = retire_todo_path(root);
    if !path.exists() {
        return;
    }
    let set = WARNED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    let mut guard = set.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.insert(path.clone()) {
        tracing::warn!(
            "identity: a legacy identity_retire_todo FILE is present — this build no longer reads or acts on it (the deferred old-key todo lives in the registry); the file is left untouched"
        );
    }
}

/// Run the deferred old-key cleanups (boot time). Takes the identity write
/// lock; callers already inside the critical section use
/// [`process_retire_todo_locked`]. Returns the still-pending keyIds.
// host 构建没有启动接线（lib.rs 的 android/ios 块），待办只由移动端启动
// 与测试驱动。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn process_retire_todo(root: &Path) -> Vec<String> {
    let _guard = identity_store_write_lock();
    process_retire_todo_locked(root)
}

/// [`process_retire_todo`] without taking the lock — for callers already
/// holding [`identity_store_write_lock`]（每笔注册表事务收口的钩子、启动
/// 接线）. The whole pass is a no-op unless THIS registry (present, fully
/// validated including the mobile additive fields) carries the todo.
pub(crate) fn process_retire_todo_locked(root: &Path) -> Vec<String> {
    warn_legacy_todo_file_once(root);
    // 方向 3：补做只在注册表完整校验通过之后进行。注册表缺失 → 从 PEM
    // 重建的表里不会有任何待办与记账 → 什么都不会被删——这正是要的结果。
    // （旧的独立待办文件在这里也不构成来源——不读、不按它删。）
    // codex r6 P1：一次读取、一次解析（共享 + 全部三个加性字段）。此前
    // 这里把共享表与三个字段分成四次读；现在任何字段损坏都在这里先停下，
    // 不在无法理解自己记账的表上做删除。
    let snapshot = match read_registry_snapshot(root) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return Vec::new(),
        Err(e) => {
            tracing::warn!("identity: deferred old-key cleanup skipped — {e}");
            return Vec::new();
        }
    };
    let store = snapshot.store;
    let markers = snapshot.markers;
    let ops = snapshot.retired_ops;
    let todo = snapshot.retire_todo;
    if todo.is_empty() {
        return Vec::new();
    }
    if let Err(reason) = confirm_keystore_state_confirmed(root, &store) {
        tracing::warn!(
            "identity: deferred old-key cleanup kept ({len} entries) — {reason}",
            len = todo.len()
        );
        return todo.keys().cloned().collect();
    }

    let mut pending = Vec::new();
    let mut consumed = Vec::new(); // 已删除或已作废的条目（从表中移除）
    for (key_id, entry) in &todo {
        if store.keys.iter().any(|e| &e.key_id == key_id) {
            // 注册表又登记了它（回滚/重新登记）——登记即撤销会在下一次写入
            // 生效；本轮保守跳过，不删文件。
            pending.push(key_id.clone());
            continue;
        }
        let current = std::fs::symlink_metadata(key_file_path(root, key_id));
        match current {
            // 文件已没了（同路径重导入失败被回收、或已被清）——无对象，
            // 条目作废。
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::warn!(
                    "identity: retire todo entry {key_id} voided — the file instance it names is gone"
                );
                consumed.push(key_id.clone());
            }
            // 读取不明（权限等）→ 保留，绝不删。
            Err(e) => {
                tracing::warn!("identity: retire todo entry {key_id} kept — file instance unreadable: {e}");
                pending.push(key_id.clone());
            }
            Ok(current) => {
                // codex r5 P1：逐项比对文件实例（inode/长度/修改时间）。
                // 对得上才是那一次退役留下的旧文件；对不上（同名路径上是
                // 重新导入写出的新文件、或备份恢复出来的文件）不删、条目
                // 作废。
                // codex r6 P2：取不到可比较的实例（平台无 inode、mtime 不可
                // 用）按「保留待办」处理——不 panic、不删除。
                let current_instance = match instance_of_metadata(&current) {
                    Ok(instance) => instance,
                    Err(e) => {
                        tracing::warn!(
                            "identity: retire todo entry {key_id} kept — instance unavailable: {e}"
                        );
                        pending.push(key_id.clone());
                        continue;
                    }
                };
                if current_instance != entry.file {
                    tracing::warn!(
                        "identity: retire todo entry {key_id} voided — the file on that path is a DIFFERENT instance than the one the retired transaction recorded (re-import or restore), it stays"
                    );
                    consumed.push(key_id.clone());
                    continue;
                }
                match delete_key_file(root, key_id) {
                    Ok(()) => consumed.push(key_id.clone()),
                    Err(e) => {
                        tracing::warn!("identity: retire todo entry {key_id} kept: {e}");
                        pending.push(key_id.clone());
                    }
                }
            }
        }
    }
    if !consumed.is_empty() {
        // 从表中移除已消费/已作废的条目并原子写回（plain 写——消费本身就是
        // 补做，不需要再触发钩子）。
        let mut todo_now = todo.clone();
        for key_id in &consumed {
            todo_now.remove(key_id);
        }
        if let Err(e) =
            write_store_with_markers_and_retired_ops(root, &store, &markers, &ops, &todo_now)
        {
            tracing::warn!(
                "identity: retire todo rewrite failed: {e} — the consumed entries stay in the registry and are re-voided on the next pass (re-deleting a gone file is a harmless NotFound)"
            );
        }
    }
    pending
}

/// Remove a key file (the registry-remove apply half). A file that is
/// already gone is success — the registry entry is the source of truth, a
/// stray file is inert litter.
pub(crate) fn delete_key_file(root: &Path, key_id: &str) -> Result<(), String> {
    match std::fs::remove_file(key_file_path(root, key_id)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("key file removal failed: {e}")),
    }
}

/// What [`write_private_atomic`] actually achieved (codex r3-m P1): the
/// rename is the atomic commit — once it succeeded the replacement IS in
/// place. A caller that treats a later durability hiccup as "write failed"
/// would destroy live data (the registration flow used to delete the
/// freshly-written key file because the directory open/fsync failed AFTER
/// the rename had already swapped the registry in).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AtomicWriteOutcome {
    /// The replacement is in place AND its directory entry was synced.
    Durable,
    /// The replacement is in place; only the directory-entry durability step
    /// (open or fsync) failed. The content survives a process restart, a
    /// power cut MIGHT lose the rename. Callers MUST keep the new content —
    /// the sync simply remains unconfirmed until the next private write to
    /// that directory.
    RenamedDurabilityUnconfirmed(String),
}

impl AtomicWriteOutcome {
    /// Map to the plain `Result<(), String>` most callers want: durability
    /// hiccups are logged (the content IS in place) and never fail the
    /// operation; a genuine pre-rename failure propagates. `pub(crate)` so
    /// the legacy identity.pem write path (identity.rs write_identity) shares
    /// the same durability semantics (codex r3-m 顺手项).
    pub(crate) fn into_plain(self, what: &str) -> Result<(), String> {
        match self {
            AtomicWriteOutcome::Durable => Ok(()),
            AtomicWriteOutcome::RenamedDurabilityUnconfirmed(reason) => {
                tracing::warn!(
                    "{what}: replacement is in place but directory durability is \
                     unconfirmed ({reason})"
                );
                Ok(())
            }
        }
    }
}

/// 0600 write of `data` to `final_path` via `tmp_name` + rename (the
/// per-key tmp files replace the legacy shared `.identity.pem.tmp`).
/// `Err` means the final_path was NOT replaced (tmp write/fsync or rename
/// failed; the tmp file is cleaned up); `Ok` means the replacement is in
/// place, with [`AtomicWriteOutcome`] saying whether durability was
/// confirmed.
pub(crate) fn write_private_atomic(
    final_path: &Path,
    tmp_name: &str,
    data: &[u8],
) -> Result<AtomicWriteOutcome, String> {
    let dir = final_path
        .parent()
        .ok_or_else(|| "key path has no parent directory".to_string())?;
    let tmp_path = dir.join(tmp_name);
    let res = (|| -> Result<AtomicWriteOutcome, String> {
        use std::io::Write as _;
        #[cfg(test)]
        if fault_tmp_open_for(final_path) {
            return Err("tmp key write failed: Permission denied (injected)".to_string());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp_path)
                .map_err(|e| format!("tmp key write failed: {e}"))?;
            f.write_all(data)
                .map_err(|e| format!("tmp key write failed: {e}"))?;
            // codex r1 (issue #16 W5-09 十项核实 5): private key material must
            // survive a power cut, not just a process restart — sync the data
            // before the rename, and the directory entry after it.
            f.sync_all().map_err(|e| format!("tmp key fsync failed: {e}"))?;
        }
        #[cfg(not(unix))]
        {
            let mut f = std::fs::File::create(&tmp_path)
                .map_err(|e| format!("tmp key write failed: {e}"))?;
            f.write_all(data)
                .map_err(|e| format!("tmp key write failed: {e}"))?;
            f.sync_all().map_err(|e| format!("tmp key fsync failed: {e}"))?;
        }
        std::fs::rename(&tmp_path, final_path).map_err(|e| format!("atomic rename failed: {e}"))?;
        // The rename has committed the replacement; everything below only
        // decides BETWEEN Durable and RenamedDurabilityUnconfirmed — it can
        // no longer fail the write.
        #[cfg(unix)]
        {
            let open_dir = |dir: &Path| -> Result<std::fs::File, String> {
                #[cfg(test)]
                if fault_dir_open_for(final_path) {
                    return Err("key dir open failed: Permission denied (injected)".to_string());
                }
                std::fs::File::open(dir).map_err(|e| format!("key dir open failed: {e}"))
            };
            let dir_file = match open_dir(dir) {
                Ok(f) => f,
                Err(reason) => return Ok(AtomicWriteOutcome::RenamedDurabilityUnconfirmed(reason)),
            };
            #[cfg(test)]
            if fault_dir_sync_for(final_path) {
                return Ok(AtomicWriteOutcome::RenamedDurabilityUnconfirmed(
                    "key dir fsync failed: injected".to_string(),
                ));
            }
            if let Err(e) = dir_file.sync_all() {
                return Ok(AtomicWriteOutcome::RenamedDurabilityUnconfirmed(format!(
                    "key dir fsync failed: {e}"
                )));
            }
        }
        #[cfg(not(unix))]
        {
            // No portable directory-fsync equivalent off unix; the data fsync
            // above still bounds the loss window to the rename itself.
        }
        Ok(AtomicWriteOutcome::Durable)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp_path); // never strand a tmp key file
    }
    res
}

// ─── test-only fault injection (codex r3-m P1: the dir open/fsync failures
// happen after the rename; injecting them per final-path lets tests exercise
// the RenamedDurabilityUnconfirmed classification without chmod tricks on
// shared directories). Scoped to exact paths so parallel tests never
// interfere. ─────────────────────────────────────────────────────────────────
#[cfg(test)]
static FAULT_DIR_OPEN_FOR: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));
/// codex r3-m（M3a 退回实验的修正）：注入「tmp 文件 open 失败」——rename
/// 之前的真写失败，`write_private_atomic` 以 Err 传播。与 FAULT_DIR_OPEN_FOR
/// （rename 之后的目录 open，持久化未确认）分开，受阻用例才能精确失能
/// 单个目标的写入而不误伤同目录的其他写。
#[cfg(test)]
static FAULT_TMP_OPEN_FOR: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));
#[cfg(test)]
static FAULT_DIR_SYNC_FOR: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

#[cfg(test)]
fn fault_dir_open_for(final_path: &Path) -> bool {
    FAULT_DIR_OPEN_FOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(final_path)
}

#[cfg(test)]
fn fault_tmp_open_for(final_path: &Path) -> bool {
    FAULT_TMP_OPEN_FOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(final_path)
}

#[cfg(test)]
fn fault_dir_sync_for(final_path: &Path) -> bool {
    FAULT_DIR_SYNC_FOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(final_path)
}

/// Inject a TMP-WRITE (pre-rename, propagating Err) failure for exactly
/// `final_path`'s write (tests).
#[cfg(test)]
pub(crate) fn fault_tmp_open_for_test(final_path: &Path) {
    FAULT_TMP_OPEN_FOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(final_path.to_path_buf());
}

/// Inject a dir-open failure for exactly `final_path`'s write (tests).
#[cfg(test)]
pub(crate) fn fault_dir_sync_for_test(final_path: &Path) {
    FAULT_DIR_SYNC_FOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(final_path.to_path_buf());
}

/// Remove the fault injected for exactly `final_path` (tests) — precise, so
/// parallel tests that each inject their own path never clear each other's
/// state the way the global clear would.
#[cfg(test)]
pub(crate) fn fault_clear_path_for_test(final_path: &Path) {
    FAULT_TMP_OPEN_FOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(final_path);
    FAULT_DIR_OPEN_FOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(final_path);
    FAULT_DIR_SYNC_FOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(final_path);
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn setup() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let pem = dir.path().join("identity.pem");
        (dir, pem)
    }

    pub(super) fn write_pem(pem: &Path, identity: &Identity) {
        std::fs::write(pem, identity.to_pkcs8_pem().unwrap().as_bytes()).unwrap();
    }

    #[test]
    fn fresh_install_is_noop_and_lazy() {
        let (dir, pem) = setup();
        assert_eq!(
            migrate_legacy_identity_pem(dir.path(), &pem).unwrap(),
            MigrationOutcome::NoLegacyFile
        );
        assert!(!registry_path(dir.path()).exists()); // lazily created later
        assert!(!keys_dir(dir.path()).exists());
    }

    #[test]
    fn migration_copies_registers_and_keeps_the_pem() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        let key_id = key_id_of(&id);

        let out = migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        assert_eq!(
            out,
            MigrationOutcome::Migrated {
                key_id: key_id.clone()
            }
        );

        // key file = byte-identical pem copy; the pem itself survives intact
        let stored = std::fs::read(key_file_path(dir.path(), &key_id)).unwrap();
        assert_eq!(stored, std::fs::read(&pem).unwrap());

        let store = read_store(dir.path()).unwrap();
        assert_eq!(store.keys.len(), 1);
        assert_eq!(store.keys[0].key_id, key_id);
        assert_eq!(store.keys[0].path, None);
        assert!(store.keys[0].pubkey_ssh.starts_with("ssh-ed25519 "));
        assert_eq!(store.default_key_id, None); // single-key compat state
                                                // the registered line round-trips the shared registry's parser
        assert!(ssh_key::PublicKey::from_openssh(&store.keys[0].pubkey_ssh).is_ok());

        // idempotent rerun
        assert_eq!(
            migrate_legacy_identity_pem(dir.path(), &pem).unwrap(),
            MigrationOutcome::AlreadyMigrated
        );
        assert_eq!(read_store(dir.path()).unwrap().keys.len(), 1);
    }

    #[test]
    fn corrupt_pem_reports_and_never_generates_or_registers() {
        let (dir, pem) = setup();
        std::fs::write(&pem, b"not a pem at all").unwrap();
        let err = migrate_legacy_identity_pem(dir.path(), &pem).unwrap_err();
        assert!(err.contains("corrupt"), "{err}");
        assert!(!registry_path(dir.path()).exists());
        assert_eq!(std::fs::read(&pem).unwrap(), b"not a pem at all"); // untouched
                                                                       // no key file was materialized
        assert!(keys_dir(dir.path())
            .read_dir()
            .map(|mut d| d.next().is_none())
            .unwrap_or(true));
    }

    #[test]
    fn interrupt_after_key_copy_converges_on_rerun() {
        // Simulate the crash window: key file written, registry write never
        // happened (fresh boot finds pem + orphan key file).
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        let key_id = key_id_of(&id);
        std::fs::create_dir_all(keys_dir(dir.path())).unwrap();
        std::fs::write(key_file_path(dir.path(), &key_id), b"stale partial").unwrap();

        let out = migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        assert_eq!(
            out,
            MigrationOutcome::Migrated {
                key_id: key_id.clone()
            }
        );
        // the rerun re-copied the real bytes over the partial file
        assert_eq!(
            std::fs::read(key_file_path(dir.path(), &key_id)).unwrap(),
            std::fs::read(&pem).unwrap()
        );
    }

    #[test]
    fn registry_entry_without_its_key_file_is_detected_at_read() {
        // contract §4.4: the key files are checked by the consumers; here we
        // pin that a hand-broken store (key file deleted) still parses and
        // the missing file is observable via key_file_path existence.
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let store = read_store(dir.path()).unwrap();
        let kp = key_file_path(dir.path(), &store.keys[0].key_id);
        std::fs::remove_file(&kp).unwrap();
        assert!(!kp.exists());
        assert_eq!(read_store(dir.path()).unwrap().keys.len(), 1); // store intact
    }

    #[test]
    fn corrupt_registry_is_an_error_never_a_rebuild() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        std::fs::write(registry_path(dir.path()), b"{ broken").unwrap();
        assert!(read_store(dir.path()).is_err());
        // migration refuses to "fix" it by re-registering
        let err = migrate_legacy_identity_pem(dir.path(), &pem).unwrap_err();
        assert!(err.contains("corrupt"), "{err}");
        assert_eq!(
            std::fs::read(registry_path(dir.path())).unwrap(),
            b"{ broken"
        );
    }

    #[test]
    fn write_store_is_atomic_and_leaves_no_tmp() {
        let (dir, _pem) = setup();
        let mut store = read_store(dir.path()).unwrap();
        let id = Identity::generate();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id_of(&id),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&id),
                comment: String::new(),
                created_at: 1,
            },
        )
        .unwrap();
        let _guard = identity_store_write_lock();
        write_store(dir.path(), &store).unwrap();
        assert!(registry_path(dir.path()).exists());
        assert!(
            dir.path()
                .join("identity_registry.json.tmp")
                .read_dir()
                .is_err()
                || !dir.path().join("identity_registry.json.tmp").exists()
        );
        assert_eq!(read_store(dir.path()).unwrap().keys.len(), 1);
    }

    // ─── protected markers (contract b2b §1.1, B2-b step 5) ─────────────────

    #[test]
    fn protected_markers_round_trip_and_are_preserved_by_write_store() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        let store = read_store(dir.path()).unwrap();

        // Explicit marker write (what the step-6 registration/protection
        // flows will do).
        let mut markers = ProtectedMarkers::new();
        markers.insert(key_id.clone(), true);
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(dir.path(), &store, &markers).unwrap();
        }
        assert_eq!(
            read_protected_markers(dir.path()).unwrap().get(&key_id),
            Some(&true)
        );

        // An unrelated registry mutation through write_store preserves the
        // markers (the shared writer rebuilds the JSON; mobile re-injects).
        let mut moved = read_store(dir.path()).unwrap();
        registry::set_default_key(&mut moved, &key_id).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store(dir.path(), &moved).unwrap();
        }
        assert_eq!(
            read_protected_markers(dir.path()).unwrap().get(&key_id),
            Some(&true)
        );
        // The store itself is untouched by the extra key.
        assert_eq!(read_store(dir.path()).unwrap().keys.len(), 1);

        // Only `true` is persisted — absent means plaintext (a migrated key
        // has no marker at all).
        let mut cleared = ProtectedMarkers::new();
        cleared.insert(key_id.clone(), false);
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(dir.path(), &moved, &cleared).unwrap();
        }
        assert!(!read_protected_markers(dir.path())
            .unwrap()
            .contains_key(&key_id));

        // No registry file yet → no markers.
        let (dir2, _pem2) = setup();
        assert!(read_protected_markers(dir2.path()).unwrap().is_empty());
    }

    #[test]
    fn corrupt_protected_markers_refuse_instead_of_defaulting() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let store = read_store(dir.path()).unwrap();

        // A malformed marker value — silently reading it as "plaintext"
        // would misroute load errors (container → passphrase_required vs
        // key_file_invalid), so it is corruption.
        let mut cfg = serde_json::Value::Object(Default::default());
        registry::write_store_to_config(&mut cfg, &store);
        for bad in [
            serde_json::json!({ "someKey": "yes" }),
            serde_json::json!(7),
            serde_json::json!([true]),
        ] {
            cfg.as_object_mut()
                .unwrap()
                .insert("identity_key_protected".to_string(), bad);
            std::fs::write(
                registry_path(dir.path()),
                serde_json::to_vec_pretty(&cfg).unwrap(),
            )
            .unwrap();
            let err = read_protected_markers(dir.path()).unwrap_err();
            assert!(err.contains("corrupt"), "{err}");
        }
    }

    /// codex r7 P2：保护标记的成员名本身也必须能解码成产品 keyId。只把
    /// 名字弄坏、布尔值仍合法时，修复前解析器照收（启动 AlreadyMigrated、
    /// 快照与删除前确认都放行）；现在与另两个加性字段同一语义——整表
    /// corrupt，整份快照 Err，任何清理入口都拿不到“可确认的表”。
    #[test]
    fn non_canonical_protected_marker_names_are_corrupt() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        let store = read_store(dir.path()).unwrap();

        let mut cfg = serde_json::Value::Object(Default::default());
        registry::write_store_to_config(&mut cfg, &store);
        for bad in ["not-a-key-id", "with/path", "a+b/cd==notcanonical", ""] {
            assert!(!is_canonical_key_id(bad));
            let mut map = serde_json::Map::new();
            map.insert(bad.to_string(), serde_json::Value::Bool(true));
            cfg.as_object_mut()
                .unwrap()
                .insert(MARKERS_KEY.to_string(), serde_json::Value::Object(map));
            std::fs::write(
                registry_path(dir.path()),
                serde_json::to_vec_pretty(&cfg).unwrap(),
            )
            .unwrap();
            let err = read_protected_markers(dir.path()).unwrap_err();
            assert!(
                err.contains(MARKERS_KEY) && err.contains("canonical keyId"),
                "a marker name that cannot decode to the product keyId must be corruption ({bad:?}): {err}"
            );
            let snapshot = read_registry_snapshot(dir.path())
                .err()
                .expect("the whole snapshot must refuse the bad name");
            assert!(
                snapshot.contains(MARKERS_KEY) && snapshot.contains("canonical keyId"),
                "the whole snapshot must refuse the bad name ({bad:?}): {snapshot}"
            );
        }

        // A canonical member name still round-trips — the fix rejects only names
        // the product could never produce.
        let mut map = serde_json::Map::new();
        map.insert(key_id.clone(), serde_json::Value::Bool(true));
        cfg.as_object_mut()
            .unwrap()
            .insert(MARKERS_KEY.to_string(), serde_json::Value::Object(map));
        std::fs::write(
            registry_path(dir.path()),
            serde_json::to_vec_pretty(&cfg).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_protected_markers(dir.path()).unwrap().get(&key_id),
            Some(&true)
        );
    }
    /// 已经存在的旧版独立待办文件：不读、不按它删任何东西，只留文件并
    /// 写一条说明日志（认不出来源的留下——方向原则）。
    #[test]
    fn a_legacy_todo_file_is_never_acting_on() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        let mut store = read_store(dir.path()).unwrap();
        registry::remove_entry(&mut store, &key_id).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store(dir.path(), &store).unwrap();
        }
        // 旧版构建留下的待办文件：点名这把已不在注册表的钥。
        std::fs::write(retire_todo_path(dir.path()), format!("{key_id}\n")).unwrap();

        let pending = process_retire_todo(dir.path());
        assert!(pending.is_empty());
        assert!(
            key_file_path(dir.path(), &key_id).exists(),
            "a file named by a legacy todo FILE must never be deleted — the file is not a source of deletion authority"
        );
        assert!(retire_todo_path(dir.path()).exists(), "the legacy file is left untouched");
    }

    /// 表待办字段的卫生：非规范 keyId / 未知操作名 / 残缺实例 = corrupt，
    /// 整轮清理停止、什么都删不了（r4 行校验的表字段对应物）。
    #[test]
    fn a_corrupt_todo_field_stops_the_cleanup_round() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        let mut store = read_store(dir.path()).unwrap();
        registry::remove_entry(&mut store, &key_id).unwrap();
        {
            let _guard = identity_store_write_lock();
            let markers = read_protected_markers(dir.path()).unwrap();
            let ops = read_pem_retired_ops(dir.path()).unwrap();
            let mut todo = KeyRetireTodo::new();
            todo.insert(
                key_id.clone(),
                KeyRetireTodoEntry {
                    op: "remove".to_string(),
                    file: file_instance(&key_file_path(dir.path(), &key_id))
                        .unwrap()
                        .unwrap(),
                },
            );
            write_store_with_markers_and_retired_ops(dir.path(), &store, &markers, &ops, &todo)
                .unwrap();
        }
        let registry = registry_path(dir.path());
        for (label, bad) in [
            ("path-component key", serde_json::json!({ "../escape": { "op": "remove", "file": { "inode": 1, "len": 1, "mtime_secs": 0, "mtime_nanos": 0 } } })),
            ("non-canonical key", serde_json::json!({ "v4:?": { "op": "remove", "file": { "inode": 1, "len": 1, "mtime_secs": 0, "mtime_nanos": 0 } } })),
            ("unknown op", serde_json::json!({ "another": { "op": "unknown", "file": { "inode": 1, "len": 1, "mtime_secs": 0, "mtime_nanos": 0 } } })),
            ("empty op", serde_json::json!({ "another": { "op": "", "file": { "inode": 1, "len": 1, "mtime_secs": 0, "mtime_nanos": 0 } } })),
            ("title-case op", serde_json::json!({ "another": { "op": "Remove", "file": { "inode": 1, "len": 1, "mtime_secs": 0, "mtime_nanos": 0 } } })),
            ("incomplete instance", serde_json::json!({ "another": { "op": "remove", "file": { "inode": 1 } } })),
            ("not an object", serde_json::json!("garbage")),
        ] {
            let mut cfg: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&registry).unwrap()).unwrap();
            cfg["identity_key_retire_todo"] = bad;
            std::fs::write(&registry, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();

            let pending = process_retire_todo(dir.path());
            assert!(pending.is_empty(), "{label}: the corrupt field stops the round");
            assert!(
                key_file_path(dir.path(), &key_id).exists(),
                "{label}: nothing is deleted while the todo field is corrupt"
            );
            assert!(
                read_key_retire_todo(dir.path()).is_err(),
                "{label}: the corrupt field stays for diagnosis"
            );
        }
    }

    /// 注册表自带的表待办正常消费：keyId 不再登记、文件实例匹配 → 文件
    /// 删除、条目随注册表写回清除（同一原子写）。
    #[test]
    fn a_registry_todo_entry_is_consumed_with_instance_binding() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        let old_instance = file_instance(&key_file_path(dir.path(), &key_id))
            .unwrap()
            .unwrap();
        // 第二把钥：消费的世界不能是空注册表（空表本身不清理）。
        let other = Identity::generate();
        let mut store = read_store(dir.path()).unwrap();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id_of(&other),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&other),
                comment: "second".to_string(),
                created_at: 2,
            },
        )
        .unwrap();
        write_key_file(dir.path(), &key_id_of(&other), other.to_pkcs8_pem().unwrap().as_bytes())
            .unwrap();
        registry::remove_entry(&mut store, &key_id).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store(dir.path(), &store).unwrap();
        }
        {
            let _guard = identity_store_write_lock();
            let store = read_store(dir.path()).unwrap();
            let markers = read_protected_markers(dir.path()).unwrap();
            let ops = read_pem_retired_ops(dir.path()).unwrap();
            let mut todo = KeyRetireTodo::new();
            todo.insert(
                key_id.clone(),
                KeyRetireTodoEntry {
                    op: "remove".to_string(),
                    file: old_instance,
                },
            );
            write_store_with_markers_and_retired_ops(dir.path(), &store, &markers, &ops, &todo)
                .unwrap();
        }
        let pending = process_retire_todo(dir.path());
        assert!(pending.is_empty());
        assert!(!key_file_path(dir.path(), &key_id).exists(), "the matching instance is deleted");
        assert!(
            read_key_retire_todo(dir.path()).unwrap().is_empty(),
            "the consumed entry is removed in the same atomic write"
        );
    }

    /// 实例绑定：同名路径上的**另一个文件实例**（重新导入写出的新文件、
    /// 或备份恢复出来的文件）不匹配 → 不删、条目作废。
    #[test]
    fn a_todo_entry_for_a_different_file_instance_is_voided() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        // 第二把钥：消费的世界不能是空注册表（空表本身不清理）。
        let other = Identity::generate();
        let mut store = read_store(dir.path()).unwrap();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id_of(&other),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&other),
                comment: "second".to_string(),
                created_at: 2,
            },
        )
        .unwrap();
        write_key_file(dir.path(), &key_id_of(&other), other.to_pkcs8_pem().unwrap().as_bytes())
            .unwrap();
        registry::remove_entry(&mut store, &key_id).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store(dir.path(), &store).unwrap();
        }
        {
            let _guard = identity_store_write_lock();
            let store = read_store(dir.path()).unwrap();
            let markers = read_protected_markers(dir.path()).unwrap();
            let ops = read_pem_retired_ops(dir.path()).unwrap();
            let mut todo = KeyRetireTodo::new();
            todo.insert(
                key_id.clone(),
                KeyRetireTodoEntry {
                    op: "remove".to_string(),
                    file: RetireFileInstance {
                        inode: 1,
                        len: 2,
                        mtime_secs: 3,
                        mtime_nanos: 4,
                    },
                },
            );
            write_store_with_markers_and_retired_ops(dir.path(), &store, &markers, &ops, &todo)
                .unwrap();
        }
        // 盘上的文件是另一个实例（同路径，不同 inode/长度/时间——模拟
        // 重新导入写出的新文件）。
        let pending = process_retire_todo(dir.path());
        assert!(pending.is_empty(), "the voided entry is not reported as pending");
        assert!(
            key_file_path(dir.path(), &key_id).exists(),
            "a file the todo does not name must survive"
        );
        assert!(
            read_key_retire_todo(dir.path()).unwrap().is_empty(),
            "the mismatching entry is voided (removed from the registry)"
        );
    }

    /// codex r4 P2：注册表记账字段的读回严格校验（规范 keyId）——非规范
    /// 值是 corrupt（Err），扫描不得把它当「另一把钥」放行（修复 7 的
    /// keystore 侧）。
    #[test]
    fn non_canonical_retirement_evidence_is_corrupt_never_another_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let registry = registry_path(dir.path());
        let mut cfg: serde_json::Value = serde_json::json!({});
        registry::write_store_to_config(
            &mut cfg,
            &RegistryStore {
                keys: Vec::new(),
                default_key_id: None,
                bindings: serde_json::Map::new(),
                default_version: 1,
                binding_versions: serde_json::Map::new(),
            },
        );
        cfg["identity_pem_retired"] = serde_json::json!({ "v4:?": "remove" });
        std::fs::write(&registry, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
        let err = read_pem_retired_ops(dir.path()).unwrap_err();
        assert!(
            err.contains("not a canonical keyId"),
            "a non-canonical evidence key must be corruption, never 'another key': {err}"
        );
    }

    /// codex r5 P2（发现 3）的记账字段半边：identity_pem_retired 的操作名
    /// 同样只认 remove/replace——unknown、空串、大小写变体一律 corrupt，
    /// 绝不当成显式删除授权放行扫描。
    #[test]
    fn unrecognized_retirement_operation_names_are_corrupt_in_the_evidence_field() {
        let dir = tempfile::TempDir::new().unwrap();
        let registry = registry_path(dir.path());
        let mut cfg: serde_json::Value = serde_json::json!({});
        registry::write_store_to_config(
            &mut cfg,
            &RegistryStore {
                keys: Vec::new(),
                default_key_id: None,
                bindings: serde_json::Map::new(),
                default_version: 1,
                binding_versions: serde_json::Map::new(),
            },
        );
        for (label, op) in [
            ("unknown", "unknown"),
            ("empty string", ""),
            ("title-case", "Remove"),
            ("upper-case", "REMOVE"),
        ] {
            let canonical = key_id_of(&Identity::generate());
            cfg[PEM_RETIRED_KEY] = serde_json::json!({ canonical.clone(): op });
            std::fs::write(&registry, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
            let err = read_pem_retired_ops(dir.path()).unwrap_err();
            assert!(
                err.contains("unrecognized operation name"),
                "the {label} operation name must be corruption in the evidence field: {err}"
            );
        }
    }

    /// 操作名白名单在**表待办**字段的同一半边（规范 keyId + 坏操作名的
    /// 形态——keyId 检查不会先短路，白名单必须独立拦住它）。
    #[test]
    fn unrecognized_operation_names_are_corrupt_in_the_todo_field() {
        let dir = tempfile::TempDir::new().unwrap();
        let registry = registry_path(dir.path());
        let mut cfg: serde_json::Value = serde_json::json!({});
        registry::write_store_to_config(
            &mut cfg,
            &RegistryStore {
                keys: Vec::new(),
                default_key_id: None,
                bindings: serde_json::Map::new(),
                default_version: 1,
                binding_versions: serde_json::Map::new(),
            },
        );
        for (label, op) in [
            ("unknown", "unknown"),
            ("empty string", ""),
            ("title-case", "Remove"),
            ("upper-case", "REMOVE"),
        ] {
            let canonical = key_id_of(&Identity::generate());
            cfg[KEY_RETIRE_TODO_KEY] = serde_json::json!({
                canonical.clone(): {
                    "op": op,
                    "file": { "inode": 1, "len": 1, "mtime_secs": 0, "mtime_nanos": 0 }
                }
            });
            std::fs::write(&registry, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
            let err = read_key_retire_todo(dir.path()).unwrap_err();
            assert!(
                err.contains("unrecognized operation name"),
                "the {label} operation name must be corruption in the todo field: {err}"
            );
        }
    }

    /// codex r6 P2（发现 3）：实例时间的可表示范围与秒/纳秒符号一致性。
    /// 写入端只会产生 |nanos| < 1e9 且同号（秒为 0 时不约束）的值；解析端
    /// 必须把其它组合报成整表 corrupt，不能放行到消费阶段。
    #[test]
    fn out_of_range_or_sign_inconsistent_file_instances_are_corrupt() {
        let dir = tempfile::TempDir::new().unwrap();
        let registry = registry_path(dir.path());
        let mut cfg: serde_json::Value = serde_json::json!({});
        registry::write_store_to_config(
            &mut cfg,
            &RegistryStore {
                keys: Vec::new(),
                default_key_id: None,
                bindings: serde_json::Map::new(),
                default_version: 1,
                binding_versions: serde_json::Map::new(),
            },
        );
        let canonical = key_id_of(&Identity::generate());
        for (label, secs, nanos) in [
            ("nanos == 1e9", 0i64, 1_000_000_000i32),
            ("nanos == -1e9", 0, -1_000_000_000),
            ("positive secs, negative nanos", 5, -1),
            ("negative secs, positive nanos", -5, 1),
        ] {
            cfg[KEY_RETIRE_TODO_KEY] = serde_json::json!({
                canonical.clone(): {
                    "op": "remove",
                    "file": { "inode": 1, "len": 1, "mtime_secs": secs, "mtime_nanos": nanos }
                }
            });
            std::fs::write(&registry, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
            let err = read_key_retire_todo(dir.path()).unwrap_err();
            assert!(
                err.contains("corrupt") && (err.contains("mtime_nanos") || err.contains("signs")),
                "the {label} instance must be corruption: {err}"
            );
        }
        // 写入端真实产出的 epoch 前形态（秒/纳秒同为负）仍接受。
        cfg[KEY_RETIRE_TODO_KEY] = serde_json::json!({
            canonical.clone(): {
                "op": "remove",
                "file": { "inode": 1, "len": 1, "mtime_secs": -2, "mtime_nanos": -500_000_000 }
            }
        });
        std::fs::write(&registry, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(read_key_retire_todo(dir.path()).unwrap().len(), 1);
    }
}
