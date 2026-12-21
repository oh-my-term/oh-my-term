export const OMT_HELP_TERMS = [
    {
        term: 'TOFU',
        aliases: ['trust on first use', 'first use trust', '首次信任'],
        translateTerm: false,
        short: {
            en: 'Trust on first use: the browser accepts an omtc device fingerprint the first time it is seen.',
            zh: '首次使用时信任：浏览器第一次看到某台 omtc 设备指纹时进行确认。',
        },
        details: {
            en: 'In Oh My Term, TOFU is the first trust decision for an omtc device. After acceptance, the browser remembers that device fingerprint locally and warns if it changes.',
            zh: '在 Oh My Term 中，TOFU 是对某台 omtc 设备做出的第一次信任决定。接受后，浏览器会在本地记住该设备指纹；如果之后发生变化，会再次提醒。',
        },
        related: ['Device Fingerprint', 'Trusted User Device'],
        note: {
            en: 'Keep the acronym TOFU in English.',
            zh: 'TOFU 是常见安全缩写，中文界面中保留英文缩写。',
        },
    },
    {
        term: 'Device Fingerprint',
        aliases: ['bootstrap commit', 'device fingerprint', 'identity trust code', 'trust code', '设备指纹', '引导提交值', '身份信任码'],
        translateTerm: false,
        short: {
            en: 'A persistent 16-hex value stored by omtc and used to verify first trust.',
            zh: 'omtc 持久保存的 16 位十六进制设备指纹，用于核对首次信任。',
        },
        details: {
            en: 'Run omtc status (or omtc tofu) on the device to view it (stored in ~/.omt/bootstrap-commit). omta combines it with the omtc public key from the handshake, computes the full fingerprint locally, and compares that with the fingerprint sent by omtc. The 26-character Identity Trust Code printed by omtc 3.40 remains accepted for compatibility.',
            zh: '在设备上运行 omtc status（或 omtc tofu）即可查看（保存在 ~/.omt/bootstrap-commit）。omta 将它与握手得到的 omtc 公钥组合，在本地计算完整指纹，再和 omtc 发来的指纹对照。为兼容 omtc 3.40，页面也接受其显示的 26 位 Identity Trust Code。',
        },
        related: ['TOFU', 'Trusted User Device'],
        note: {
            en: 'Formerly shown as Bootstrap Commit; the on-disk artifact keeps that filename.',
            zh: '术语保留英文显示；历史名称为 Bootstrap Commit（设备上的文件名仍保留），界面中显示为设备指纹。',
        },
    },
    {
        term: 'E2E Identity',
        aliases: ['end-to-end identity', 'identity key', '端到端身份'],
        translateTerm: false,
        short: {
            en: 'The browser-held identity used for end-to-end encrypted terminal sessions.',
            zh: '浏览器持有的端到端身份，用于加密终端会话。',
        },
        details: {
            en: 'This identity signs and decrypts session material in the browser. Native desktop mode can use a different storage path, but the concept is the same.',
            zh: '该身份在浏览器中签名并解密会话材料。桌面原生模式可能使用不同的存储路径，但概念相同。',
        },
        related: ['TOFU', 'Trusted User Device'],
        note: {
            en: 'Keep E2E as the established abbreviation for end-to-end encryption.',
            zh: 'E2E 是端到端加密的通用缩写，中文界面中保留英文缩写。',
        },
    },
    {
        term: 'Trusted User Device',
        aliases: ['trusted device', 'known host', '可信用户设备'],
        translateTerm: true,
        short: {
            en: 'An omtc device fingerprint that this browser has accepted before.',
            zh: '当前浏览器曾经接受过的 omtc 设备指纹。',
        },
        details: {
            en: 'Trusted User Devices are stored in browser-local known-hosts data. Revoking one removes the remembered fingerprint and causes a new trust prompt on the next connection.',
            zh: '可信用户设备存储在浏览器本地的 known-hosts 数据中。撤销后会移除已记住的指纹，并在下次连接时重新提示确认。',
        },
        related: ['TOFU', 'Device Fingerprint'],
        note: {
            en: 'This phrase can be translated, but the UI keeps the English term visible where it names the page.',
            zh: '该短语可以翻译；当它作为页面名称出现时，界面也会保留英文对照。',
        },
    },
    {
        term: 'omts',
        aliases: ['Oh My Term service', 'relay binary', 'api relay binary'],
        translateTerm: false,
        short: {
            en: 'The Rust API and relay binary in Oh My Term.',
            zh: 'Oh My Term 中的 Rust API 与中继二进制程序。',
        },
        details: {
            en: 'omts handles HTTP routes, authentication, release metadata, and WebSocket relay traffic. Use the lowercase name to distinguish it from omtc.',
            zh: 'omts 负责 HTTP 路由、认证、发布元数据和 WebSocket 中继流量。使用小写名称是为了和 omtc 区分。',
        },
        related: ['omtc'],
        note: {
            en: 'Keep omts lowercase and untranslated.',
            zh: 'omts 是项目内固定名称，中文界面中保留英文小写。',
        },
    },
    {
        term: 'omtc',
        aliases: ['agent', 'device agent', 'cli agent'],
        translateTerm: false,
        short: {
            en: 'The Rust CLI agent that runs on a registered device.',
            zh: '运行在已注册设备上的 Rust CLI 代理程序。',
        },
        details: {
            en: 'omtc creates PTY sessions, connects back to omts, and carries encrypted terminal traffic for the browser.',
            zh: 'omtc 创建 PTY 会话、连接回 omts，并为浏览器承载加密终端流量。',
        },
        related: ['omts', 'Trusted User Device'],
        note: {
            en: 'Keep omtc lowercase and untranslated.',
            zh: 'omtc 是项目内固定名称，中文界面中保留英文小写。',
        },
    },
    {
        term: 'WebSocket Relay',
        aliases: ['relay', 'ws relay', 'websocket', '中继', 'WebSocket 中继'],
        translateTerm: false,
        short: {
            en: 'The bidirectional WebSocket path that carries terminal traffic between the browser and omtc through omts.',
            zh: '承载浏览器与 omtc 之间终端流量的双向 WebSocket 路径，流量经过 omts 转发。',
        },
        details: {
            en: 'The relay moves encrypted frames and control messages. It is a transport path, not the owner of the end-to-end session keys.',
            zh: '该中继传输加密帧和控制消息。它只是传输路径，不持有端到端会话密钥。',
        },
        related: ['omts', 'omtc', 'E2E Identity'],
        note: {
            en: 'Keep WebSocket Relay in English because it names a specific transport role.',
            zh: 'WebSocket Relay 指代特定传输角色，中文界面中保留英文术语。',
        },
    },
    {
        term: 'Fingerprint',
        aliases: ['device fingerprint', 'pubkey fingerprint', '指纹', '设备指纹'],
        translateTerm: true,
        short: {
            en: 'A compact representation of an identity or device public key.',
            zh: '身份或设备公钥的紧凑表示。',
        },
        details: {
            en: 'Fingerprints are compared during trust prompts and trusted-device checks. If a remembered fingerprint changes, the browser asks for a new trust decision.',
            zh: '指纹会在信任提示和可信设备检查中用于比对。如果已记住的指纹发生变化，浏览器会要求重新确认信任。',
        },
        related: ['TOFU', 'Trusted User Device', 'E2E Identity'],
        note: {
            en: 'The term can be translated as fingerprint, but the exact value must be copied unchanged.',
            zh: 'Fingerprint 可译为“指纹”；具体指纹值必须原样复制或比对。',
        },
    },
    {
        term: 'Takeover',
        aliases: ['session takeover', '接管', '会话接管'],
        translateTerm: false,
        short: {
            en: 'A deliberate switch that lets the current browser take control of an existing terminal session.',
            zh: '让当前浏览器接管既有终端会话的明确操作。',
        },
        details: {
            en: 'Takeover is separate from observing or reconnecting. It changes who owns interactive control for the selected session.',
            zh: 'Takeover 不同于旁观或重连；它会改变所选会话的交互控制归属。',
        },
        related: ['WebSocket Relay', 'E2E Identity'],
        note: {
            en: 'Keep Takeover in English where it labels the protocol action.',
            zh: 'Takeover 作为协议动作名称时，中文界面中保留英文术语。',
        },
    },
    {
        term: 'Remote Debug',
        aliases: ['remote debugging', 'cdp debug', 'operator debug', '远程调试'],
        translateTerm: false,
        short: {
            en: 'An operator workflow for inspecting an already-open Oh My Term browser page by authorization code.',
            zh: '通过授权码检查已打开 Oh My Term 浏览器页面的运维工作流。',
        },
        details: {
            en: 'Remote Debug uses its own authorization flow and encrypted command relay so an operator can inspect browser state without sharing login credentials.',
            zh: 'Remote Debug 使用独立授权流程和加密命令中继，使运维人员无需共享登录凭据即可检查浏览器状态。',
        },
        related: ['WebSocket Relay', 'E2E Identity'],
        note: {
            en: 'Keep Remote Debug in English because it names the product feature and workflow.',
            zh: 'Remote Debug 是功能和工作流名称，中文界面中保留英文术语。',
        },
    },
    {
        term: 'authorized_keys',
        aliases: ['authorized keys', 'ssh authorized_keys', '授权公钥', '浏览器公钥'],
        translateTerm: false,
        short: {
            en: 'The SSH-style allowlist on an omtc device that accepts browser public keys.',
            zh: 'omtc 设备上的 SSH 风格允许列表，用于接受浏览器公钥。',
        },
        details: {
            en: 'When a new browser identity is not in authorized_keys, omtc rejects E2E auth. Add the browser public key shown by the UI, then retry.',
            zh: '当新的浏览器身份不在 authorized_keys 中时，omtc 会拒绝 E2E 认证。请加入界面显示的浏览器公钥后重试。',
        },
        related: ['E2E Identity', 'Browser Public Key'],
        note: {
            en: 'Keep authorized_keys in English because it is the exact file/field name.',
            zh: 'authorized_keys 是精确的文件/字段名，中文界面中保留英文。',
        },
    },
    {
        term: 'Browser Public Key',
        aliases: ['browser key', 'public key', '浏览器公钥'],
        translateTerm: false,
        short: {
            en: 'The public half of the browser E2E Identity that is deployed to omtc.',
            zh: '浏览器 E2E Identity 的公钥部分，会部署到 omtc。',
        },
        details: {
            en: 'This key is safe to copy. omtc uses it to verify browser identity signatures before accepting encrypted sessions.',
            zh: '此密钥可以安全复制。omtc 用它验证浏览器身份签名，然后才接受加密会话。',
        },
        related: ['authorized_keys', 'E2E Identity'],
        note: {
            en: 'Keep Browser Public Key visible because it is copied verbatim.',
            zh: 'Browser Public Key 需要原样复制，中文界面中保留英文。',
        },
    },
    {
        term: 'Known Hosts',
        aliases: ['known hosts', 'known_hosts', '已知主机', '可信主机'],
        translateTerm: false,
        short: {
            en: 'Browser-local records of previously accepted omtc device identities.',
            zh: '浏览器本地保存的、曾经接受过的 omtc 设备身份记录。',
        },
        details: {
            en: 'Known Hosts are used for TOFU. If a saved key changes, the browser asks for another trust decision before proceeding.',
            zh: 'Known Hosts 用于 TOFU。如果已保存密钥发生变化，浏览器会在继续前要求再次确认信任。',
        },
        related: ['TOFU', 'Fingerprint'],
        note: {
            en: 'Keep Known Hosts in English because it mirrors SSH terminology.',
            zh: 'Known Hosts 沿用 SSH 术语，中文界面中保留英文。',
        },
    },
    {
        term: 'Session Key',
        aliases: ['session key', '会话密钥', 'terminal session key'],
        translateTerm: false,
        short: {
            en: 'A per-session symmetric key used after the E2E handshake.',
            zh: 'E2E 握手后用于单个会话的对称密钥。',
        },
        details: {
            en: 'The Session Key encrypts terminal traffic for one browser-to-omtc session. omts relays encrypted frames and should not know this key.',
            zh: 'Session Key 加密一个浏览器到 omtc 会话的终端流量。omts 只中继加密帧，不应知道该密钥。',
        },
        related: ['Key Confirmation', 'E2E Identity'],
        note: {
            en: 'Keep Session Key in English when naming the protocol message.',
            zh: 'Session Key 作为协议消息名称时，中文界面中保留英文。',
        },
    },
    {
        term: 'Reconnect Token',
        aliases: ['reconnect token', '重连令牌'],
        translateTerm: false,
        short: {
            en: 'A token that lets an existing terminal session reconnect without creating a new PTY.',
            zh: '允许既有终端会话重连而不创建新 PTY 的令牌。',
        },
        details: {
            en: 'Reconnect Token is separate from login auth. It belongs to terminal session continuity and is validated by omts/omtc relay flow.',
            zh: 'Reconnect Token 不等同于登录认证；它属于终端会话连续性，由 omts/omtc 中继流程校验。',
        },
        related: ['Session Key', 'WebSocket Relay'],
        note: {
            en: 'Keep Reconnect Token in English because it names a protocol artifact.',
            zh: 'Reconnect Token 是协议产物名称，中文界面中保留英文。',
        },
    },
    {
        term: 'Key Confirmation',
        aliases: ['key confirm', 'key confirmation tag', '密钥确认'],
        translateTerm: false,
        short: {
            en: 'A check that both sides derived the same E2E session key.',
            zh: '确认双方派生出同一个 E2E 会话密钥的检查。',
        },
        details: {
            en: 'If Key Confirmation fails, the browser rejects the session because a relay or peer may have tampered with the handshake.',
            zh: '如果 Key Confirmation 失败，浏览器会拒绝会话，因为中继或对端可能篡改了握手。',
        },
        related: ['Session Key', 'E2E Identity'],
        note: {
            en: 'Keep Key Confirmation in English because it is an exact cryptographic step.',
            zh: 'Key Confirmation 是精确的密码学步骤名称，中文界面中保留英文。',
        },
    },
    {
        term: 'Release Manifest',
        aliases: ['manifest', 'manifest.json', '发布清单'],
        translateTerm: false,
        short: {
            en: 'The manifest that describes install/update assets for a release.',
            zh: '描述某个发布版本安装和更新资源的清单。',
        },
        details: {
            en: 'The Release Manifest is used by install-source overrides and release checks. It should be served alongside the release assets.',
            zh: 'Release Manifest 用于安装源覆盖和发布检查，应与发布资源一起提供。',
        },
        related: ['Setup Token', 'omts'],
        note: {
            en: 'Keep Release Manifest in English because it names a release artifact.',
            zh: 'Release Manifest 是发布产物名称，中文界面中保留英文。',
        },
    },
    {
        term: 'Setup Token',
        aliases: ['setup token', 'install token', '安装令牌'],
        translateTerm: false,
        short: {
            en: 'A short-lived token used once to register a new omtc device.',
            zh: '用于一次性注册新 omtc 设备的短期令牌。',
        },
        details: {
            en: 'Setup Token is generated by omts and embedded in the install command. It expires quickly and should not be reused.',
            zh: 'Setup Token 由 omts 生成并嵌入安装命令。它很快过期，不应复用。',
        },
        related: ['authorized_keys', 'Release Manifest'],
        note: {
            en: 'Keep Setup Token in English because it labels a command/API field.',
            zh: 'Setup Token 是命令/API 字段名称，中文界面中保留英文。',
        },
    },
    {
        term: 'PTY',
        aliases: ['pseudo terminal', 'pseudoterminal', '伪终端'],
        translateTerm: false,
        short: {
            en: 'The pseudo-terminal process that backs an interactive shell session.',
            zh: '支撑交互式 shell 会话的伪终端进程。',
        },
        details: {
            en: 'omtc starts and manages PTY sessions, then sends terminal input/output through the encrypted relay.',
            zh: 'omtc 启动和管理 PTY 会话，并通过加密中继发送终端输入输出。',
        },
        related: ['pty-holder', 'omtc'],
        note: {
            en: 'Keep PTY in English because it is the standard systems acronym.',
            zh: 'PTY 是系统领域标准缩写，中文界面中保留英文。',
        },
    },
    {
        term: 'CDP',
        aliases: ['chrome devtools protocol', 'debug protocol', '远程调试协议'],
        translateTerm: false,
        short: {
            en: 'A browser debugging protocol used by the operator remote-debug workflow.',
            zh: '运维远程调试流程使用的浏览器调试协议。',
        },
        details: {
            en: 'CDP access is mediated by Oh My Term authorization and should only be exposed through the Remote Debug flow.',
            zh: 'CDP 访问由 Oh My Term 授权流程管控，只应通过 Remote Debug 流程暴露。',
        },
        related: ['Remote Debug'],
        note: {
            en: 'Keep CDP in English because it is a protocol acronym.',
            zh: 'CDP 是协议缩写，中文界面中保留英文。',
        },
    },
    {
        term: 'Inputbox',
        aliases: ['input box', 'mobile inputbox', '输入框'],
        translateTerm: false,
        short: {
            en: 'A text box for composing terminal input before sending it to the session.',
            zh: '用于先编辑终端输入、再发送到会话的文本框。',
        },
        details: {
            en: 'Inputbox is useful on mobile and desktop soft-keyboard flows where direct terminal typing is inconvenient.',
            zh: 'Inputbox 适用于移动端和桌面软键盘场景，尤其是直接在终端输入不方便时。',
        },
        related: ['PTY', 'WebSocket Relay'],
        note: {
            en: 'Keep Inputbox in English because it is a UI mode name.',
            zh: 'Inputbox 是界面模式名称，中文界面中保留英文。',
        },
    },
    {
        term: 'omtc slot bootstrap',
        aliases: ['slot bootstrap', 'omtc-run slot', '槽位自举'],
        translateTerm: false,
        short: {
            en: 'The built-in path that launches and supervises the active omtc worker slot (omtc-run).',
            zh: 'omtc 内建的槽位自举：拉起并监督当前 omtc 工作槽位（omtc-run）。',
        },
        details: {
            en: 'The standalone omtc-launcher binary was retired (gitea#29): its role moved inside omtc, and devices that upgrade clean up the leftover launcher automatically.',
            zh: '独立的 omtc-launcher 二进制已退役，职责并入 omtc 槽位自举（omtc-run 槽位）；旧设备升级后会自动清理遗留的 launcher 文件。',
        },
        related: ['omtc', 'pty-holder'],
        note: {
            en: 'Keep omtc slot bootstrap in English because it names a binary role (the omtc-run slot).',
            zh: 'omtc 槽位自举对应二进制角色名称（omtc-run slot），中文界面中保留英文。',
        },
    },
    {
        term: 'pty-holder',
        aliases: ['pty holder', 'holder', 'pty 持有进程'],
        translateTerm: false,
        short: {
            en: 'The process that keeps PTY state alive across omtc worker changes.',
            zh: '在 omtc 工作进程切换时保持 PTY 状态存活的进程。',
        },
        details: {
            en: 'pty-holder separates terminal lifetime from omtc worker lifetime so updates or reconnects do not necessarily kill the PTY.',
            zh: 'pty-holder 将终端生命周期与 omtc 工作进程生命周期分离，使更新或重连不一定终止 PTY。',
        },
        related: ['PTY', 'omtc slot bootstrap'],
        note: {
            en: 'Keep pty-holder in English because it is a component name.',
            zh: 'pty-holder 是组件名称，中文界面中保留英文。',
        },
    },
    {
        term: 'Trusted Login Devices',
        aliases: ['remembered login devices', 'trusted login devices', '可信登录设备'],
        translateTerm: true,
        short: {
            en: 'Remembered browser logins used for account authentication convenience.',
            zh: '用于账号认证便利性的已记住浏览器登录设备。',
        },
        details: {
            en: 'Trusted Login Devices are not the same as Trusted User Devices. They relate to login/TOTP remembering, not omtc key fingerprints.',
            zh: 'Trusted Login Devices 不等同于 Trusted User Devices。前者与登录/TOTP 记住设备有关，不是 omtc 密钥指纹。',
        },
        related: ['Trusted User Device'],
        note: {
            en: 'This term can be translated, but keep the English distinction visible in documentation.',
            zh: '该术语可以翻译，但文档中应保留英文对照以区分 Trusted User Device。',
        },
    },
];

function textForSearch(term) {
    return [
        term.term,
        ...(term.aliases || []),
        ...(term.related || []),
        term.short?.en,
        term.short?.zh,
        term.details?.en,
        term.details?.zh,
        term.note?.en,
        term.note?.zh,
    ].filter(v => v != null).join(' ').toLowerCase();
}

export function searchHelpTerms(terms, query) {
    const q = String(query || '').trim().toLowerCase();
    if (!q) return terms || [];
    return (terms || []).filter(term => textForSearch(term).includes(q));
}

// Getting Started + feature walkthrough, written from the omtn (client
// app) user's perspective. Content carries its own en/zh text like the
// glossary above; the help page renders it as the first sections.
export const OMT_HELP_GUIDE = [
    {
        id: 'getting-started',
        title: { en: 'Getting Started', zh: '快速上手' },
        steps: [
            {
                title: { en: '1. Sign in', zh: '1. 登录' },
                body: {
                    en: 'Open the app, enter the server address you were given (first time only), then sign in with your account — or the Google/Feishu button if your server offers it.',
                    zh: '打开应用，首次使用先填入管理员给你的服务器地址，然后用账号登录——如果服务器开通了 Google/飞书登录，直接点对应按钮。',
                },
            },
            {
                title: { en: '2. Add a device', zh: '2. 添加设备' },
                body: {
                    en: 'A "device" is a computer you want to control, running the omtc helper. On the Devices tab choose "Add device", copy the registration command, and run it ON THAT computer (one line in its terminal). The device appears in your list once it is online.',
                    zh: '「设备」就是你想远程控制、装了 omtc 助手的电脑。在「设备」页点「添加设备」，复制注册命令，到那台电脑的终端里执行这一行命令。设备上线后会自动出现在列表里。',
                },
            },
            {
                title: { en: '3. Open a terminal', zh: '3. 打开终端' },
                body: {
                    en: 'On the Sessions tab click "+ Session", pick the device, and connect. The first connection asks you to confirm the device fingerprint — confirm it once and the device is remembered.',
                    zh: '在「会话」页点「+ Session」，选择设备并连接。首次连接会要求确认设备指纹，确认一次后就会被记住。',
                },
            },
            {
                title: { en: '4. If something fails', zh: '4. 遇到问题' },
                body: {
                    en: 'Errors show a short code like OMT-A101. Search that code below (or in the Troubleshooting section) to see what it means and what to do next.',
                    zh: '报错时会显示一个形如 OMT-A101 的码。在下方搜索（或在「问题排查」区找到它），就能看到含义和下一步建议。',
                },
            },
        ],
    },
    {
        id: 'features',
        title: { en: 'What you can do', zh: '功能一览' },
        steps: [
            {
                title: { en: 'Terminals', zh: '终端' },
                body: {
                    en: 'Real terminal sessions on your devices: scrollback, text selection, multiple sessions side by side, and sessions that survive network drops and reconnect automatically.',
                    zh: '在设备上开真实终端：支持回滚、选中文本、多会话并列；网络断开会自动重连，会话不丢。',
                },
            },
            {
                title: { en: 'Files', zh: '文件' },
                body: {
                    en: 'Browse, upload, download, and edit files on the device; large transfers run in the background and show progress.',
                    zh: '浏览、上传、下载、在线编辑设备上的文件；大文件传输在后台进行并显示进度。',
                },
            },
            {
                title: { en: 'AI agent', zh: 'AI 代理' },
                body: {
                    en: 'Run coding agents (like Claude Code) on your device with secrets and HTTP access the agent is allowed to use — you confirm anything sensitive.',
                    zh: '在设备上运行编码代理（如 Claude Code），为它配置允许使用的密钥和 HTTP 访问；敏感操作都需要你确认。',
                },
            },
            {
                title: { en: 'Devices & trust', zh: '设备与信任' },
                body: {
                    en: 'See every device, its online state, and which browsers/accounts may manage it. Device fingerprints are verified once and remembered.',
                    zh: '查看所有设备、在线状态，以及哪些浏览器/账号可以管理它们。设备指纹只确认一次，之后自动记住。',
                },
            },
            {
                title: { en: 'Updates', zh: '更新' },
                body: {
                    en: 'The interface (omta) updates itself inside the app with signed updates; the app itself (omtn) updates by reinstalling when a new version is out.',
                    zh: '界面（omta）通过签名的更新包在应用内自动升级；应用本体（omtn）有新版本时重新安装即可升级。',
                },
            },
        ],
    },
];

function guideTextForSearch(step) {
    return [
        step.title?.en,
        step.title?.zh,
        step.body?.en,
        step.body?.zh,
    ].filter(v => v != null).join(' ').toLowerCase();
}

/** Filter guide sections for the help search: every step whose title or
 * body matches keeps its whole section (with only matching steps). */
export function searchHelpGuide(sections, query) {
    const q = String(query || '').trim().toLowerCase();
    if (!q) return sections || [];
    return (sections || [])
        .map((section) => ({
            ...section,
            steps: (section.steps || []).filter((s) => guideTextForSearch(s).includes(q)),
        }))
        .filter((section) => (section.steps || []).length > 0);
}
