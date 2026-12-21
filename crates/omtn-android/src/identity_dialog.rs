use crate::identity::{KeyImportPlan, KeyProtectionPlan, KeyRemovePlan, ResetPlan, ResetPlanTarget};

// ─── dialog bodies (zh/en plain text, the confirm_dialog convention) ──────────

/// The unprotected-generate confirmation (`identity_unprotected_confirm`
/// precedent, contract b2b §3).
pub fn key_generate_dialog_message(fingerprint: &str, zh: bool) -> String {
    if zh {
        format!(
            "要生成一个新的连接密钥，并以明文（无口令保护）存储在本机吗？任何能读取本机存储的一方都可以使用它。\n\n新密钥指纹：{fingerprint}"
        )
    } else {
        format!(
            "Generate a new connection key and store it unprotected (plaintext) on this device? Anyone who can read this device's storage could use it.\n\nNew key fingerprint: {fingerprint}"
        )
    }
}

/// The import confirmation — always shows the imported key's fingerprint
/// plus the storage form it will take.
pub fn key_import_dialog_message(plan: &KeyImportPlan, zh: bool) -> String {
    let protection = if plan.passphrase.is_some() {
        if zh {
            "将以口令保护容器存储。"
        } else {
            "It will be stored as a passphrase-protected container."
        }
    } else if zh {
        "将以明文（无口令保护）存储在本机。"
    } else {
        "It will be stored unprotected (plaintext) on this device."
    };
    if zh {
        format!(
            "要将此私钥导入为一个新密钥吗？（不会覆盖现有密钥）\n\n指纹：{}\n{protection}",
            plan.fingerprint
        )
    } else {
        format!(
            "Import this private key as a NEW key? Existing keys are not overwritten.\n\nFingerprint: {}\n{protection}",
            plan.fingerprint
        )
    }
}

/// The remove confirmation (kind `identity-key-remove`): destruction is
/// irreversible; remote authorized_keys entries are NOT revoked
/// automatically (constraint 6 — the B2-c wizard improves the messaging).
pub fn key_remove_dialog_message(plan: &KeyRemovePlan, zh: bool) -> String {
    let comment = if plan.comment.is_empty() {
        if zh {
            "（无）"
        } else {
            "(none)"
        }
    } else {
        &plan.comment
    };
    if zh {
        format!(
            "要删除此连接密钥吗？密钥材料将被销毁且无法恢复，其已作出的授权全部失效；已安装在远端服务器上的授权记录不会自动撤销。\n\n指纹：{}\n备注：{comment}",
            plan.fingerprint
        )
    } else {
        format!(
            "Remove this connection key? The key material is destroyed irreversibly and everything it authorized stops working; authorizations already installed on remote servers are NOT revoked automatically.\n\nFingerprint: {}\nComment: {comment}",
            plan.fingerprint
        )
    }
}

/// The protection-strip confirmation (kind `identity-key-protection-off`).
pub fn key_protection_off_dialog_message(plan: &KeyProtectionPlan, zh: bool) -> String {
    if zh {
        format!(
            "要移除此密钥的口令保护吗？移除后私钥将以明文存储在本机，任何能读取本机存储的一方都可以使用它。\n\n指纹：{}",
            plan.fingerprint
        )
    } else {
        format!(
            "Remove this key's passphrase protection? The private key will be stored in plaintext on this device, usable by anyone who can read its storage.\n\nFingerprint: {}",
            plan.fingerprint
        )
    }
}

/// The reset dialog — the impact scope (裁决②): what is destroyed, and that
/// the replacement is stored unprotected.
pub fn reset_dialog_message(plan: &ResetPlan, zh: bool) -> String {
    let target_note = match &plan.target {
        ResetPlanTarget::LegacyPem => {
            if zh {
                "将重新生成 identity.pem。"
            } else {
                "A new identity.pem will be generated."
            }
        }
        ResetPlanTarget::DefaultKey { .. } => {
            if zh {
                "默认密钥将被替换为全新密钥（明文存储，可随后添加口令保护）。"
            } else {
                "The default key will be replaced with a fresh key (stored unprotected; passphrase protection can be added afterwards)."
            }
        }
    };
    if zh {
        format!(
            "要重置身份密钥吗？所有使用该密钥的已授权连接将全部失效。\n\n当前指纹：{}\n{target_note}",
            plan.current_fingerprint
        )
    } else {
        format!(
            "Reset the identity key? Every connection authorized by it stops working.\n\nCurrent fingerprint: {}\n{target_note}",
            plan.current_fingerprint
        )
    }
}
