// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { SignedMetaCache } from '../signed_meta_cache.js';

const App = fragmentClass(...['app', 'utils', 'settings', 'dialog', 'sessions', 'devices']
    .map(module => readSource(`js/${module}.js`)));
const modal = new DOMParser().parseFromString(readSource('body.html'), 'text/html').getElementById('newSessionModal');
const session = { id: 's1', name: 'shell', status: 'running', group_name: 'project', created_ms: 1, updated_ms: 2 };
const client = { device_id: 'd1', client_key: 'key', device_name: 'hostname' };
const group = () => document.getElementById('newGroupName');
let app;

beforeEach(() => {
    localStorage.clear();
    document.body.innerHTML = '<div id="sessionList"></div><span id="sessionLabel"></span><span id="sessionLabelMobile"></span>';
    document.body.append(modal.cloneNode(true));
    app = Object.assign(Object.create(App.prototype), {
        terminals: {}, sessions: [], clients: [{ ...client }], _serverUrl: 'https://example.org',
    });
});

function catalog() {
    localStorage.setItem('omt_direct_device_names_v1', JSON.stringify({ d1: 'hostname' }));
    app.devices = app._accountDevices({ devices: [{ id: 'd1', name: 'Lab Mac', relay_node_id: 0 }] }).devices;
    const target = app._deviceViewerTarget('d1');
    return { target, deviceId: target.deviceId };
}

it.each([false, undefined])('保留已登记的设备名，忽略目录中的默认主机名，explicit=%s', explicit => {
    const mux = catalog();
    app._applyDeviceCatalogPush(mux, { sessions: [session], device_name: 'hostname', device_name_explicit: explicit });
    expect(app.sessions[0].device_name).toBe('Lab Mac');
    expect(document.querySelector('.session-name').textContent).toBe('shell [Lab Mac]');
    expect(app._syncedDeviceName('d1')).toBe('');
    app.renderNewSessionConnections('d1');
    expect(group().value).toBe('Lab Mac');
    expect(document.querySelector('.conn-name').textContent).toBe('Lab Mac');
});

it('新页面接收旧版 omtc 改名，后续已知主机名和直连别名不会覆盖它', () => {
    app._shellInfo = { profile: { name: 'Local laptop', direct: { device_id: 'd1' } } };
    const target = app._deviceViewerTarget('d1');
    const mux = { target, deviceId: 'd1' };
    const push = name => app._applyDeviceCatalogPush(mux, { sessions: [session], device_name: name });
    push('hostname');
    expect(app.sessions[0].device_name).toBe('Local laptop');
    document.getElementById('newSessionModal').style.display = 'flex';
    app.renderNewSessionConnections('d1');

    push('Design Mac');
    expect(group().value).toBe('Design Mac');
    expect(document.querySelector('.session-name').textContent).toBe('shell [Design Mac]');
    push('hostname');
    push('Local laptop');
    expect(group().value).toBe('Design Mac');
    expect(document.querySelector('.conn-name').textContent).toBe('Design Mac');
    expect(document.querySelector('.session-name').textContent).toBe('shell [Design Mac]');
    expect(Object.create(App.prototype)._syncedDeviceName('d1')).toBe('Design Mac');
});

it('旧版 omtc 在冷开时发送不同于直连别名的名称，界面采用设备报告的名称', () => {
    app._shellInfo = { profile: { name: 'Local laptop', direct: { device_id: 'd1' } } };
    app.clients[0].device_name = 'Local laptop';
    const target = app._deviceViewerTarget('d1');
    app._applyDeviceCatalogPush({ target, deviceId: 'd1' }, { sessions: [session], device_name: 'Design Mac' });
    app.renderNewSessionConnections('d1');
    expect(group().value).toBe('Design Mac');
    expect(document.querySelector('.session-name').textContent).toBe('shell [Design Mac]');
});

it('设备改名时同步当前标题和表单，保留已有分组、手动输入和主动清空', () => {
    const mux = catalog();
    app.sessions = app._mapDeviceCatalogSessions(mux.target, [session]);
    app.currentSessionId = app.sessions[0].id;
    document.getElementById('newSessionModal').style.display = 'flex';
    app.renderNewSessionConnections('d1');
    const push = (name, explicit) => app._applyDeviceCatalogPush(mux, {
        device_name: name, device_name_explicit: explicit, sessions: [session],
    });
    push('Design Mac', true);
    expect(document.getElementById('sessionLabel').textContent).toBe('shell [Design Mac]');
    expect(document.getElementById('sessionLabelMobile').textContent).toBe('shell [Design Mac]');
    expect(group().value).toBe('Design Mac');
    expect(app.sessions[0].group_name).toBe('project');
    expect(app._sessionBaseName(app.sessions[0])).toBe('shell');
    expect(Object.create(App.prototype)._syncedDeviceName('d1')).toBe('Design Mac');
    group().value = 'custom';
    push('Kitchen', true);
    expect(group().value).toBe('custom');
    expect(document.title).toBe('shell [Kitchen]');
    expect(app._getFreshMuxCatalog(mux.target)[0].device_name).toBe('Kitchen');
    group().value = '';
    push('hostname', false);
    expect(group().value).toBe('');
    expect(app._getFreshMuxCatalog(mux.target)[0].device_name).toBe('Lab Mac');
    expect(app.devices[0].name).toBe('Lab Mac');
});

it('新浏览器连接无显式标志的旧版账户设备时，优先保留已保存设备名并把首次上报记为基准主机名', () => {
    app.clients = [];
    app.devices = app._accountDevices({ devices: [{ id: 'd1', name: 'Lab Mac', relay_node_id: 0 }] }).devices;
    const target = app._deviceViewerTarget('d1');
    const mux = { target, deviceId: 'd1' };

    // Fresh browser with empty localStorage and empty clients list: legacy omtc omits device_name_explicit.
    app._applyDeviceCatalogPush(mux, { sessions: [session], device_name: 'ubuntu-prod' });
    expect(app.sessions[0].device_name).toBe('Lab Mac');
    expect(app._syncedDeviceName('d1')).toBe('');

    // Subsequent distinct name from legacy omtc (or explicit rename) updates the synced name.
    app._applyDeviceCatalogPush(mux, { sessions: [session], device_name: 'Studio Mac' });
    expect(app.sessions[0].device_name).toBe('Studio Mac');
    expect(app._syncedDeviceName('d1')).toBe('Studio Mac');
});

it('相同设备 ID 在不同账户下分别取名，设备名称中的间隔号原样显示', () => {
    const profile = { id: 'one', name: 'Home' };
    const a = app._workspaceSession(profile, { ...session, ...client, device_name: 'Lab · Desktop' });
    const b = app._workspaceSession({ id: 'two', name: 'Office' }, { ...session, ...client, device_name: 'Laptop' });
    expect(app._sessionDisplayName(a)).toBe('shell [Lab · Desktop]');
    expect(app._sessionDefaultGroupName(b)).toBe('Laptop');
    app._signedMetaCache = new SignedMetaCache();
    app._signedMetaCache.seedRecord({ scope: 'device', scope_id: 'one~d1', field: 'name', value: 'Design Mac', state: 'verified', rev: 1 });
    expect(app._sessionDefaultGroupName(a)).toBe('Design Mac');
    expect(app._sessionDisplayName(a)).toBe('shell [Design Mac]');
    expect(app._sessionDisplayName(b)).toBe('shell [Laptop]');
});

it('直连使用已设名称，未命名时显示主机名', () => {
    app._shellInfo = { profile: { name: 'Local laptop', direct: { device_id: 'd1' } } };
    const target = app._deviceViewerTarget('d1');
    expect(app._mapDeviceCatalogSessions(target, [session], 'mbp')[0].device_name).toBe('Local laptop');
    expect(app._mapDeviceCatalogSessions({ deviceId: 'new' }, [session], 'mbp')[0].device_name).toBe('mbp');
});

it.each(['terminal', 'acp'])('读取目录失败会禁用创建，返回设置后忽略迟到的响应，%s', async kind => {
    const field = id => document.getElementById(id);
    field('newDeviceId').value = 'offline:key';
    field('newSessionKind').value = kind;
    const input = field(kind === 'acp' ? 'newAcpCwd' : 'newCwd');
    input.value = '/project';
    const trigger = input.parentElement.querySelector('button');
    const create = document.querySelector('[data-new-session-create]');
    const retry = field('newCwdBrowserRetry');
    field('newCwdBrowserUndo').hidden = false;
    const first = app._openNsCwdBrowser(trigger);
    expect(field('newCwdBrowserUndo').hidden).toBe(true);
    expect(create.disabled).toBe(true);
    expect(create.textContent).toBe(app.t('cwd_browser_select_here'));
    await first;
    expect(retry.hidden).toBe(false);
    expect(field('newCwdBrowserStatus').textContent).toBe(app.t('cwd_browser_requires_catalog'));
    expect(create.disabled).toBe(true);
    const delayed = app._loadNsCwdBrowser('/other');
    app._closeNsCwdBrowser();
    await delayed;
    expect(retry.hidden).toBe(true);
    expect(input.value).toBe('/project');
    expect(create.disabled).toBe(false);
    expect(create.textContent).toBe(app.t('create'));
    expect(field('newSessionParamsBody').hidden).toBe(false);
    expect(document.activeElement).toBe(trigger);
    app._setNewSessionCreatingUi(true, 'session_creating_request');
    expect(field('newSessionParamsBody').inert).toBe(true);
    expect(app._openNsCwdBrowser(trigger)).toBeUndefined();
    expect(field('newCwdBrowserPanel').hidden).toBe(true);
    app._setNewSessionCreatingUi(false);
    expect(field('newSessionParamsBody').inert).toBe(false);
});

it('设备详情卡片过滤空字段，目录浏览器支持路径输入匹配与新建目录', async () => {
    const details = app._newSessionDeviceDetails({
        device_id: '0123456789abcdef',
        device_name: 'gpu',
        client_os: 'linux',
        client_version: '',
        created_at: '',
        last_seen_at: '',
        registered_ip: '',
        remote_addr: '',
    });
    expect(details).toContain('Device ID: 0123456789abcdef');
    expect(details).toContain('OS: linux');
    expect(details).not.toContain('Version:');
    expect(details).not.toContain('Registered:');
    expect(details).not.toContain('Last seen:');
    expect(details).not.toContain('IP:');
    expect(details).not.toContain('Remote:');

    const fakeItem = document.createElement('button');
    fakeItem.className = 'conn-item';
    fakeItem.dataset.val = '0123456789abcdef:k';
    fakeItem.title = details;
    const host = document.createElement('div');
    host.className = 'ns-conn-list';
    host.appendChild(fakeItem);
    app.clients = [{ device_id: '0123456789abcdef', client_key: 'k', device_name: 'gpu', client_os: 'linux' }];
    app._toggleNewSessionDeviceDetails(fakeItem);
    const rows = Array.from(fakeItem.querySelectorAll('.conn-detail-row'));
    expect(rows).toHaveLength(2);
    expect(fakeItem.querySelector('.conn-detail').textContent).not.toContain('-');

    expect(app._splitNsCwdInputPath('D:/work', 'C:\\Users')).toEqual({ mode: 'navigate', targetDir: 'D:\\', filter: 'work' });
    expect(app._normalizeNsCwdPath('\\\\?\\UNC\\share\\docs')).toBe('\\\\share\\docs');
    expect(app._normalizeNsCwdPath('E:')).toBe('E:\\');
    // Directory browser: editable path filters folders + inline mkdir navigates into new folder
    const field = id => document.getElementById(id);
    field('newDeviceId').value = 'gpu:k';
    field('newSessionKind').value = 'acp';
    field('newAcpCwd').value = '/home/exampleuser';
    app._listDeviceDirectory = vi.fn(async () => ({
        cwd: '/home/exampleuser',
        parent: '/home',
        entries: [
            { name: 'code', path: '/home/exampleuser/code', is_dir: true },
            { name: 'comfyui', path: '/home/exampleuser/comfyui', is_dir: true },
            { name: 'bin', path: '/home/exampleuser/bin', is_dir: true },
            { name: '.config', path: '/home/exampleuser/.config', is_dir: true },
        ],
    }));
    app._createDeviceDirectory = vi.fn(async (dev, parent, name) => ({
        cwd: `${parent}/${name}`,
        parent,
        entries: [],
    }));
    await app._openNsCwdBrowser(field('newAcpCwd'));
    expect(field('newCwdBrowserBackBtn').hidden).toBe(false);
    expect(field('newCwdBrowserPath').value).toBe('/home/exampleuser');
    expect(field('newCwdBrowserList').querySelectorAll('.ns-cwd-dir-item')).toHaveLength(3);

    // Filter via path input
    app._handleNsCwdPathInput('/home/exampleuser/co');
    const filtered = Array.from(field('newCwdBrowserList').querySelectorAll('.ns-cwd-dir-item'));
    expect(filtered.map(el => el.dataset.argPath)).toEqual(['/home/exampleuser/code', '/home/exampleuser/comfyui']);
    expect(filtered[0].querySelector('mark.ns-cwd-match')?.textContent).toBe('co');

    // Create new folder inline
    app._setNsCwdMkdirOpen(true);
    field('newCwdBrowserMkdirInput').value = 'new-proj';
    await app._submitNsCwdBrowserMkdir();
    expect(app._createDeviceDirectory).toHaveBeenCalledWith('gpu', '/home/exampleuser', 'new-proj');
    expect(field('newCwdBrowserPath').value).toBe('/home/exampleuser/new-proj');
    expect(field('newAcpCwd').value).toBe('/home/exampleuser/new-proj');
    app._closeNsCwdBrowser();
    expect(field('newCwdBrowserBackBtn').hidden).toBe(true);

    app._listDeviceDirectory = vi.fn(async (_, path) => ({
        cwd: path, drives: ['C:\\', 'D:\\'], entries: [],
    }));
    field('newAcpCwd').value = 'C:\\Users';
    await app._openNsCwdBrowser(field('newAcpCwd'));
    const drive = field('newCwdBrowserDrive');
    expect(drive.value).toBe('C:\\');
    drive.value = 'D:\\';
    drive.dispatchEvent(new Event('change'));
    await Promise.resolve();
    expect(field('newCwdBrowserPath').value).toBe('D:\\');
    field('newCwdBrowserPath').value = 'D:/source dir/docs';
    await app.createSession();
    expect(field('newAcpCwd').value).toBe('D:\\source dir\\docs');
});
