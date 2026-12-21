// Single-source registry of user-facing error codes (2026-09-17 product
// requirement): every code a user can see resolves here to a one-line
// summary and concrete advice, bilingual. The Help page renders its
// troubleshooting section FROM this array, and omts handlers emit the same
// code strings (crates/omts/src/error_codes.rs keeps the mirror constants;
// release-repo contract tests assert producers ⊆ registry).
//
// Rules (codex-reviewed design):
//   - a code is a stable ERROR SCENARIO, not an internal cause: login
//     failure intentionally merges wrong-password/unknown-account/locked
//     into one code, matching the server's merged response
//   - published codes are never recycled or redefined; entries may gain
//     producers later (registry entry without a producer is fine — the
//     reverse is not)
//   - codes unknown to this registry (newer omts vs older omta) still
//     DISPLAY with a generic summary + refresh advice; see resolveError
//
// Code format: OMT-<CAT><NNN> — CAT is one letter:
//   C connect/session, A auth/account, D device, F files, G agent,
//   U update/OTA, S storage, N network, X internal/unexpected
// and NNN is a zero-padded sequence unique within the category.

// `name` mirrors the producer-side constant name in
// crates/omts/src/error_codes.rs, so both ends anchor the same scenario to
// the same code (batch 2 wiring resolves codes BY NAME — see
// errorCodeByName — and never hardcodes the code string at a call site).
export const OMT_ERROR_CODES = [
    {
        code: 'OMT-A101',
        name: 'AUTH_LOGIN_FAILED',
        category: 'A',
        summary: {
            en: 'Sign-in failed: the account name or password is wrong, or the account is not available.',
            zh: '登录失败：账号名或密码错误，或账号当前不可用。',
        },
        advice: {
            en: 'Check the account name and password, then try again. If your server uses Google/Feishu sign-in, use that button instead. Persistent failures: ask the server administrator to check the account status.',
            zh: '核对账号名和密码后重试。如果你的服务器使用 Google/飞书登录，请改用对应按钮。持续失败请联系服务器管理员检查账号状态。',
        },
    },
    {
        code: 'OMT-A102',
        name: 'AUTH_SESSION_EXPIRED',
        category: 'A',
        summary: {
            en: 'Your session expired or you are signed out.',
            zh: '登录状态已过期或已退出登录。',
        },
        advice: {
            en: 'Sign in again. If this appears right after the server was updated, just sign in once — settings and devices are kept.',
            zh: '重新登录即可。如果刚发生在服务器更新之后，登录一次就会恢复，设置和设备都会保留。',
        },
    },
    {
        code: 'OMT-A103',
        name: 'AUTH_LOGIN_RATE_LIMITED',
        category: 'A',
        summary: {
            en: 'Too many sign-in attempts — the server is rate-limiting you.',
            zh: '登录尝试过于频繁，服务器正在限流。',
        },
        advice: {
            // Two limits share this code (issue #16 W1-03): the per-network
            // attempt limit (Retry-After 300) and the failed-sign-in limit
            // (900). The sign-in message names the one that applied.
            en: 'Wait as long as the message says, then try again: about 5 minutes for the per-network attempt limit, about 15 minutes for the failed-sign-in limit. If this keeps happening, double-check the account name and password before retrying.',
            zh: '按提示的时长等待后再试：同一网络的登录尝试上限约 5 分钟，登录失败次数上限约 15 分钟。若反复出现，请先核对账号名和密码再重试。',
        },
    },
    {
        code: 'OMT-D101',
        name: 'DEVICE_REG_TOKEN_INVALID',
        category: 'D',
        summary: {
            en: 'The device registration token is missing, invalid, or expired.',
            zh: '设备注册令牌缺失、无效或已过期。',
        },
        advice: {
            en: 'Generate a fresh registration token on the Devices page (or ask the administrator) and run the omtc registration command again with the new token.',
            zh: '在「设备」页重新生成注册令牌（或找管理员要），然后用新令牌重跑 omtc 注册命令。',
        },
    },
    {
        code: 'OMT-D102',
        name: 'DEVICE_NOT_ALLOWED',
        category: 'D',
        summary: {
            en: 'You are not allowed to manage this device.',
            zh: '你没有权限管理这台设备。',
        },
        advice: {
            en: 'Devices are bound to the account that registered them. Ask the device owner to register it under your account, or have an administrator move it.',
            zh: '设备归属于注册它的账号。请联系设备所有者改绑到你的账号，或由管理员处理。',
        },
    },
    {
        code: 'OMT-C101',
        name: 'CONNECT_SESSION_CREATE_FAILED',
        category: 'C',
        summary: {
            en: 'Could not create the terminal session on the device.',
            zh: '无法在设备上创建终端会话。',
        },
        advice: {
            en: 'Check that the device is online (green dot on the Devices page) and that omtc is running on it. If the device just came online, wait a few seconds and retry.',
            zh: '确认设备在线（「设备」页上绿点）且设备上 omtc 正在运行。设备刚上线的话等几秒再试。',
        },
    },
    {
        code: 'OMT-S101',
        name: 'SESSION_CREATE_STORAGE_UNAVAILABLE',
        category: 'S',
        summary: {
            en: 'The browser could not save the session creation on this device.',
            zh: '浏览器无法在本机保存会话创建信息。',
        },
        advice: {
            en: 'Restart Oh My Term (or refresh the browser) and try again. If it keeps failing, check that the device has free disk space.',
            zh: '请重启 Oh My Term（网页版则刷新浏览器）后重试。持续失败请检查设备磁盘空间。',
        },
    },
    {
        code: 'OMT-U101',
        name: 'UPDATE_CHECK_FAILED',
        category: 'U',
        summary: {
            en: 'Checking for omta updates failed.',
            zh: '检查 omta 更新失败。',
        },
        advice: {
            en: 'This needs the app to reach the update source. Check the network, then retry from Settings → omta updates. Offline machines keep working; updates can wait.',
            zh: '更新检查需要访问更新源。检查网络后到「设置 → omta 更新」重试。离线不影响现有功能，更新可以稍后再试。',
        },
    },
    {
        code: 'OMT-F101',
        name: 'FILES_OP_FAILED',
        category: 'F',
        summary: {
            en: 'A file operation on the device failed.',
            zh: '设备上的文件操作失败。',
        },
        advice: {
            en: 'The device may have limited disk space or the file may have changed meanwhile. Retry; if a specific path fails, check it exists on the device.',
            zh: '可能是设备磁盘空间不足或文件已变化。重试；若特定路径持续失败，确认路径在设备上存在。',
        },
    },
    {
        code: 'OMT-X101',
        name: 'INTERNAL',
        category: 'X',
        summary: {
            en: 'Unexpected server error.',
            zh: '服务器内部错误。',
        },
        advice: {
            en: 'Something failed on the server side. Retry once; if it repeats, report the code and what you clicked to the server administrator.',
            zh: '服务端执行出错。先重试一次；若反复出现，把这个码和你操作的页面一起报告给服务器管理员。',
        },
    },
    {
        code: 'OMT-X102',
        name: 'SERVER_BUSY',
        category: 'X',
        summary: {
            en: 'The server is temporarily busy.',
            zh: '服务器暂时繁忙。',
        },
        advice: {
            en: 'The server is handling too much load right now. Wait a few seconds and try again — nothing is wrong with your account or device.',
            zh: '服务器当前负载较高。稍等几秒再试即可——你的账号和设备都没有问题。',
        },
    },
];

const CODE_RE = /^OMT-[A-Z][0-9]{3}$/;

/** Registry entry for a code, or null when unknown (newer server, typo). */
export function lookupErrorCode(code) {
    if (typeof code !== 'string' || !CODE_RE.test(code)) return null;
    return OMT_ERROR_CODES.find((e) => e.code === code) || null;
}

/**
 * Code for a registry scenario NAME (e.g. 'FILES_OP_FAILED'), or null when
 * the name is unknown — a typo must degrade to the plain message, never
 * fabricate a code. Emitters resolve through this so no code literal is
 * hardcoded outside the registry.
 */
export function errorCodeByName(name) {
    if (typeof name !== 'string') return null;
    const entry = OMT_ERROR_CODES.find((e) => e.name === name);
    return entry ? entry.code : null;
}

/**
 * Full display resolution for a code — the ONLY path error display should
 * use. Unknown but well-formed codes still resolve (generic summary +
 * refresh advice): an older omta must never silently DROP a newer server's
 * code. Malformed/missing codes return null so callers fall back to their
 * local scenario message.
 */
export function resolveError(code, lang = 'en') {
    const entry = lookupErrorCode(code);
    if (entry) {
        return {
            code,
            known: true,
            summary: entry.summary?.[lang] || entry.summary?.en || code,
            advice: entry.advice?.[lang] || entry.advice?.en || '',
        };
    }
    if (CODE_RE.test(String(code))) {
        return {
            code,
            known: false,
            summary: lang === 'zh'
                ? '发生了一个错误。'
                : 'Something went wrong.',
            advice: lang === 'zh'
                ? '更新帮助内容后可以看到这个码的具体说明：检查网络后在「设置 → omta 更新」里检查更新。'
                : 'Details for this code appear after the help content updates: check the network, then run an update check under Settings → omta updates.',
        };
    }
    return null;
}

/** One-line display form: "OMT-C101 — <summary>" (or just the code). */
export function formatErrorCode(code, lang = 'en') {
    const r = resolveError(code, lang);
    return r ? `${r.code} — ${r.summary}` : String(code || '');
}

/** Concrete next-step advice for a code ('' when unknown/malformed). */
export function errorCodeAdvice(code, lang = 'en') {
    const r = resolveError(code, lang);
    return r && r.known ? r.advice : '';
}
