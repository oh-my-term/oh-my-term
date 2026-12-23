import { it, expect, afterEach, vi } from 'vitest';
import { JSDOM } from 'jsdom';
import { fragmentClass, readSource } from './helpers/source.js';

const App = fragmentClass(...['dialog', 'sessions', 'devices'].map(name => readSource('js/' + name + '.js')));
afterEach(() => {
    document.defaultView.close();
    vi.unstubAllGlobals();
});

function editor(account = false) {
    vi.stubGlobal('document', new JSDOM('<section><div data-direct-edit></div></section>').window.document);
    const endpoint = {
        address: '0.0.0.0:0', fingerprint: 'SHA256:' + 'A'.repeat(43),
        tailscale: { node_key: 'a'.repeat(64), derp_servers: [
            { url: 'txt://one.example' },
            { url: 'https://two.example', ip_derp: true, cert_sha256: 'b'.repeat(64), stun_port: 0 },
        ] },
    };
    const device = { id: 'profile~abc', profile_id: 'profile', wire_id: 'abc' };
    const profile = { id: 'profile' };
    if (account) device.direct_endpoint = endpoint;
    else profile.direct_device = endpoint;
    const destroy = vi.fn();
    const app = Object.assign(new App(), {
        _deviceT: key => key, _workspaceProfiles: [profile], _hostInvoke: vi.fn(),
        _workspaceServerRequest: vi.fn(), _deviceMuxMap: new Map([[device.id, { destroy }]]),
        fetchDevices: vi.fn(), fetchAllDevices: vi.fn(), fetchSessions: vi.fn(), _loadWorkspaceProfiles: vi.fn(),
    });
    const section = document.querySelector('section');
    const dirty = vi.fn();
    const save = app._bindDirectEditor(section, device, app._deviceDirectDetails(device), dirty);
    return { app, endpoint, device, profile, save, destroy, dirty, inputs: section.querySelectorAll('input') };
}

it('changes a local discovery server in place and keeps backup pins and disabled STUN', async () => {
    const { app, save, inputs, endpoint, destroy, dirty } = editor();
    expect(inputs[0].value).toBe('');
    expect(inputs[3].disabled).toBe(true);
    inputs[2].value = 'https://new.example';
    inputs[2].dispatchEvent(new document.defaultView.Event('input', { bubbles: true }));
    expect(dirty).toHaveBeenCalledWith('direct');
    expect(inputs[3].disabled).toBe(false);
    inputs[3].value = '4444';
    expect(await save()).toBe(true);
    expect(app._hostInvoke).toHaveBeenCalledWith('local_direct_device_update', {
        id: 'profile', expected: endpoint, endpoint: { ...endpoint, tailscale: { ...endpoint.tailscale,
            derp_servers: [{ url: 'https://new.example', stun_port: 4444 }, endpoint.tailscale.derp_servers[1]] } },
    });
    expect(destroy).toHaveBeenCalledOnce();
});

it('targets the account row and keeps the old connection on conflict', async () => {
    const { app, save, inputs, endpoint, profile, device, destroy } = editor(true);
    app._workspaceServerRequest.mockRejectedValueOnce(Error('conflict'));
    inputs[4].value = 'https://replacement.example';
    expect(await save()).toBe(false);
    expect(device.direct_endpoint).toBe(endpoint);
    expect(destroy).not.toHaveBeenCalled();
    expect(await save()).toBe(true);
    expect(app._workspaceServerRequest).toHaveBeenCalledWith(profile, 'PUT', '/api/v1/devices/direct/abc',
        { expected: endpoint, endpoint: device.direct_endpoint });
    expect(device.direct_endpoint.tailscale.derp_servers[1]).not.toHaveProperty('cert_sha256');
});

it('rejects invalid ports before calling native code', async () => {
    const { app, save, inputs } = editor();
    inputs[5].value = '65536';
    expect(await save()).toBe(false);
    expect(app._hostInvoke).not.toHaveBeenCalled();
});

it('only stages matching tofu YAML until save', async () => {
    const { app, save, inputs, endpoint, dirty } = editor();
    const paste = fp => {
        document.querySelector('textarea').value = 'omt_direct:\n  identity_sha256: ' + fp
            + '\n  tailscale_derp:\n    node_key: ' + 'a'.repeat(64) + '\n    servers:\n      - url: txt://new.example';
        document.querySelector('details button').click();
    };
    paste('SHA256:' + 'B'.repeat(43));
    expect(dirty).not.toHaveBeenCalled();
    expect(inputs[2].value).toBe('txt://one.example');
    paste(endpoint.fingerprint);
    expect(dirty).toHaveBeenCalled();
    expect(app._hostInvoke).not.toHaveBeenCalled();
    expect(await save()).toBe(true);
    expect(app._hostInvoke.mock.calls[0][1].endpoint.tailscale.derp_servers[0].url).toBe('txt://new.example');
});
