use super::*;

#[derive(Debug, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// Registry already present (idempotent rerun / post-migration boot).
    AlreadyMigrated,
    /// No legacy pem and no registry — fresh install; nothing to do, the
    /// registry materializes lazily with the first key operation.
    NoLegacyFile,
    /// The legacy key was copied in and registered as the sole key
    /// (implicit default — single-key compatibility state).
    Migrated { key_id: String },
}

/// Migrate the legacy `identity.pem` into the keystore. Runs BEFORE any
/// auto-generation path; idempotent and interrupt-safe (the registry write
/// is last; a crash before it leaves the key file, which the rerun
/// re-copies byte-identically). The pem itself is COPIED, never moved or
/// deleted here — the migration session keeps it as the read-only rollback
/// anchor (contract §4.5); a LATER boot retires it
/// ([`retire_legacy_identity_pem`], issue #16 W5-09).
pub fn migrate_legacy_identity_pem(
    root: &Path,
    pem_path: &Path,
) -> Result<MigrationOutcome, String> {
    let _guard = identity_store_write_lock();
    if registry_path(root).exists() {
        // Corrupt-but-present must surface here, not at first use. codex r6
        // P1：共享结构与**全部三个**加性字段从同一份 JSON 读出并解析
        // （[`read_registry_snapshot`]）——此前这里漏了保护标记，导致保护
        // 字段形状损坏时启动仍报 AlreadyMigrated、随后的扫描还能删 PEM。
        let snapshot = read_registry_snapshot(root)?
            .ok_or_else(|| "identity registry vanished mid-read".to_string())?;
        let store = &snapshot.store;
        // codex P2 (contract §4.4): a registry entry whose key file is gone
        // is corruption — refuse HERE too (error, never a rebuild), instead
        // of reporting a healthy migration and failing at first load.
        for entry in &store.keys {
            if !key_file_path(root, &entry.key_id).exists() {
                return Err(format!(
                    "identity registry entry {} has no key file — corrupt state, refusing to rebuild",
                    entry.key_id
                ));
            }
        }
        return Ok(MigrationOutcome::AlreadyMigrated);
    }
    let pem = match std::fs::read_to_string(pem_path) {
        Ok(pem) => pem,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MigrationOutcome::NoLegacyFile)
        }
        Err(e) => return Err(format!("identity.pem unreadable: {e}")),
    };
    // Corrupt pem: report and keep the现状 — NEVER generate a replacement
    // identity (the file is every existing device authorization).
    let identity =
        Identity::from_pkcs8_pem(&pem).map_err(|e| format!("identity.pem corrupt: {e}"))?;
    let key_id = key_id_of(&identity);

    std::fs::create_dir_all(keys_dir(root))
        .map_err(|e| format!("identity_keys create failed: {e}"))?;
    // Byte-identical copy of the pem (the plaintext PKCS#8 form, contract
    // §1.1); tmp+rename so an interrupted copy never half-replaces a key.
    write_private_atomic(
        &key_file_path(root, &key_id),
        &format!(".{key_id}.tmp"),
        pem.as_bytes(),
    )?
    .into_plain("migrated key file")?;

    // codex r3-m P2: re-registering this keyId revokes an expired stale-pem
    // evidence before the registry write commits it. codex r4/r5 P2：撤销由
    // 注入层统一执行（登记即撤销，同一提交）——迁移写空表注册表，显式带上
    // 读到的记账与待办（正常为空；异常读取已在 read_store/报错路径拦截，
    // 缺表重建的世界里没有任何待办——这正是缺表保护要的结果）。
    let retired_ops = read_pem_retired_ops(root)?;
    let retire_todo = read_key_retire_todo(root)?;

    let mut store = read_store(root)?; // still empty: registry file absent
    registry::register_entry(
        &mut store,
        IdentityKeyEntry {
            key_id: key_id.clone(),
            path: None, // mobile: no external path concept (b2b §2)
            pubkey_ssh: pubkey_ssh_line(&identity),
            comment: "migrated".to_string(),
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        },
    )
    .map_err(|e| format!("identity registry rejected migrated entry: {e}"))?;
    registry::validate_invariants(&store)?;
    let markers = read_protected_markers(root)?;
    commit_registry_locked(root, &store, &markers, &retired_ops, &retire_todo)?
        .into_plain("identity registry")?;
    // Arm pem retirement: THIS session keeps the pem (the Migrated arm never
    // retires), a later session retires it once the marker is on disk. A
    // lost marker only delays retirement by one session — the boot scan
    // re-arms on its first sighting and keeps the pem (issue #16 W5-09).
    if let Err(e) = write_pending_marker(root) {
        tracing::warn!("identity: retire-pending marker write failed: {e}");
    }

    Ok(MigrationOutcome::Migrated { key_id })
}

// ─── legacy pem retirement (issue #16 W5-09) ─────────────────────────────────

#[derive(Debug, PartialEq, Eq)]
pub enum RetirementOutcome {
    /// The plaintext pem was deleted — the keystore holds a usable key.
    Removed,
    /// No pem there; nothing to retire.
    NoLegacyFile,
    /// The pem stays; the string says what the keystore has not proven yet.
    Kept(String),
}

/// Bookkeeping that separates "a migration session completed" from "the
/// registry merely exists" (the upgrade-with-existing-registry path): the
/// first session that sees the pem under a live registry writes this marker
/// and keeps the pem; a LATER session retires it (the rollback anchor,
/// contract b2b §4.5, survives one session). The migration arms it too, so
/// the normal cadence (migrate → next boot retires) is unchanged.
fn retire_pending_marker_path(root: &Path) -> PathBuf {
    root.join("identity_pem_retire_pending")
}

/// codex r4 P2：显式删除的 PEM 退役证据已改随注册表记账
/// （[`PEM_RETIRED_KEY`]），这个文件不再产生。本分支早期内测构建留下的
/// `identity_pem_stale` 是孤儿垃圾——新机制不读它（旧证据全部失效，安全
/// 方向：PEM 多留）；PEM 消失后的扫描顺手清掉（[`clear_marker`] 调用点）。
/// Filename literal is mirrored in the tests.
fn stale_pem_marker_path(root: &Path) -> PathBuf {
    root.join("identity_pem_stale")
}

fn write_pending_marker(root: &Path) -> Result<(), String> {
    write_private_atomic(
        &retire_pending_marker_path(root),
        "identity_pem_retire_pending.tmp",
        process_instance_hex().as_bytes(),
    )?
    .into_plain("retire-pending marker")
}

/// Read the pending marker's content, if any (`None` = no marker).
fn read_pending_marker(root: &Path) -> Option<String> {
    std::fs::read_to_string(retire_pending_marker_path(root))
        .ok()
        .map(|content| content.trim().to_string())
}

/// This process's random instance id (hex). The pending marker records WHO
/// armed it: a marker armed by THIS process (the migration or the first
/// boot-scan sighting) is not consumable inside this process — only one
/// inherited from an earlier session is (codex r3-m P2: the unlock-path
/// retirement in the same process must not consume a rollback anchor the
/// migration itself just wrote). Random per process, written through the
/// atomic 0600 path, so the distinction survives restarts and power cuts;
/// the old constant form (`"1"`, r2 builds) never matches and reads as
/// inherited.
fn process_instance_hex() -> String {
    #[cfg(test)]
    {
        let overridden = TEST_PROCESS_INSTANCE.with(|cell| cell.borrow().clone());
        if let Some(hex) = overridden {
            return hex;
        }
    }
    static INSTANCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            let mut raw = [0u8; 16];
            rand_core::OsRng.fill_bytes(&mut raw);
            omt_common::crypto::hex_lower(&raw)
        })
        .clone()
}

#[cfg(test)]
thread_local! {
    static TEST_PROCESS_INSTANCE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Pin the process instance id for THIS test thread (simulating a process
/// generation); `None` restores the random instance.
#[cfg(test)]
pub(crate) fn set_process_instance_for_test(hex: Option<&str>) {
    TEST_PROCESS_INSTANCE.with(|cell| *cell.borrow_mut() = hex.map(str::to_string));
}

fn clear_marker(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// The boot-scan entry: no passphrase is available at boot, so a protected
/// container can never be proven here — the pem is kept until a session
/// that can unlock it ([`retire_legacy_identity_pem_unlocked`]). The boot
/// hook calls this only when the migration ran in an EARLIER session, so
/// the migration session itself keeps the rollback anchor (contract b2b
/// §4.5).
pub fn retire_legacy_identity_pem(
    root: &Path,
    pem_path: &Path,
) -> Result<RetirementOutcome, String> {
    retire_legacy_identity_pem_with_passphrase(root, pem_path, None)
}

/// The unlock-path entry: `passphrase` just opened a key — the only context
/// in which a protected container can be verified to hold the pem's key
/// (issue #16 W5-09 codex r1: "structure looks fine" proves nothing about
/// the ciphertext). Best-effort by design: any doubt keeps the pem.
pub fn retire_legacy_identity_pem_unlocked(
    root: &Path,
    pem_path: &Path,
    passphrase: &str,
) -> Result<RetirementOutcome, String> {
    retire_legacy_identity_pem_with_passphrase(root, pem_path, Some(passphrase))
}

/// Delete the legacy plaintext `identity.pem` once the keystore demonstrably
/// holds the same key. While anything is in doubt the pem is kept: no
/// registry or an empty one (the pem IS the identity — legacy single-key
/// flow), a registry that fails its invariants, an entry without its key
/// file, a keyId the registry no longer knows (the explicit replacement
/// flows leave the registry-carried retirement evidence for that case —
/// codex r4), a keystore state whose directory syncs are not confirmed
/// (codex r4 P1/P2 — the pem and the old key file share one set of
/// confirmation conditions), a first sighting under a live registry (one
/// grace session), a locked container, an unlock that yields a different
/// key, or a key file that changed between verification and deletion.
fn retire_legacy_identity_pem_with_passphrase(
    root: &Path,
    pem_path: &Path,
    passphrase: Option<&str>,
) -> Result<RetirementOutcome, String> {
    let _guard = identity_store_write_lock();
    let pem = match std::fs::read_to_string(pem_path) {
        Ok(pem) => pem,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // codex r3-m P2: no pem → both marker files are orphans (the
            // pending marker can never be consumed again; the stale file is
            // legacy garbage since codex r4 — the evidence lives in the
            // registry now). Neither must linger until a rollback makes it
            // dangerous.
            clear_marker(&retire_pending_marker_path(root));
            clear_marker(&stale_pem_marker_path(root));
            return Ok(RetirementOutcome::NoLegacyFile);
        }
        Err(e) => return Err(format!("identity.pem unreadable: {e}")),
    };
    // codex r6 P1：普通退役、显式退役、解锁后扫描、启动扫描全部取这一份
    // 已解析的快照（共享 + 保护标记 + PEM 记账 + 表待办）。任一加性字段
    // 损坏 → 这里 Err，任何删除入口都走不到 unlink。
    let snapshot = match read_registry_snapshot(root)? {
        Some(snapshot) => snapshot,
        None => {
            return Ok(RetirementOutcome::Kept(
                "registry holds no key".to_string(),
            ))
        }
    };
    let store = &snapshot.store;
    if store.keys.is_empty() {
        return Ok(RetirementOutcome::Kept(
            "registry holds no key".to_string()
        ));
    }
    for entry in &store.keys {
        if !key_file_path(root, &entry.key_id).exists() {
            return Ok(RetirementOutcome::Kept(format!(
                "key file of {} is missing",
                entry.key_id
            )));
        }
    }
    let identity = Identity::from_pkcs8_pem(&pem)
        .map_err(|e| format!("identity.pem corrupt: {e}"))?;
    let key_id = key_id_of(&identity);

    // codex r1: an EXPLICIT replacement/removal left evidence naming the
    // destroyed keyId — that (and only that) authorizes retiring a pem whose
    // keyId the registry no longer knows.
    //
    // codex r4 P2：证据 = 注册表自带的退役记账（[read_pem_retired_ops]），
    // 与注册表同一次原子写提交。授权条件（全部必须成立）：
    // - 记账条目恰好命名本 pem 的 keyId（条目本身已过规范 keyId 校验，
    //   非规范值是 corrupt，见 read_pem_retired_ops——r3-n 的 `v4:?` 漏洞
    //   在机制上不可能）；
    // - 注册表确实不再登记该 keyId；
    // - 该 keyId 的 key 文件已不在盘上（NotFound 才算）。这区分「删除已
    //   提交」与「重新登记半途失败」（后者刚写过 key 文件——文件还在，
    //   不授权，PEM 保留；待办消费掉 key 文件后授权才成立）。
    //
    // 读取错误（含 corrupt 记账）直接 Err 传播——PEM 保留，绝不静默当作
    // 「没有证据」。旧版文件 `identity_pem_stale` 不再被读取（早期内测
    // 构建的孤儿垃圾；PEM 消失后顺手清掉）。
    let retired_ops = &snapshot.retired_ops;
    let stale_marker = stale_pem_marker_path(root);
    let key_file_gone = match std::fs::symlink_metadata(key_file_path(root, &key_id)) {
        // NotFound 才算「已不在」；其他读取错误是「不明」，不授权。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        _ => false,
    };
    let stale_delete = retired_ops.contains_key(&key_id)
        && !store.keys.iter().any(|e| e.key_id == key_id)
        && key_file_gone;
    if stale_delete {
        // codex r3-n P2 (R2)：删除前的统一确认（codex r4 P1/P2 扩展）——
        // 注册表文件在盘、结构有效、每个登记 key 的文件存在可读、注册表与
        // 密钥目录的目录项同步都已确认。任一项不明 → PEM 保留（这一轮的
        // 授权记账仍在，下一轮再试）。
        if let Err(reason) = confirm_keystore_state_confirmed(root, store) {
            return Ok(RetirementOutcome::Kept(format!(
                "the stale evidence is not applied while the keystore state is unconfirmed ({reason})"
            )));
        }
        std::fs::remove_file(pem_path)
            .map_err(|e| format!("identity.pem removal failed: {e}"))?;
        clear_marker(&stale_marker);
        clear_marker(&retire_pending_marker_path(root));
        return Ok(RetirementOutcome::Removed);
    }

    // The pem's key must still be registered AND the registered public key
    // must BE the pem's key. A keyId is a truncated digest (SHA-256, first
    // 16 bytes — crates/identity_registry.rs), so membership by keyId alone
    // cannot tell two full public keys with colliding prefixes apart (codex
    // r3-m P2): decode the entry's registered OpenSSH line and compare the
    // full 32 bytes with the pem's public key. Together with the container
    // branch below (decrypted key == pem key) this pins all THREE full
    // public keys — registered, pem, decrypted — to one value before any
    // deletion. It runs BEFORE validate_invariants so a truncated match with
    // a mismatching full key gets its explicit Kept reason instead of being
    // buried under the registry's structural error; the invariants gate
    // itself still stands in front of every deletion decision below.
    let entry = match store.keys.iter().find(|entry| entry.key_id == key_id) {
        Some(entry) => entry,
        None => {
            return Ok(RetirementOutcome::Kept(
                "the pem's keyId is not registered — the identity was replaced or the device rolled back; the boot scan never deletes on a missing entry".to_string(),
            ))
        }
    };
    let registered_pubkey = crate::identity_registry::entry_pubkey_raw(entry)
        .map_err(|e| format!("registered public key unparsable: {e}"))?;
    if registered_pubkey != identity.public_key_bytes() {
        return Ok(RetirementOutcome::Kept(
            "the registered public key does not match the pem's key — kept".to_string(),
        ));
    }
    registry::validate_invariants(store)
        .map_err(|e| format!("registry invariants failed: {e}"))?;

    // One grace session before the deletion (codex r1: the first-upgrade
    // boot over a pre-existing registry must keep the pem) — and codex r3-m:
    // a pending armed by THIS process is not consumable inside this process
    // (the migration wrote it; the unlock-path scan in the same process must
    // not consume the rollback anchor it just armed). Only a pending
    // inherited from an earlier session lets the deletion through.
    match read_pending_marker(root) {
        None => {
            write_pending_marker(root)
                .map_err(|e| format!("retire-pending marker write failed: {e}"))?;
            return Ok(RetirementOutcome::Kept(
                "first session seeing the legacy pem under a live registry — kept as the rollback anchor, retirement pending from the next session".to_string(),
            ));
        }
        Some(armed_by) if armed_by == process_instance_hex() => {
            return Ok(RetirementOutcome::Kept(
                "the pending marker was armed by this session — the rollback anchor survives this process; a later session retires the pem".to_string(),
            ));
        }
        Some(armed_by) if known_pending_generation(&armed_by) => {}
        Some(_) => {
            // codex r3-n：未知标记格式（空白、垃圾字符串）不按「继承」处理——
            // 重新布置，多留一个进程；只把 `1`（r2 前格式）与合法的历史代次
            // 当继承。
            write_pending_marker(root)
                .map_err(|e| format!("retire-pending marker rewrite failed: {e}"))?;
            return Ok(RetirementOutcome::Kept(
                "the pending marker had an unknown format — re-armed for a later session".to_string(),
            ));
        }
    }

    // Same-key proof. Plaintext: the key file parses to the pem's exact
    // public key (full 32-byte comparison, not just the keyId). Protected
    // container: only an ACTUAL unlock proves it — the decrypted public key
    // must equal the pem's byte-for-byte. Without a passphrase there is no
    // proof; the pem is kept until a session that can unlock the container.
    let key_path = key_file_path(root, &key_id);
    let bytes = std::fs::read(&key_path)
        .map_err(|e| format!("key file of {key_id} unreadable: {e}"))?;
    let marked_protected = snapshot
        .markers
        .get(&key_id)
        .copied()
        .unwrap_or(false);
    let holds = if crate::identity_container::is_container(&bytes) {
        let Some(passphrase) = passphrase else {
            return Ok(RetirementOutcome::Kept(
                "the key file is a protected container; without the passphrase the keystore cannot prove it holds the pem's key — kept until a session that can unlock it".to_string(),
            ));
        };
        if let Err(e) = crate::identity_container::validate_structure(&bytes) {
            return Ok(RetirementOutcome::Kept(format!(
                "container structure invalid ({e}) — kept"
            )));
        }
        let pubkey = identity.public_key_bytes();
        match crate::identity_container::decrypt(&bytes, passphrase, &key_id, &pubkey) {
            Ok(der) => match Identity::from_pkcs8_der(&der) {
                Ok(identity) if identity.public_key_bytes() == pubkey => true,
                Ok(_) => {
                    return Ok(RetirementOutcome::Kept(
                        "the container unlocked to a different key than the pem — kept"
                            .to_string(),
                    ))
                }
                Err(e) => {
                    return Ok(RetirementOutcome::Kept(format!(
                        "the decrypted container is not a PKCS#8 key ({e}) — kept"
                    )))
                }
            },
            Err(e) => {
                return Ok(RetirementOutcome::Kept(format!(
                    "the container did not unlock ({e}) — kept"
                )))
            }
        }
    } else {
        !marked_protected
            && std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| Identity::from_pkcs8_pem(text).ok())
                .is_some_and(|stored| stored.public_key_bytes() == identity.public_key_bytes())
    };
    if !holds {
        return Ok(RetirementOutcome::Kept(format!(
            "key file of {key_id} does not hold the pem's key"
        )));
    }

    // codex r1: re-read the key file under the write lock — the state the
    // deletion goes ahead against must still be the state that was verified.
    // Bytes only: mtimes/inodes legitimately change on restores; byte
    // identity is the property that matters here.
    let reread = std::fs::read(&key_path)
        .map_err(|e| format!("key file of {key_id} unreadable: {e}"))?;
    if reread != bytes {
        return Ok(RetirementOutcome::Kept(
            "the key file changed while it was being verified — kept".to_string(),
        ));
    }

    // codex r4 P1/P2：删除 PEM 与旧 key 清理共用同一套确认条件——注册表
    // 落盘确认（文件在盘 + 结构有效 + 每个登记 key 的文件存在可读）加目录
    // 同步确认。目录同步一直失败时（掉电回滚窗口未关）PEM 与旧 key 一样
    // 保留；故障消失后的下一次确认再清。
    if let Err(reason) = confirm_keystore_state_confirmed(root, store) {
        return Ok(RetirementOutcome::Kept(format!(
            "the pem stays while the keystore state is unconfirmed ({reason})"
        )));
    }
    std::fs::remove_file(pem_path).map_err(|e| format!("identity.pem removal failed: {e}"))?;
    // The pem is gone; both markers are dead bookkeeping now (best-effort;
    // the stale file itself is legacy garbage since codex r4).
    clear_marker(&stale_marker);
    clear_marker(&retire_pending_marker_path(root));
    Ok(RetirementOutcome::Removed)
}

/// A pending value this code understands as "armed by an earlier session":
/// the pre-r3-n constant `1`, or a process generation (32 hex chars).
/// Anything else is garbage and gets re-armed (codex r3-n).
fn known_pending_generation(armed_by: &str) -> bool {
    armed_by == "1" || (armed_by.len() == 32 && armed_by.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// codex r1 (issue #16 W5-09)：显式身份替换/删除（reset、导入替换、key
/// removal——全部经确认弹窗）为 boot 扫描留下「这把钥被销毁了」的证据，
/// 扫描凭它退役匹配的 pem，而不是从「注册表里没有这个 keyId」倒推意图。
///
/// codex r4 P2（替代 r3-n 的 `v<版本>:<keyId>` 文件标记）：证据不再写在
/// 独立文件里，而是作为加性字段随注册表**同一次原子写**提交
/// （[`PEM_RETIRED_KEY`]，mobile 专用，与 `identity_key_protected` 同一
/// 先例；共享 reader/writer 不认识这个字段，桌面端只读工具不受影响）。
/// 版本计数是可回滚的全局状态，`default_version > evidence_version` 证明
/// 不了「这一笔删除提交成功」（codex 实验：失败提交后恢复一份版本更高、
/// 不含该钥的合法快照，旧机制就删了 PEM）。注册表自带记账后，授权条件
/// 变成「注册表自己承诺过删除这把钥」——回滚到任何没有记账的快照都自动
/// 失去授权，不需要也无法靠计数器推断。
///
/// 记账的撤销（重新登记同一把钥）由注入层统一执行：每次注册表写入前，
/// 已登记 keyId 的记账条目被移除——「登记即撤销」，与注册表同一提交，
/// 不需要单独的撤销步骤（[write_store_with_markers_and_retired_ops]）。
///
/// `pem_path` 是旧版 `identity.pem` 的位置：只有它确实持有 `key_id` 时才
/// 记账（一笔没动 pem 的操作不产生 PEM 退役授权）。调用方持锁；函数只改
/// 内存 `ops`，落盘随调用方的注册表写入，二者不可漂移。
pub(crate) fn arm_pem_retirement(
    ops: &mut PemRetiredOps,
    pem_path: &Path,
    key_id: &str,
    op: &'static str,
) {
    let Ok(pem) = std::fs::read_to_string(pem_path) else {
        return;
    };
    let Ok(identity) = Identity::from_pkcs8_pem(&pem) else {
        return;
    };
    if key_id_of(&identity) == key_id {
        ops.insert(key_id.to_string(), op.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::{setup, write_pem};

    #[test]
    fn the_migration_session_keeps_the_pem_and_a_later_one_retires_it() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        let pem_bytes = std::fs::read(&pem).unwrap();

        // First session: the migration copies the key; the pem stays (the
        // rollback anchor, contract §4.5).
        assert!(matches!(
            migrate_legacy_identity_pem(dir.path(), &pem).unwrap(),
            MigrationOutcome::Migrated { .. }
        ));
        assert_eq!(std::fs::read(&pem).unwrap(), pem_bytes);

        // A later session: the keystore holds the key → the plaintext copy
        // goes. (codex r3-m: simulate the process generation — the pending
        // the migration armed belongs to the EARLIER session.)
        assert_eq!(
            migrate_legacy_identity_pem(dir.path(), &pem).unwrap(),
            MigrationOutcome::AlreadyMigrated
        );
        set_process_instance_for_test(Some("generation-later-1"));
        assert_eq!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Removed
        );
        assert!(!pem.exists());
        // The keystore copy is untouched …
        let store = read_store(dir.path()).unwrap();
        assert_eq!(store.keys.len(), 1);
        assert_eq!(
            std::fs::read(key_file_path(dir.path(), &store.keys[0].key_id)).unwrap(),
            pem_bytes
        );
        // … and is still the registered key.
        assert_eq!(store.keys[0].pubkey_ssh, pubkey_ssh_line(&id));
        // Idempotent.
        assert_eq!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::NoLegacyFile
        );
    }

    #[test]
    fn retirement_never_touches_the_pem_of_the_legacy_single_key_flow() {
        // No registry at all: the pem IS the identity.
        let (dir, pem) = setup();
        write_pem(&pem, &Identity::generate());
        assert_eq!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Kept("registry holds no key".to_string())
        );
        assert!(pem.exists());
    }

    #[test]
    fn retirement_keeps_the_pem_while_the_keystore_copy_is_not_usable() {
        let id = Identity::generate();
        let pem_text = id.to_pkcs8_pem().unwrap();
        let another = Identity::generate().to_pkcs8_pem().unwrap();
        for (damage, replacement) in [
            ("missing", None),
            ("truncated", Some(b"-----BEGIN".to_vec())),
            ("another key", Some(another.into_bytes())),
        ] {
            let (dir, pem) = setup();
            write_pem(&pem, &id);
            migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
            let key_file = key_file_path(dir.path(), &key_id_of(&id));
            match replacement {
                None => std::fs::remove_file(&key_file).unwrap(),
                Some(bytes) => std::fs::write(&key_file, bytes).unwrap(),
            }
            assert!(
                matches!(
                    retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
                    RetirementOutcome::Kept(_)
                ),
                "{damage}: the pem must be kept"
            );
            assert_eq!(std::fs::read_to_string(&pem).unwrap(), pem_text, "{damage}");
        }
    }

    /// codex r1: "well-formed container" is no longer the bar — only an
    /// actual unlock proves the keystore holds the pem's key. Structure
    /// damage keeps the pem even without a passphrase; ciphertext damage
    /// keeps it even WITH the right passphrase; a locked intact container
    /// keeps it (nothing to prove with); the proven unlock retires it.
    #[test]
    fn retirement_keeps_the_pem_until_the_container_actually_unlocks() {
        use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey as _};
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        let der = ed25519_dalek::SigningKey::from_pkcs8_pem(&id.to_pkcs8_pem().unwrap())
            .unwrap()
            .to_pkcs8_der()
            .unwrap();
        let container = seal_fast("passphrase", &key_id, der.as_bytes(), &id.public_key_bytes());
        write_key_file(dir.path(), &key_id, &container).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(
                dir.path(),
                &read_store(dir.path()).unwrap(),
                &mark_protected(&key_id),
            )
            .unwrap();
        }
        // The migration armed the pending for ITS process — scan as a later
        // session (codex r3-m).
        set_process_instance_for_test(Some("generation-later-1"));
        // A container with a damaged header is not a usable key: keep the
        // pem (structure damage, visible without the passphrase).
        let mut damaged = container.clone();
        damaged[4] = 2; // unsupported container version
        write_key_file(dir.path(), &key_id, &damaged).unwrap();
        assert!(matches!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Kept(_)
        ));
        assert!(pem.exists());
        // A container with a damaged CIPHERTEXT (intact header) is exactly
        // as unusable — the structure check cannot see it, the unlock can.
        let mut damaged = container.clone();
        let last = damaged.len() - 1;
        damaged[last] ^= 0x01;
        write_key_file(dir.path(), &key_id, &damaged).unwrap();
        assert!(matches!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Kept(_)
        ));
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "passphrase").unwrap(),
            RetirementOutcome::Kept(
                "the container did not unlock (passphrase_invalid) — kept".to_string()
            ),
            "with the passphrase the tag failure must surface, not pass"
        );
        assert!(pem.exists());
        // The intact one without a passphrase: locked is unproven → kept.
        write_key_file(dir.path(), &key_id, &container).unwrap();
        assert!(matches!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Kept(_)
        ));
        assert!(pem.exists());
        // …and the proven unlock retires it.
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "passphrase").unwrap(),
            RetirementOutcome::Removed
        );
        assert!(!pem.exists());
    }

    /// The boot hook retires the pem from the `AlreadyMigrated` arm only —
    /// the arm a LATER session takes. The `Migrated` arm (the session that
    /// copied the key) must not, so the first session keeps the rollback
    /// anchor.
    #[test]
    fn boot_hook_retires_the_pem_only_after_the_migration_session() {
        let source = include_str!("../lib.rs");
        let hook = source
            .split("match crate::identity_keystore::migrate_legacy_identity_pem(")
            .nth(1)
            .and_then(|tail| tail.split("// B2-b step 6:").next())
            .expect("the boot hook should call the migration");
        let migration_session = hook
            .split("MigrationOutcome::Migrated { key_id }) =>")
            .nth(1)
            .and_then(|arm| arm.split("MigrationOutcome::AlreadyMigrated").next())
            .expect("the Migrated arm should come first");
        let later_session = hook
            .split("MigrationOutcome::AlreadyMigrated) =>")
            .nth(1)
            .and_then(|arm| arm.split("Ok(_) => {}").next())
            .expect("the AlreadyMigrated arm should be there");
        assert!(
            !migration_session.contains("retire_legacy_identity_pem("),
            "the migration session must not retire the pem:\n{migration_session}"
        );
        assert!(
            later_session.contains("retire_legacy_identity_pem("),
            "a later session must retire the pem:\n{later_session}"
        );
    }

    // ─── codex r1（issue #16 W5-09 修复批）───────────────────────────────────

    /// A fast (in-window but cheap) seal for retirement tests — the fixed
    /// salt/nonce/params keep every byte deterministic.
    fn seal_fast(passphrase: &str, key_id: &str, der: &[u8], pubkey: &[u8]) -> Vec<u8> {
        crate::identity_container::encrypt_with(
            passphrase,
            der,
            key_id,
            pubkey,
            [0x0a; crate::identity_container::SALT_LEN],
            [0x42; crate::identity_container::NONCE_LEN],
            crate::identity_container::ContainerParams {
                m_kib: crate::identity_container::MIN_M_KIB,
                t: 1,
                p: 1,
            },
        )
        .expect("seal fast container")
    }

    fn mark_protected(key_id: &str) -> ProtectedMarkers {
        let mut markers = ProtectedMarkers::new();
        markers.insert(key_id.to_string(), true);
        markers
    }

    /// A container whose CIPHERTEXT is damaged (header intact) is not a
    /// proven-usable key: the pem stays. The reviewer's own experiment kept
    /// the header and flipped the last byte.
    #[test]
    fn retirement_keeps_the_pem_when_the_containers_cipher_is_damaged() {
        use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey as _};
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        // The migration armed the pending for ITS process — scan as a later
        // session (codex r3-m).
        set_process_instance_for_test(Some("generation-later-1"));
        let key_id = key_id_of(&id);
        let der = ed25519_dalek::SigningKey::from_pkcs8_pem(&id.to_pkcs8_pem().unwrap())
            .unwrap()
            .to_pkcs8_der()
            .unwrap();
        let container = seal_fast("passphrase", &key_id, der.as_bytes(), &id.public_key_bytes());
        let mut damaged = container.clone();
        let last = damaged.len() - 1;
        damaged[last] ^= 0x01;
        write_key_file(dir.path(), &key_id, &damaged).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(
                dir.path(),
                &read_store(dir.path()).unwrap(),
                &mark_protected(&key_id),
            )
            .unwrap();
        }
        assert!(
            matches!(
                retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
                RetirementOutcome::Kept(_)
            ),
            "a ciphertext-damaged container must not prove the keystore: the pem stays"
        );
        assert!(pem.exists());
    }

    /// Without the passphrase a protected container cannot be proven — the
    /// boot scan has none, so the pem stays (kept until a session that can
    /// actually unlock the container).
    #[test]
    fn retirement_keeps_the_pem_while_the_container_is_locked() {
        use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey as _};
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        // Scan as a later session (codex r3-m).
        set_process_instance_for_test(Some("generation-later-1"));
        let key_id = key_id_of(&id);
        let der = ed25519_dalek::SigningKey::from_pkcs8_pem(&id.to_pkcs8_pem().unwrap())
            .unwrap()
            .to_pkcs8_der()
            .unwrap();
        let container = seal_fast("passphrase", &key_id, der.as_bytes(), &id.public_key_bytes());
        write_key_file(dir.path(), &key_id, &container).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(
                dir.path(),
                &read_store(dir.path()).unwrap(),
                &mark_protected(&key_id),
            )
            .unwrap();
        }
        assert!(
            matches!(
                retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
                RetirementOutcome::Kept(_)
            ),
            "a locked container cannot prove the keystore holds the key"
        );
        assert!(pem.exists());
    }

    /// A pem whose keyId is no longer registered is NEVER deleted by the
    /// boot scan: a missing entry cannot tell "user replaced the identity"
    /// from "registry damage / rollback". The explicit replace/remove flows
    /// must leave distinguishable evidence instead (codex r1).
    #[test]
    fn retirement_keeps_a_pem_whose_key_is_no_longer_registered() {
        let (dir, pem) = setup();
        write_pem(&pem, &Identity::generate());
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        // Rebuild the registry so it no longer knows the pem's key — the
        // state the old code read as "replaced → stale copy → delete".
        let fresh = Identity::generate();
        let mut store = read_store(dir.path()).unwrap();
        store.keys.clear();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id_of(&fresh),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&fresh),
                comment: "fresh".to_string(),
                created_at: 2,
            },
        )
        .unwrap();
        write_key_file(
            dir.path(),
            &key_id_of(&fresh),
            fresh.to_pkcs8_pem().unwrap().as_bytes(),
        )
        .unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store(dir.path(), &store).unwrap();
        }
        assert!(
            matches!(
                retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
                RetirementOutcome::Kept(_)
            ),
            "a missing registry entry must not authorize deleting the pem"
        );
        assert!(pem.exists());
    }

    /// An upgrade user whose registry predates the build meets the pem
    /// without proof that a migration session ever ran here: the FIRST boot
    /// keeps the pem (the rollback anchor) and retirement happens from the
    /// NEXT boot on, with the key verified (codex r1: the first-upgrade boot
    /// must not delete).
    #[test]
    fn an_upgrade_pem_meeting_an_existing_registry_gets_one_grace_session() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        // A registry that predates this build: key registered, key file in
        // place — but nothing records a completed migration session.
        std::fs::create_dir_all(keys_dir(dir.path())).unwrap();
        std::fs::write(
            key_file_path(dir.path(), &key_id_of(&id)),
            std::fs::read(&pem).unwrap(),
        )
        .unwrap();
        let mut store = read_store(dir.path()).unwrap();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id_of(&id),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&id),
                comment: "migrated".to_string(),
                created_at: 1,
            },
        )
        .unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store(dir.path(), &store).unwrap();
        }
        // First boot: keep (one grace session).
        assert!(
            matches!(
                retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
                RetirementOutcome::Kept(_)
            ),
            "the first boot over a pre-existing registry must keep the pem"
        );
        assert!(pem.exists());
        // Next boot: the plaintext key file is verified → the pem goes.
        set_process_instance_for_test(Some("generation-later-2"));
        assert_eq!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Removed
        );
        assert!(!pem.exists());
    }

    /// The deletion decision must re-read the key file under the lock and
    /// require byte equality with the verified bytes (codex r1: a swap
    /// between verification and deletion keeps the pem). Structural pin —
    /// the window itself is not injectable from a test.
    #[test]
    fn retirement_rechecks_the_key_file_bytes_before_removing_the_pem() {
        let source = include_str!("legacy.rs");
        // Bound to the retirement section: the scan must not leak into the
        // tests module below.
        let section = source
            .split("fn retire_legacy_identity_pem_with_passphrase(")
            .nth(1)
            .and_then(|tail| tail.split("fn known_pending_generation(").next())
            .expect("the retirement section should be present");
        // The key file is read a second time (the reread is its own call),
        // the drift maps to Kept, and both happen before the final removal.
        assert!(
            section.matches("std::fs::read(&key_path)").count() >= 2,
            "the key file must be read a second time before removal:\n{section}"
        );
        assert!(
            section.contains("changed while it was being verified"),
            "a drift between the two reads must keep the pem"
        );
        let recheck_pos = section.rfind("the key file changed while").expect("drift reason");
        let remove_pos = section.rfind("remove_file(pem_path)").expect("the removal is there");
        assert!(
            recheck_pos < remove_pos,
            "the byte-equality recheck must happen before remove_file"
        );
    }

    /// The stale-pem marker an explicit replacement leaves: the boot scan
    /// retires the pem from THAT evidence. The marker only fires while the
    /// key really is gone from the registry — a key that came back is
    /// governed by the normal rules again.
    #[test]
    fn the_boot_scan_retires_a_pem_marked_stale_by_an_explicit_replacement() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        // What the approved reset/remove commits: the registry no longer
        // knows the key (replaced by a fresh one) + the registry-carried
        // retirement evidence naming the destroyed keyId (codex r4 P2). The
        // old key file is already gone (the finalize half ran) — the pem
        // itself is untouched in that session.
        let fresh = Identity::generate();
        let mut store = read_store(dir.path()).unwrap();
        store.keys.clear();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id_of(&fresh),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&fresh),
                comment: "fresh".to_string(),
                created_at: 2,
            },
        )
        .unwrap();
        write_key_file(
            dir.path(),
            &key_id_of(&fresh),
            fresh.to_pkcs8_pem().unwrap().as_bytes(),
        )
        .unwrap();
        // The committed replacement advances the registry version (the real
        // flow bumps on replace/remove of an effective default).
        registry::bump_default_version(&mut store);
        // The finalize half already removed the old key file (confirmed
        // syncs) — the scan's evidence authorization additionally requires
        // the key file to be gone (codex r4 P2).
        std::fs::remove_file(key_file_path(dir.path(), &key_id_of(&id))).unwrap();
        let mut ops = PemRetiredOps::new();
        ops.insert(key_id_of(&id), "replace".to_string());
        {
            let _guard = identity_store_write_lock();
            let markers = read_protected_markers(dir.path()).unwrap();
            write_store_with_markers_and_retired_ops(
                dir.path(),
                &store,
                &markers,
                &ops,
                &KeyRetireTodo::new(),
            )
            .unwrap();
        }
        // The evidence must survive its own commit (same atomic write).
        assert_eq!(
            read_pem_retired_ops(dir.path()).unwrap().get(&key_id_of(&id)),
            Some(&"replace".to_string()),
            "the evidence is part of the committed registry"
        );
        assert_eq!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Removed,
            "the committed retirement evidence retires the pem at the next scan"
        );
        assert!(!pem.exists());
        // The replacement world is intact.
        assert_eq!(read_store(dir.path()).unwrap().keys.len(), 1);
    }

    /// codex r3-n P2 (R2)：损坏的注册表不得走到 stale 删除——评审构造：B 的
    /// key 文件与 stale(A) 完好，只让默认项失效（恢复快照的半份状态）。删除
    /// 前的统一校验必须拦截，PEM 保留。
    #[test]
    fn a_corrupt_registry_never_reaches_the_stale_deletion() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        // 已提交的替换世界：fresh 单钥、版本推进、退役记账已随注册表提交、
        // 旧 key 文件已被 finalize 清掉。
        let fresh = Identity::generate();
        let mut store = read_store(dir.path()).unwrap();
        store.keys.clear();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id_of(&fresh),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&fresh),
                comment: "fresh".to_string(),
                created_at: 2,
            },
        )
        .unwrap();
        write_key_file(dir.path(), &key_id_of(&fresh), fresh.to_pkcs8_pem().unwrap().as_bytes())
            .unwrap();
        registry::bump_default_version(&mut store);
        std::fs::remove_file(key_file_path(dir.path(), &key_id_of(&id))).unwrap();
        let mut ops = PemRetiredOps::new();
        ops.insert(key_id_of(&id), "replace".to_string());
        {
            let _guard = identity_store_write_lock();
            let markers = read_protected_markers(dir.path()).unwrap();
            write_store_with_markers_and_retired_ops(
                dir.path(),
                &store,
                &markers,
                &ops,
                &KeyRetireTodo::new(),
            )
            .unwrap();
        }
        // 只让默认项失效：default 指向未登记的幽灵 key。
        let registry = registry_path(dir.path());
        let mut cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&registry).unwrap()).unwrap();
        cfg["identity_default_key_id"] =
            serde_json::Value::String("ghost-not-registered".to_string());
        std::fs::write(&registry, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();

        let outcome = retire_legacy_identity_pem(dir.path(), &pem).unwrap();
        assert!(
            matches!(&outcome, RetirementOutcome::Kept(why) if why.contains("invariants failed")),
            "a corrupt registry must not reach the stale deletion: {outcome:?}"
        );
        assert!(pem.exists(), "the rollback anchor stays while the registry is corrupt");
    }

    /// codex r4 P2（修复 5 三组对照之一/之二）：一笔确实失败的删除提交，仅凭
    /// 恢复一份先前保存的合法注册表（等版本或版本更高、都不含该 key）就足以
    /// 让旧机制删 PEM——新机制里失败提交不产生任何记账，快照里也没有，扫描
    /// 无授权。
    #[test]
    fn a_failed_commit_leaves_no_evidence_and_backups_never_fire() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let registry = registry_path(dir.path());
        let v0 = read_store(dir.path()).unwrap().default_version;

        // codex 的反例前置：一份先前真实保存的「不含 A」合法快照。等版本一份
        // （v0），较高版本一份（v0 + 2，比如快照取自别的已有 bump 的历史）。
        let fresh = Identity::generate();
        let mut backup = read_store(dir.path()).unwrap();
        backup.keys.clear();
        registry::register_entry(
            &mut backup,
            IdentityKeyEntry {
                key_id: key_id_of(&fresh),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&fresh),
                comment: "snapshot".to_string(),
                created_at: 3,
            },
        )
        .unwrap();
        write_key_file(dir.path(), &key_id_of(&fresh), fresh.to_pkcs8_pem().unwrap().as_bytes())
            .unwrap();
        let mut serialize = |version: u64| {
            backup.default_version = version;
            let mut cfg = serde_json::Map::<String, serde_json::Value>::new().into();
            registry::write_store_to_config(&mut cfg, &backup);
            serde_json::to_vec_pretty(&cfg).unwrap()
        };
        let equal_version_backup = serialize(v0);
        let higher_version_backup = serialize(v0 + 2);
        backup.default_version = v0;

        // 失败的显式删除：arm 发生（内存），注册表提交失败（真实 tmp 写故障）
        // ——磁盘上既没有删除后的注册表，也没有任何记账。A 仍登记、A 的
        // key 文件与 PEM 都在。
        let k_id = key_id_of(&id);
        fault_tmp_open_for_test(&registry);
        let mut ops = PemRetiredOps::new();
        arm_pem_retirement(&mut ops, &pem, &k_id, "remove");
        {
            let _guard = identity_store_write_lock();
            let markers = read_protected_markers(dir.path()).unwrap();
            let err = write_store_with_markers_and_retired_ops(
                dir.path(),
                &backup,
                &markers,
                &ops,
                &KeyRetireTodo::new(),
            );
            fault_clear_path_for_test(&registry);
            assert!(err.is_err(), "precondition: the commit must fail");
        }
        // 失败后的世界：注册表原样（A 在）、无记账。
        assert!(read_store(dir.path()).unwrap().keys.iter().any(|k| k.key_id == k_id));
        assert!(read_pem_retired_ops(dir.path()).unwrap().is_empty());

        for (what, snapshot) in [
            ("equal version", &equal_version_backup),
            ("higher version", &higher_version_backup),
        ] {
            // 恢复先前保存的快照（注册表不含 A——真快照连记账一起不含）。
            std::fs::write(&registry, snapshot).unwrap();
            assert!(read_pem_retired_ops(dir.path()).unwrap().is_empty());
            // 扫描：A 不在注册表，但注册表从未承诺删除它 → 无授权。
            let outcome = retire_legacy_identity_pem(dir.path(), &pem).unwrap();
            assert!(
                matches!(outcome, RetirementOutcome::Kept(_)),
                "a {what} backup without the evidence must not authorize the pem deletion: {outcome:?}"
            );
            assert!(pem.exists(), "the pem stays ({what} backup)");
        }
    }

    /// codex r3-n：pending 标记的未知格式（垃圾字符串）不按「继承」处理
    /// ——重新布置，多留一个进程。
    #[test]
    fn a_pending_marker_of_unknown_format_is_rearmed() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let pending = dir.path().join("identity_pem_retire_pending");
        std::fs::write(&pending, "garbage-not-a-generation").unwrap();
        set_process_instance_for_test(Some("gen-rearm-check"));
        let outcome = retire_legacy_identity_pem(dir.path(), &pem).unwrap();
        assert!(
            matches!(&outcome, RetirementOutcome::Kept(why) if why.contains("unknown format")),
            "garbage pending must be re-armed, not treated as inherited: {outcome:?}"
        );
        assert!(pem.exists());
        // 重新布置：内容变成当前进程代次。
        assert_eq!(
            std::fs::read_to_string(&pending).unwrap().trim(),
            process_instance_hex()
        );
        set_process_instance_for_test(None);
    }

    /// codex r3-m：登记项的完整公钥必须与 PEM 一致——keyId 只是 16 字节截
    /// 短摘要，同前缀碰撞的两把完整公钥不能靠 keyId 成员资格区分。登记行、
    /// PEM、容器解出三份完整公钥在删除前钉成同一个值。
    #[test]
    fn retirement_keeps_the_pem_when_the_registered_public_key_differs() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        // 同一个 keyId 字段，登记的公钥行换成另一把钥：截短 keyId 成员资格
        // 仍然命中，完整公钥不一致。
        let other = Identity::generate();
        let mut store = read_store(dir.path()).unwrap();
        store.keys[0].pubkey_ssh = pubkey_ssh_line(&other);
        {
            let _guard = identity_store_write_lock();
            write_store(dir.path(), &store).unwrap();
        }
        assert_eq!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Kept(
                "the registered public key does not match the pem's key — kept".to_string()
            ),
            "a truncated-keyId match must not authorize deleting the pem"
        );
        assert!(pem.exists());
    }

    /// Control for the marker above: the marker only fires for a key that is
    /// GONE from the registry. When the same keyId is registered again
    /// (re-import), the pem is governed by the normal rules — a LOCKED key
    /// keeps the pem even though the stale marker names it, and the proven
    /// unlock retires it through the normal path.
    #[test]
    fn a_stale_pem_marker_never_fires_for_a_key_that_came_back() {
        use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey as _};
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        // The key came back as a protected container: normal rules cannot
        // prove it at boot.
        let der = ed25519_dalek::SigningKey::from_pkcs8_pem(&id.to_pkcs8_pem().unwrap())
            .unwrap()
            .to_pkcs8_der()
            .unwrap();
        let container = seal_fast("passphrase", &key_id, der.as_bytes(), &id.public_key_bytes());
        write_key_file(dir.path(), &key_id, &container).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(
                dir.path(),
                &read_store(dir.path()).unwrap(),
                &mark_protected(&key_id),
            )
            .unwrap();
        }
        // Scan as a later session (codex r3-m).
        set_process_instance_for_test(Some("generation-later-1"));
        // The world of an explicit replacement, EXCEPT the key came back.
        std::fs::write(dir.path().join("identity_pem_stale"), &key_id).unwrap();
        assert!(
            matches!(
                retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
                RetirementOutcome::Kept(_)
            ),
            "a stale marker must not fire while the key is registered again"
        );
        assert!(pem.exists());
        // The normal, proof-based path still retires it.
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "passphrase").unwrap(),
            RetirementOutcome::Removed
        );
        assert!(!pem.exists());
    }

    /// The three proofs together — registered keyId, an actual unlock whose
    /// decrypted public key equals the pem's byte-for-byte, and a stable
    /// re-read — and ONLY identity.pem goes; the key file and the registry
    /// are untouched, the pending marker is cleaned up.
    #[test]
    fn retirement_removes_only_the_pem_when_all_three_proofs_hold() {
        use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey as _};
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = key_id_of(&id);
        let der = ed25519_dalek::SigningKey::from_pkcs8_pem(&id.to_pkcs8_pem().unwrap())
            .unwrap()
            .to_pkcs8_der()
            .unwrap();
        let container = seal_fast("passphrase", &key_id, der.as_bytes(), &id.public_key_bytes());
        let pem_bytes = std::fs::read(&pem).unwrap();
        // The migration armed the pending for ITS process — unlock-scan as a
        // later session (codex r3-m).
        set_process_instance_for_test(Some("generation-later-1"));
        write_key_file(dir.path(), &key_id, &container).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(
                dir.path(),
                &read_store(dir.path()).unwrap(),
                &mark_protected(&key_id),
            )
            .unwrap();
        }
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "passphrase").unwrap(),
            RetirementOutcome::Removed
        );
        assert!(!pem.exists());
        // Only the pem: the key file and the registry are intact …
        assert_eq!(
            std::fs::read(key_file_path(dir.path(), &key_id)).unwrap(),
            container
        );
        let store = read_store(dir.path()).unwrap();
        assert_eq!(store.keys.len(), 1);
        assert_eq!(store.keys[0].key_id, key_id);
        // … and the pending marker is gone with its subject.
        assert!(!dir.path().join("identity_pem_retire_pending").exists());
        // Idempotent: the next boot finds nothing to retire.
        assert_eq!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::NoLegacyFile
        );
        let _ = pem_bytes;
    }

    /// The container unlocks but to a DIFFERENT key than the pem: kept
    /// (codex r1 — the decrypted public key must match the pem's
    /// byte-for-byte, not just the keyId the container names).
    #[test]
    fn retirement_keeps_the_pem_when_the_container_unlocks_to_something_else() {
        use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey as _};
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        // Scan as a later session (codex r3-m).
        set_process_instance_for_test(Some("generation-later-5"));
        let key_id = key_id_of(&id);
        // Sealed with the pem's keyId AND the pem's public key as AAD, but
        // the plaintext is another key's DER — the unlock succeeds, the key
        // inside is not the pem's.
        let other = Identity::generate();
        let other_der = ed25519_dalek::SigningKey::from_pkcs8_pem(&other.to_pkcs8_pem().unwrap())
            .unwrap()
            .to_pkcs8_der()
            .unwrap();
        let container = seal_fast(
            "passphrase",
            &key_id,
            other_der.as_bytes(),
            &id.public_key_bytes(),
        );
        write_key_file(dir.path(), &key_id, &container).unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(
                dir.path(),
                &read_store(dir.path()).unwrap(),
                &mark_protected(&key_id),
            )
            .unwrap();
        }
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "passphrase").unwrap(),
            RetirementOutcome::Kept(
                "the container unlocked to a different key than the pem — kept".to_string()
            )
        );
        assert!(pem.exists());
    }

    // ─── codex r3-m：同一次启动内的解锁不得消费本次新建的待办 ─────────────────

    /// 首迁移会话：迁移刚写下 pending（本进程代次），同一进程里的解锁扫描
    /// （明文验证本可以通过）不得删 PEM；下一次启动才退役。
    #[test]
    fn the_migration_session_unlock_does_not_consume_its_own_pending() {
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        assert!(matches!(
            migrate_legacy_identity_pem(dir.path(), &pem).unwrap(),
            MigrationOutcome::Migrated { .. }
        ));
        // 同进程解锁扫描：明文 key 完全可验证，但 pending 是本进程写的。
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "unused-for-plaintext").unwrap(),
            RetirementOutcome::Kept(
                "the pending marker was armed by this session — the rollback anchor survives this process; a later session retires the pem".to_string()
            ),
            "the same process must not consume the anchor it just armed"
        );
        assert!(pem.exists());
        // 下一次启动：继承的待办 + 验证通过 → 退役。
        set_process_instance_for_test(Some("generation-later-3"));
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "unused-for-plaintext").unwrap(),
            RetirementOutcome::Removed
        );
        assert!(!pem.exists());
    }

    /// 首次升级会话（已有注册表）：boot 扫描刚 arm 的 pending 也不在本进程
    /// 消费——受保护容器即使用正确口令解锁成功，同进程也不删；下次启动的
    /// 同口令解锁才退役。
    #[test]
    fn the_first_upgrade_boot_unlock_does_not_consume_its_own_pending() {
        use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey as _};
        let (dir, pem) = setup();
        let id = Identity::generate();
        write_pem(&pem, &id);
        let key_id = key_id_of(&id);
        let der = ed25519_dalek::SigningKey::from_pkcs8_pem(&id.to_pkcs8_pem().unwrap())
            .unwrap()
            .to_pkcs8_der()
            .unwrap();
        let container = seal_fast("passphrase", &key_id, der.as_bytes(), &id.public_key_bytes());
        // 一个先于本构建就存在的注册表（无 pending）；key 文件是受保护容器。
        std::fs::create_dir_all(keys_dir(dir.path())).unwrap();
        write_key_file(dir.path(), &key_id, &container).unwrap();
        let mut store = read_store(dir.path()).unwrap();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id.clone(),
                path: None,
                pubkey_ssh: pubkey_ssh_line(&id),
                comment: "migrated".to_string(),
                created_at: 1,
            },
        )
        .unwrap();
        {
            let _guard = identity_store_write_lock();
            write_store_with_markers(dir.path(), &store, &mark_protected(&key_id)).unwrap();
        }
        // boot 扫描：首次见诊 → arm（本进程）→ Kept。
        assert_eq!(
            retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            RetirementOutcome::Kept(
                "first session seeing the legacy pem under a live registry — kept as the rollback anchor, retirement pending from the next session".to_string()
            )
        );
        // 同进程解锁（口令正确、验证本可以通过）→ 不得消费。
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "passphrase").unwrap(),
            RetirementOutcome::Kept(
                "the pending marker was armed by this session — the rollback anchor survives this process; a later session retires the pem".to_string()
            ),
            "the same process must not consume the anchor it just armed"
        );
        assert!(pem.exists());
        // 下一次启动：继承的待办 + 正确口令解锁 → 退役。
        set_process_instance_for_test(Some("generation-later-4"));
        assert_eq!(
            retire_legacy_identity_pem_unlocked(dir.path(), &pem, "passphrase").unwrap(),
            RetirementOutcome::Removed
        );
        assert!(!pem.exists());
    }

}
