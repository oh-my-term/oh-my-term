// B2-a (gitea#5) — 连接密钥注册表的页面侧纯函数推导。
//
// 契约：release/docs/contracts/connection-keys-b2a.md
//   §1.1 keyId = base64url_nopad(SHA256(ssh_wire_blob)[0..16])（仅索引，非身份）
//   §1.2 scope = base64url_nopad(SHA256(canonicalUrl(omts_base_url) + "\n" + accountStableId)[0..16])
//         （native validate_scope 钉死 22 字符；账号未确定时不派生）
//   §1.3 生效身份解析与 native effective_binding/effective_version 语义一致。
//
// 与 Rust 共享的固定向量钉在 __tests__/identity_key_id.test.js（Rust 侧
// identity_registry.rs 同钉 `RXm_ruZ0eTzRXKwi1AQEDw` = 0x01×32 的 wire blob）。
// 组装后经 window.__omtIdentityKeys 暴露（release Makefile assemble 序列）。

// 设备覆盖 UI 的发布开关（gitea#5 step 3）。随 bundle 固化的构建常量：
// 不从 URL / localStorage / user_prefs / 服务器配置读取。false 时仅隐藏
// 绑定与默认切换的操作入口——已有绑定的快照读取、错误恢复不受它控制；
// 安全边界始终是 native 的版本校验与强制确认。§5 验收完成后单独提交开启。
export const DEVICE_KEY_BINDING_UI_ENABLED = true;

// B2-b (gitea#5) — 移动端 key 管理入口（生成/导入/导出/多 key 管理）的
// 发布开关。与上面同一语义：随 bundle 固化的构建常量，不从 URL /
// localStorage / user_prefs / 服务器配置读取。false 时只隐藏移动端
// key 管理的操作入口——能力探测、native 的注册表校验与强制确认不受它
// 控制（安全边界始终在 native）。现有 DEVICE_KEY_BINDING_UI_ENABLED 已
// true：无本 flag 时新 APK 一上线移动管理入口即点亮，这是唯一关阀手段
// （契约 b2b §6）。2026-09-27 翻转（用户裁决）：§7 验收模拟器腿全绿
// （迁移矩阵/双 key 并发/换绑竞态/authorize 冒烟/Argon2id API29 29ms）
// + SAR 必改项已清；真机残腿（低配 ARM 计时、页面 OTA 回滚）随用户
// 手机 OTA 自然观测，iOS Keychain 专项并行验收中。
export const MOBILE_KEY_MGMT_UI_ENABLED = true;

// base64url（无 padding）：字节 → 字符串。与 native URL_SAFE_NO_PAD 一致。
export function base64urlNopadEncode(bytes) {
    let bin = '';
    for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
    return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

// §1.2 canonicalUrl：保留挂载路径（含路径大小写），去尾斜杠，小写 scheme/host
// （URL() 归一）；默认端口由 origin 归一。含 userinfo / query / fragment 的
// 基址直接拒绝——静默换 scope 比报错危险得多。
export function canonicalBaseUrl(raw) {
    const s = String(raw || '').trim();
    if (!s) throw new Error('identity scope: empty base URL');
    let u;
    try {
        u = new URL(s);
    } catch {
        throw new Error('identity scope: base URL is not a valid URL');
    }
    if (u.protocol !== 'http:' && u.protocol !== 'https:') {
        throw new Error('identity scope: base URL must be http(s)');
    }
    if (u.username || u.password) {
        throw new Error('identity scope: base URL must not carry credentials');
    }
    if (u.search || u.hash) {
        throw new Error('identity scope: base URL must not carry query or fragment');
    }
    return u.origin + u.pathname.replace(/\/+$/, '');
}

// 解析 OpenSSH 公钥行为 {wireBlob, pubkeyRaw, comment}。
// wireBlob = 整段 base64 字段（u32_be(alg_len)‖alg‖u32_be(32)‖raw）——keyId
// 与 SSH 指纹都按它算；pubkeyRaw = 中间 32 字节 Ed25519 裸钥。
// 严格性与 native（ssh_encoding）及 e2e.js 的既有解析一致：算法不符、截断、
// 长度错误、尾随 wire 数据都拒绝。注释（第 3 段起）允许且不影响 keyId。
export function parseSshIdentityPublicKey(publicKeySsh) {
    const parts = String(publicKeySsh || '').trim().split(/\s+/);
    if (!['ssh-ed25519', 'ecdsa-sha2-nistp384'].includes(parts[0]) || !parts[1]) {
        throw new Error('unsupported terminal public key');
    }
    let b64 = parts[1].replace(/\s+/g, '');
    const pad = b64.length % 4;
    if (pad === 2) b64 += '==';
    else if (pad === 3) b64 += '=';
    const bin = atob(b64);
    const wire = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) wire[i] = bin.charCodeAt(i);
    const view = new DataView(wire.buffer, wire.byteOffset, wire.byteLength);
    let off = 0;
    const readString = () => {
        if (off + 4 > wire.length) throw new Error('truncated OpenSSH key');
        const len = view.getUint32(off, false);
        off += 4;
        if (off + len > wire.length) throw new Error('truncated OpenSSH key');
        const bytes = wire.slice(off, off + len);
        off += len;
        return bytes;
    };
    const alg = new TextDecoder().decode(readString());
    if (alg !== parts[0]) {
        throw new Error(`identity public key algorithm mismatch: ${alg}`);
    }
    const algorithm = alg === 'ssh-ed25519' ? 1 : 2;
    if (algorithm === 2 && new TextDecoder().decode(readString()) !== 'nistp384') throw new Error('invalid P-384 curve');
    const raw = readString();
    if (algorithm === 1 ? raw.length !== 32 : raw.length !== 97 || raw[0] !== 4) {
        throw new Error('invalid terminal public key encoding');
    }
    if (off !== wire.length) {
        throw new Error('identity public key has trailing OpenSSH wire data');
    }
    return { wireBlob: wire, pubkeyRaw: raw, comment: parts.slice(2).join(' '), algorithm };
}

export function parseSshEd25519PublicKey(publicKeySsh) {
    const { algorithm, ...parsed } = parseSshIdentityPublicKey(publicKeySsh);
    if (algorithm !== 1) throw new Error('identity public key is not ssh-ed25519');
    return parsed;
}

// §1.1 keyId：SHA256(wireBlob) 前 16 字节的 base64url（无 padding，22 字符）。
export async function keyIdFromWireBlob(wireBlob) {
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', wireBlob));
    return base64urlNopadEncode(digest.slice(0, 16));
}

export async function keyIdFromPublicKeySsh(publicKeySsh) {
    return keyIdFromWireBlob(parseSshIdentityPublicKey(publicKeySsh).wireBlob);
}

// §1.2 scope：canonicalUrl + "\n" + 账号稳定 ID。账号未确定（null/空）必须
// 调用方先判定——这里兜底拒绝，绝不派生出一个“匿名 scope”。
export async function deriveScope(baseUrl, accountStableId) {
    if (accountStableId === null || accountStableId === undefined || accountStableId === '') {
        throw new Error('identity scope: no verified account context');
    }
    const canonical = canonicalBaseUrl(baseUrl);
    const material = new TextEncoder().encode(`${canonical}\n${accountStableId}`);
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', material));
    return base64urlNopadEncode(digest.slice(0, 16));
}

// §1.3 生效身份解析（identity_key_registry() 的 camelCase RegistryView）。
// 与 native 语义逐条对齐：
//   - 有显式绑定：keyId 与版本都取绑定自身（bindingVersion）。
//   - 无绑定（跟随默认）：effectiveVersion = max(defaultVersion,
//     deviceVersions[scope][deviceId] || 0)——deviceVersions 是 native 保留的
//     per-device 计数（解除绑定后仍存活），没有它 A→B→A 后清除设备的旧快照
//     会重新有效。默认 key 本身变化也递增 defaultVersion，覆盖与否都要失效。
//   - PureAuto（keys=[]）：keyId=null（派生值仅供显示，不冒充登记 ID）。
//   - defaultKeyId=null 且恰好一把登记 key：隐式默认（单 key 兼容态）。
export function resolveEffectiveIdentity(registry, scope, deviceId) {
    if (!registry) return null;
    const keys = Array.isArray(registry.keys) ? registry.keys : [];
    const binding = (registry.bindings && registry.bindings[scope] && registry.bindings[scope][deviceId]) || null;
    if (binding && binding.keyId) {
        const version = Number(binding.bindingVersion) || 0;
        return { keyId: binding.keyId, bindingVersion: version, effectiveVersion: version, source: 'binding' };
    }
    const defaultVersion = Number(registry.defaultVersion) || 0;
    const retained = Number(registry.deviceVersions && registry.deviceVersions[scope] && registry.deviceVersions[scope][deviceId]) || 0;
    const defaultKeyId = registry.defaultKeyId || (keys.length === 1 ? keys[0].keyId : null);
    return {
        keyId: keys.length ? defaultKeyId : null,
        bindingVersion: null,
        effectiveVersion: Math.max(defaultVersion, retained),
        source: defaultKeyId ? 'default' : 'auto',
    };
}

// 捕获校验：页面派生的 keyId 必须命中登记表里的同一 keyId，且登记项声明的
// 公钥派生出同一 keyId（截断冲突/错表即拒）。索引一致 ≠ 身份成立——完整
// 公钥比对仍由 native 在解锁/签名提交段做，这里只是把“拿错钥匙”挡在 IPC 前。
export async function verifyRegistryEntry(registry, keyId, publicKeySsh) {
    const entry = (registry && Array.isArray(registry.keys) ? registry.keys : [])
        .find((k) => k && k.keyId === keyId);
    if (!entry) return false;
    const derived = await keyIdFromPublicKeySsh(publicKeySsh);
    return derived === entry.keyId;
}
