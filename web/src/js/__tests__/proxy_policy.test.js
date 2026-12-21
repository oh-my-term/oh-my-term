import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

// #3 代理三档 omta 侧纯策略：per-device 覆盖的存取/解析矩阵 + contract 门控
// + P2P relay-only gate 的「生效档位」语义（§0a-4：follow→全局，全局看
// proxy_config_get 的 egress_active——「设了哪档」不是答案，「有没有代理在
// 生效」才是）。机制（隧道）在 omtn；这里只验证「该 device 的 session 该
// 走哪条路」。
const __dirname = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(__dirname, '..', 'proxy_policy.js'), 'utf-8');

function loadPolicy({ contractVersion, egressActive } = {}) {
    const store = new Map();
    const localStorage = {
        getItem: (k) => (store.has(k) ? store.get(k) : null),
        setItem: (k, v) => store.set(k, String(v)),
        removeItem: (k) => store.delete(k),
    };
    const invokeCalls = [];
    const window = {};
    if (contractVersion !== undefined) {
        window.__omtShellBridge = {
            readShellInfo: (w) => (w.__OMT_SHELL__
                ? { contract_version: Number(w.__OMT_SHELL__.contract_version || 0) }
                : null),
            invokeCommand: () => async (cmd) => {
                invokeCalls.push(cmd);
                if (cmd !== 'proxy_config_get') throw new Error('unexpected command');
                return { mode: 'custom', url: '', egress_active: !!egressActive };
            },
        };
        window.__OMT_SHELL__ = { contract_version: contractVersion };
    }
    const load = new Function('window', 'localStorage', `${source}; return window.__omtProxyPolicy;`);
    return { policy: load(window, localStorage), window, store, localStorage, invokeCalls };
}

describe('proxy_policy: resolveDeviceProxy 矩阵', () => {
    it('contract < 7 或无 shell bridge → 恒 null（特性门控，不传 proxy 字段）', async () => {
        for (const contractVersion of [undefined, 0, 6]) {
            const { policy, invokeCalls } = loadPolicy({ contractVersion });
            policy.setDeviceProxyOverride('dev1', 'custom', 'socks5://h:1080');
            expect(policy.resolveDeviceProxy('dev1')).toBeNull();
            expect(policy.deviceProxyForcesRelay('dev1')).toBe(false);
            await policy.refreshGlobalProxy();
            expect(invokeCalls).toEqual([]); // 门控之下不 invoke
        }
    });

    it('无覆盖 / follow → null（壳全局配置决定）', () => {
        const { policy } = loadPolicy({ contractVersion: 7 });
        expect(policy.resolveDeviceProxy('dev1')).toBeNull();
        policy.setDeviceProxyOverride('dev1', 'follow');
        expect(policy.resolveDeviceProxy('dev1')).toBeNull();
        expect(policy.getDeviceProxyOverride('dev1')).toBeNull(); // follow = 删除条目
    });

    it('none / system / custom 各档解析', () => {
        const { policy } = loadPolicy({ contractVersion: 7 });
        policy.setDeviceProxyOverride('dev1', 'none');
        expect(policy.resolveDeviceProxy('dev1')).toEqual({ mode: 'none', url: '' });
        policy.setDeviceProxyOverride('dev1', 'system');
        expect(policy.resolveDeviceProxy('dev1')).toEqual({ mode: 'system', url: '' });
        policy.setDeviceProxyOverride('dev1', 'custom', ' http://p.lan:3128 ');
        expect(policy.resolveDeviceProxy('dev1')).toEqual({ mode: 'custom', url: 'http://p.lan:3128' });
    });

    it('custom 坏 URL 是配置错误 → 回退 null（壳全局决定）：空/空白/坏前缀/https 代理', () => {
        const { policy } = loadPolicy({ contractVersion: 7 });
        for (const bad of ['   ', 'not a url', 'ftp://h:1', 'https://proxy:443', 'http://', 'socks5://']) {
            policy.setDeviceProxyOverride('dev1', 'custom', bad);
            expect(policy.resolveDeviceProxy('dev1')).toBeNull();
        }
        // socks5h 前缀合法（远端 DNS 正是所需）
        policy.setDeviceProxyOverride('dev1', 'custom', 'socks5h://h:1080');
        expect(policy.resolveDeviceProxy('dev1')).toEqual({ mode: 'custom', url: 'socks5h://h:1080' });
    });
});

describe('proxy_policy: P2P relay-only gate（§0a-4 生效档位）', () => {
    it('override 档位优先：custom/system → true，none → false（显式直连不受影响）', async () => {
        const { policy } = loadPolicy({ contractVersion: 7, egressActive: false });
        await policy.refreshGlobalProxy();
        policy.setDeviceProxyOverride('a', 'custom', 'socks5://h:1080');
        policy.setDeviceProxyOverride('b', 'system');
        policy.setDeviceProxyOverride('c', 'none');
        expect(policy.deviceProxyForcesRelay('a')).toBe(true);
        expect(policy.deviceProxyForcesRelay('b')).toBe(true);
        expect(policy.deviceProxyForcesRelay('c')).toBe(false);
        expect(policy.deviceProxyForcesRelay('unknown')).toBe(false); // follow + 全局无代理
    });

    it('follow / 无 override 看壳全局 egress_active——全局代理生效时不放行 P2P（UDP 绕穿出口策略）', async () => {
        const { policy, invokeCalls } = loadPolicy({ contractVersion: 7, egressActive: true });
        expect(policy.deviceProxyForcesRelay('dev1')).toBe(false); // refresh 前的启动窗口
        await policy.refreshGlobalProxy();
        expect(invokeCalls).toEqual(['proxy_config_get']);
        expect(policy.deviceProxyForcesRelay('dev1')).toBe(true);
        expect(policy.deviceProxyForcesRelay('dev1')).toBe(true); // 状态持续，不重复 invoke
        expect(invokeCalls).toEqual(['proxy_config_get']);
        // none override 依然显式直连，不被全局档拖下水
        policy.setDeviceProxyOverride('dev1', 'none');
        expect(policy.deviceProxyForcesRelay('dev1')).toBe(false);
    });

    it('refreshGlobalProxy 失败 → 回落 false（隧道腿真配错时那些腿会大声报错）', async () => {
        const { policy, window } = loadPolicy({ contractVersion: 7, egressActive: true });
        window.__omtShellBridge.invokeCommand = () => async () => { throw new Error('invoke failed'); };
        await policy.refreshGlobalProxy();
        expect(policy.deviceProxyForcesRelay('dev1')).toBe(false);
    });
});

describe('proxy_policy: localStorage 存取健壮性', () => {
    it('setDeviceProxyOverride 持久化且非 custom 档清空 url', () => {
        const { policy, store } = loadPolicy({ contractVersion: 7 });
        policy.setDeviceProxyOverride('dev1', 'custom', 'http://p:1');
        policy.setDeviceProxyOverride('dev1', 'none', 'http://ignored:1');
        expect(JSON.parse(store.get('omt_device_proxy_v1'))).toEqual({
            dev1: { mode: 'none', url: '' },
        });
        expect(policy.getDeviceProxyOverride('dev1')).toEqual({ mode: 'none', url: '' });
    });

    it('坏数据（junk JSON / 非法 mode / 非对象条目）被忽略', () => {
        const { policy, localStorage } = loadPolicy({ contractVersion: 7 });
        expect(policy.getDeviceProxyOverride(null)).toBeNull();
        localStorage.setItem('omt_device_proxy_v1', 'not json');
        expect(policy.getDeviceProxyOverride('dev1')).toBeNull();
        localStorage.setItem('omt_device_proxy_v1', '{"dev1":{"mode":"bogus","url":""}}');
        expect(policy.getDeviceProxyOverride('dev1')).toBeNull(); // 非法 mode 的条目丢弃
        localStorage.setItem('omt_device_proxy_v1', '{"dev1":"nope","dev2":{"mode":"none"}}');
        expect(policy.getDeviceProxyOverride('dev1')).toBeNull(); // 非对象条目丢弃
        expect(policy.getDeviceProxyOverride('dev2')).toEqual({ mode: 'none', url: '' }); // 好条目保留
    });
});
