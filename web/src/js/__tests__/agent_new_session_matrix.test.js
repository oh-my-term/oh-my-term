// @vitest-environment jsdom
import { describe, it, expect, onTestFinished } from 'vitest';
import { sessionHttp } from './helpers/session_http.js';
import { replyJson } from './helpers/local_http.js';
import { AcpSessionView } from '../acp_view.js';

const deviceId = 'dev-a';
const client = { device_id: deviceId, client_key: 'key-a', device_name: 'Alpha', client_os: 'linux', client_version: '5.10.4' };

const agents = [
    { id: 'claude', name: 'Claude Code', source: 'adapter', providerAgents: ['claude-code'] },
    { id: 'codex', name: 'Codex', source: 'adapter', providerAgents: ['codex'] },
    { id: 'antigravity', name: 'Antigravity', source: 'native', providerAgents: ['antigravity'] },
    { id: 'pi', name: 'Pi', source: 'adapter', providerAgents: ['pi'] },
    { id: 'opencode', name: 'OpenCode', source: 'native', providerAgents: ['opencode'] },
    { id: 'qoder', name: 'Qoder', source: 'native', providerAgents: ['qodercli'] },
];

describe('New ACP session matrix from a running agent', () => {
    it.each(agents)('creates a fresh $id session from the running + button', async ({ id: agent }) => {
        const cwd = `/repo/${agent}`;
        const providerId = `provider-${agent}`;
        const originalSessionId = `${deviceId}~acp-original-${agent}`;

        const { app, window: appWindow, document: appDocument, routes } = await sessionHttp([client]);

        const device = { id: deviceId, name: 'Alpha', relay_node_id: 0, connected: true };
        const devices = response => replyJson(response, { devices: [device] });
        routes.set('GET /api/v1/devices', [devices, devices, devices]);
        await app.fetchDevices(false);
        const catalog = {
            sessions: [],
            acp_agents: agents.map(({ id, name, source }) => ({ id, name, source, available: true })),
            llm_providers: agents.map(({ id, providerAgents }) => ({
                id: `provider-${id}`, name: id, default_model: 'test-model', agents: providerAgents,
            })),
        };
        const mux = app._getOrCreateDeviceMux(app._deviceViewerTarget(deviceId));
        onTestFinished(() => mux.destroy());
        const operations = [];
        app._requestDeviceCatalog = async (_target, operation) => {
            if (!operation || operation.op === 'set_acp_policy') return catalog;
            operations.push(operation);
            return { ...catalog, sessions: [{ ...operation, created_ms: 1, updated_ms: 1, status: 'starting' }] };
        };
        app._applyDeviceCatalogPush(mux, catalog);
        app._listDeviceAcpSessions = async () => ({ sessions: [] });
        app._localCreateStorageWritable = async () => true;
        app.fetchSessions = async () => {};
        const connections = [];
        app.connectTerminal = id => connections.push(id);

        const originalSession = { id: originalSessionId, device_id: deviceId, session_kind: 'acp',
            agent_id: agent, status: 'running', cwd };
        app.sessions = [originalSession];
        app.currentSessionId = originalSessionId;
        const host = document.createElement('div');
        let opening;
        const sent = [];
        const view = new AcpSessionView(host, {
            sessionId: originalSessionId,
            session: { ...originalSession, provider_id: providerId, agent_state: 'thinking' },
            sendCommand: command => sent.push(command),
            openNewAgentSession: (device, options) => { opening = app.openNewSessionDialog(device, options); },
        });
        onTestFinished(() => view.destroy());
        view.items.push({ kind: 'user', text: 'old private question' });
        view.render();

        view.newSessionBtn.click();
        await opening;
        expect(appDocument.getElementById('newSessionModal').style.display).toBe('flex');
        expect(appDocument.getElementById('newAcpAgentSelect').value).toBe(agent);
        expect(appDocument.getElementById('newAcpProvider').value).toBe(providerId);
        expect(appDocument.getElementById('newAcpCwd').value).toBe(cwd);
        expect(appDocument.getElementById('newAcpInitialPrompt').value).toBe('');
        expect(app._nsAcpResume?.selected).toBeFalsy();
        await app.createSession();
        expect(appDocument.getElementById('newSessionError').textContent).toBe('');
        expect(operations).toMatchObject([{ op: 'reserve', agent_id: agent, cwd }]);
        expect(connections).toHaveLength(1);
        const [newSessionId] = connections;
        expect(newSessionId).toBe(deviceId + '~' + operations[0].id);
        expect(newSessionId).not.toBe(originalSessionId);
        const intent = JSON.parse(appWindow.localStorage.getItem('terminalPendingCreates'))[newSessionId];
        expect(intent).toMatchObject({ cmd: '__omt_acp__', deviceId, cwd });
        const args = JSON.parse(intent.args);
        expect(args).toMatchObject({ agent_id: agent, provider_id: providerId, initial_prompt: '' });
        expect(args.resume_session_id).toBeUndefined();
        expect(args.fork_session).toBeUndefined();
        expect(intent.args).not.toContain('old private question');
        expect(sent).toEqual([]);
        expect(app.sessions).toContain(originalSession);
        expect(view.agentState).toBe('thinking');
        expect(view.items[0].text).toBe('old private question');
    });
});
