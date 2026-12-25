// Osan panel: composer toolbar (attachments, permission mode, context meter,
// provider/model switch, slash commands), the docked layout, the chat list's
// search and running mark, export, and the behaviour settings.
import { describe, it, expect, vi } from 'vitest';
import { readSource } from '../helpers/source.js';
import { JSDOM } from 'jsdom';
import * as storeMod from '../../agent/store.js';
import * as providerMod from '../../agent/provider.js';
import * as coreMod from '../../agent/core.js';
import * as toolsMod from '../../agent/tools.js';
import * as permMod from '../../agent/perm.js';
import * as workspaceMod from '../../agent/workspace.js';
import * as mcpMod from '../../agent/mcp.js';
import * as markdownMod from '../../agent/markdown.js';

const panelSource = readSource('js/agent_panel.js');
const filesSource = readSource('js/files.js');

const PNG = 'iVBORw0KGgo=';

const PanelApp = new Function(`
  class PanelApp {
    constructor() {
      this._shellInfo = null;
      this.sessions = [];
      this.t = (key, vars) => {
        let out = key;
        for (const [k, v] of Object.entries(vars || {})) out += ' ' + k + '=' + String(v);
        return out;
      };
    }
    isNarrowViewport() { return false; }
    openSettingsTab() {}
    ${panelSource}
  }
  return PanelApp;
`)();

function makeApp({ profiles = null, width = 1280 } = {}) {
    const dom = new JSDOM(
        '<!doctype html><div id="terminalView" style="display:block"><div id="mainArea" style="display:flex">'
        + '<div id="terminalArea"><div id="terminal" style="display:block"></div>'
        + '<div id="terminalPlaceholder" style="display:none"></div>'
        + '<div id="agentView" class="agent-view" style="display:none"></div></div></div></div>'
        + '<button id="viewTabTerminal" class="active"></button><button id="viewTabFiles"></button>'
        + '<button id="viewTabAgent"></button>',
        { url: 'https://example.com' },
    );
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    globalThis.FileReader = dom.window.FileReader;
    globalThis.File = dom.window.File;
    globalThis.Blob = dom.window.Blob;
    globalThis.Event = dom.window.Event;
    globalThis.location = dom.window.location;
    Object.defineProperty(dom.window, 'innerWidth', { value: width, configurable: true });
    globalThis.__omtI18n = { omtModuleT: (inst, key, vars) => inst.t(key, vars) };
    dom.window.__omtAgentStore = storeMod;
    dom.window.__omtAgentProvider = providerMod;
    dom.window.__omtAgentCore = coreMod;
    dom.window.__omtAgentTools = toolsMod;
    dom.window.__omtAgentPerm = permMod;
    dom.window.__omtAgentWorkspace = workspaceMod;
    dom.window.__omtAgentMcp = mcpMod;
    dom.window.__omtAgentMarkdown = markdownMod;
    storeMod.saveProfiles(dom.window.localStorage, profiles || [
        { id: 'p-a', name: 'Alpha', protocol: 'openai', base_url: 'https://a.example.com/v1',
            model: 'a-large', models: [{ id: 'a-large', max_context: 200000 }, { id: 'a-small', max_context: 32000 }] },
        { id: 'p-b', name: 'Beta', protocol: 'anthropic', base_url: 'https://b.example.com',
            model: 'b-one', models: [{ id: 'b-one', max_context: 100000 }] },
    ]);
    const app = new PanelApp();
    app.showMessageGuard = vi.fn();
    app._agentRefreshSessionList = () => {};
    app._agentRefreshKeyState = async () => {};
    expect(app._agentEnsureInited()).toBe(true);
    return app;
}

// A harness double with the surface the panel uses.
function fakeHarness(over = {}) {
    const harness = {
        yolo: false, sessionYolo: false, messages: [], state: { running: false }, _steerQueue: [],
        profile: { id: 'p-a', name: 'Alpha', model: 'a-large' },
        scope: { mode: 'scoped', deviceIds: [], sessionIds: [] },
        setYolo: vi.fn((on) => { harness.yolo = !!on; }),
        setSessionYolo: vi.fn((on) => { harness.sessionYolo = on === true; }),
        setProfile: vi.fn((p) => { harness.profile = p; }),
        setScope: vi.fn((s) => { harness.scope = s; }),
        steer: vi.fn(),
        sendUserMessage: vi.fn(async () => ({ status: 'done' })),
        contextUsage: () => ({ used: 0, limit: 200000, percent: 0, measured: false, totals: { requests: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0 } }),
        compactNow: vi.fn(async () => ({ ok: true })),
        ...over,
    };
    return harness;
}

function openChat(app, harness, meta = {}) {
    app._agentState.harness = harness;
    app._agentState.sessionId = 'chat-1';
    app._agentState.sessionMeta = { id: 'chat-1', provider: 'p-a', model: 'a-large', ...meta };
    app._agentState.sessions = [app._agentState.sessionMeta];
    app._agentUpdateMeta = vi.fn(async (id, patch) => Object.assign(app._agentState.sessionMeta, patch));
    return harness;
}

const textFile = (name, body, type = 'text/plain') => new File([body], name, { type });

describe('composer attachments', () => {
    it('stages a text file and an image as chips, and removes one on request', async () => {
        const app = makeApp();
        await app._agentAddFiles([
            textFile('notes.md', '# hello'),
            new File([Uint8Array.from(atob(PNG), (c) => c.charCodeAt(0))], 'shot.png', { type: 'image/png' }),
        ]);
        const staged = app._agentState.attachments;
        expect(staged.map((a) => [a.kind, a.name, a.reading])).toEqual([
            ['file', 'notes.md', false], ['image', 'shot.png', false],
        ]);
        expect(staged[0].text).toBe('# hello');
        expect(staged[1]).toMatchObject({ media_type: 'image/png', data: PNG });
        const row = document.getElementById('agentAttachments');
        expect(row.hidden).toBe(false);
        expect(row.querySelectorAll('.agent-attach-chip')).toHaveLength(2);
        expect(row.querySelector('img.agent-attach-thumb').getAttribute('src')).toBe('data:image/png;base64,' + PNG);
        row.querySelector('.agent-attach-remove').click();
        expect(app._agentState.attachments.map((a) => a.name)).toEqual(['shot.png']);
    });

    it('turns down a binary file and an image type no provider takes, with a reason', async () => {
        const app = makeApp();
        await app._agentAddFiles([
            new File([new Uint8Array([0x50, 0x4b, 0x03, 0x04, 0x00, 0x00])], 'archive.zip', { type: 'application/zip' }),
            new File(['<svg/>'], 'icon.svg', { type: 'image/svg+xml' }),
        ]);
        expect(app._agentState.attachments).toEqual([]);
        expect(app.showMessageGuard).toHaveBeenCalledTimes(2);
        expect(app.showMessageGuard.mock.calls[0][0]).toContain('agent_attach_binary');
        expect(app.showMessageGuard.mock.calls[1][0]).toContain('agent_attach_image_type');
        expect(document.getElementById('agentAttachments').hidden).toBe(true);
    });

    it('caps the number of attachments per message', async () => {
        const app = makeApp();
        const files = Array.from({ length: coreMod.MAX_USER_ATTACHMENTS + 2 }, (_, i) => textFile('f' + i + '.txt', 'x'));
        await app._agentAddFiles(files);
        expect(app._agentState.attachments).toHaveLength(coreMod.MAX_USER_ATTACHMENTS);
        expect(app.showMessageGuard.mock.calls[0][0]).toContain('agent_attach_too_many');
    });

    it('attaches files pasted into the composer instead of pasting their name', () => {
        const app = makeApp();
        app._agentAddFiles = vi.fn(async () => {});
        const input = document.getElementById('agentInput');
        const paste = new window.Event('paste', { bubbles: true, cancelable: true });
        paste.clipboardData = { files: [textFile('a.txt', 'x')] };
        input.dispatchEvent(paste);
        expect(paste.defaultPrevented).toBe(true);
        expect(app._agentAddFiles).toHaveBeenCalledTimes(1);
        // Plain text pastes are left alone.
        const plain = new window.Event('paste', { bubbles: true, cancelable: true });
        plain.clipboardData = { files: [] };
        input.dispatchEvent(plain);
        expect(plain.defaultPrevented).toBe(false);
    });

    it('sends the staged attachments with the message and empties the composer', async () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness());
        app._agentWithSessionOperation = (op) => op();
        app._agentSettleMcpRevocations = () => {};
        app._agentEnsureSessionPersisted = async () => true;
        app._agentMaybeGenerateTitle = async () => {};
        await app._agentAddFiles([textFile('notes.md', '# hello')]);
        document.getElementById('agentInput').value = 'summarize this';
        await app._agentSend();
        expect(harness.sendUserMessage).toHaveBeenCalledWith('summarize this', {
            attachments: [{ kind: 'file', name: 'notes.md', text: '# hello' }],
        });
        expect(app._agentState.attachments).toEqual([]);
        expect(document.getElementById('agentInput').value).toBe('');
    });

    it('sends a message that is attachments only', async () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness());
        app._agentWithSessionOperation = (op) => op();
        app._agentSettleMcpRevocations = () => {};
        app._agentEnsureSessionPersisted = async () => true;
        app._agentMaybeGenerateTitle = async () => {};
        await app._agentAddFiles([textFile('log.txt', 'boom')]);
        await app._agentSend();
        expect(harness.sendUserMessage).toHaveBeenCalledTimes(1);
        expect(harness.sendUserMessage.mock.calls[0][0]).toBe('');
        expect(harness.sendUserMessage.mock.calls[0][1].attachments).toHaveLength(1);
    });
});

describe('images a model does not take', () => {
    const image = () => ({ id: 'i1', kind: 'image', name: 'a.png', media_type: 'image/png', data: PNG, reading: false });

    it('keeps the message in the composer and says why, with ways out', async () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness({ imageBlocker: () => ({ reason: 'images_unsupported', where: 'message', model: 'a-large' }) }));
        app._agentWithSessionOperation = (op) => op();
        app._agentSettleMcpRevocations = () => {};
        app._agentState.attachments = [image()];
        document.getElementById('agentInput').value = 'what is this?';
        await app._agentSend();
        expect(harness.sendUserMessage).not.toHaveBeenCalled();
        expect(document.getElementById('agentInput').value).toBe('what is this?');
        expect(app._agentState.attachments).toHaveLength(1);
        const box = document.querySelector('.agent-image-refusal');
        expect(box.textContent).toContain('agent_image_refused_message model=a-large');
        expect(box.textContent).toContain('agent_image_advice_message');
        box.querySelector('[data-action="remove"]').click();
        expect(app._agentState.attachments).toEqual([]);
        expect(document.querySelector('.agent-image-refusal')).toBeNull();
    });

    it('puts a message the provider refused back in the composer', () => {
        const app = makeApp();
        openChat(app, fakeHarness());
        app._agentOnTurnEnd({
            status: 'refused', reason: 'images_unsupported', where: 'message', model: 'a-large', error: 'no images here',
            withdrawn: [{ text: 'what is this?', attachments: [{ kind: 'image', name: 'a.png', media_type: 'image/png', data: PNG }] }],
        });
        expect(document.getElementById('agentInput').value).toBe('what is this?');
        expect(document.querySelectorAll('#agentAttachments .agent-attach-chip')).toHaveLength(1);
        expect(document.querySelector('.agent-image-refusal').textContent).toContain('no images here');
    });

    it('goes on without earlier images only when the user chooses to', () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness({ setOmitImages: vi.fn() }));
        app._agentShowImageRefusal({ reason: 'images_unsupported', where: 'history', model: 'a-large' });
        expect(harness.setOmitImages).not.toHaveBeenCalled();
        document.querySelector('[data-action="omit"]').click();
        expect(harness.setOmitImages).toHaveBeenCalledWith(true);
        expect(app._agentUpdateMeta).toHaveBeenCalledWith('chat-1', { omit_images: true });
    });

    it('records on the model that it takes no images', () => {
        const app = makeApp();
        app._agentRememberNoVision('p-a', 'a-small');
        const models = storeMod.loadProfiles(localStorage).find((p) => p.id === 'p-a').models;
        expect(models.map((m) => m.vision)).toEqual([undefined, false]);
    });
});

describe('transcript: attachments and reasoning', () => {
    it('replays attachments as chips, not as the text they travel in', () => {
        const app = makeApp();
        app._agentRenderTranscript([
            { role: 'user', blocks: [
                { type: 'image', media_type: 'image/png', data: PNG, name: 'shot.png' },
                { type: 'text', text: coreMod.attachedFileText('notes.md', 'SECRET-BODY') },
                { type: 'text', text: 'what do you see?' },
            ] },
            { role: 'assistant', blocks: [
                { type: 'thinking', text: 'the user sent a screenshot', origin: 'p-a' },
                { type: 'text', text: 'A terminal.' },
            ] },
        ]);
        const transcript = document.getElementById('agentTranscript');
        const chips = transcript.querySelectorAll('.agent-msg-attachments .agent-attach-chip');
        expect([...chips].map((c) => c.querySelector('.agent-attach-name').textContent)).toEqual(['shot.png', 'notes.md']);
        expect(transcript.textContent).not.toContain('SECRET-BODY');
        const bubbles = [...transcript.querySelectorAll('.agent-msg-user:not(.agent-msg-attachments) .agent-msg-body')];
        expect(bubbles.map((b) => b.textContent)).toEqual(['what do you see?']);
        const thinking = transcript.querySelector('details.agent-thinking');
        expect(thinking.open).toBe(false);
        expect(thinking.querySelector('.agent-thinking-body').textContent).toBe('the user sent a screenshot');
        // Reasoning sits before the reply it led to.
        const order = [...transcript.children].map((n) => n.className);
        expect(order.indexOf('agent-thinking')).toBeLessThan(order.findIndex((c) => c.includes('agent-msg-assistant')));
    });

    it('never renders an image whose stored data is not plain base64', () => {
        const app = makeApp();
        app._agentRenderTranscript([{ role: 'user', blocks: [
            { type: 'image', media_type: 'image/png', data: '" onerror="alert(1)', name: 'x.png' },
            { type: 'text', text: 'hi' },
        ] }]);
        expect(document.querySelector('#agentTranscript img')).toBeNull();
        expect(document.querySelector('#agentTranscript .agent-attach-name').textContent).toBe('x.png');
    });

    it('shows a live user message with its attachments', () => {
        const app = makeApp();
        app._agentRenderTranscript([]);
        app._agentAppendUserLive('', [{ type: 'text', text: coreMod.attachedFileText('a.log', 'x') }, { type: 'text', text: '' }]);
        const transcript = document.getElementById('agentTranscript');
        expect(transcript.querySelectorAll('.agent-attach-chip')).toHaveLength(1);
        expect(transcript.querySelectorAll('.agent-msg-user:not(.agent-msg-attachments)')).toHaveLength(0);
    });
});

describe('permission mode', () => {
    it('shows the mode and lists the three choices', () => {
        const app = makeApp();
        openChat(app, fakeHarness());
        app._agentRenderPermPill();
        const pill = document.getElementById('agentPermBtn');
        expect(pill.dataset.mode).toBe('ask');
        pill.click();
        const items = [...document.querySelectorAll('#agentPopover .agent-popover-item')];
        expect(items.map((i) => i.dataset.mode)).toEqual(['ask', 'chat', 'all']);
        expect(items[0].getAttribute('aria-checked')).toBe('true');
        pill.click();   // the button toggles
        expect(document.getElementById('agentPopover')).toBeNull();
    });

    it('auto-approves one chat after a confirmation, without the global flag', async () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness());
        app._agentModal = vi.fn(async () => true);
        expect(await app._agentSetPermMode('chat')).toBe(true);
        expect(app._agentModal).toHaveBeenCalledTimes(1);
        expect(app._agentModal.mock.calls[0][0]).toBe('agent_yolo_chat_confirm_title');
        expect(harness.setSessionYolo).toHaveBeenCalledWith(true);
        expect(harness.setYolo).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_agent_yolo')).not.toBe('1');
        expect(app._agentState.sessionMeta.yolo).toBe(true);
        expect(document.getElementById('agentPermBtn').dataset.mode).toBe('chat');
        // Back to asking needs no confirmation.
        expect(await app._agentSetPermMode('ask')).toBe(true);
        expect(app._agentModal).toHaveBeenCalledTimes(1);
        expect(harness.sessionYolo).toBe(false);
        expect(app._agentState.sessionMeta.yolo).toBe(false);
    });

    it('changes nothing when the confirmation is declined', async () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness());
        app._agentModal = vi.fn(async () => false);
        expect(await app._agentSetPermMode('all')).toBe(false);
        expect(harness.setYolo).not.toHaveBeenCalled();
        expect(harness.setSessionYolo).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_agent_yolo')).not.toBe('1');
        expect(app._agentUpdateMeta).not.toHaveBeenCalled();
    });

    it('switches from all chats to this chat by clearing the global flag', async () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_yolo', '1');
        const harness = openChat(app, fakeHarness({ yolo: true }));
        app._agentModal = vi.fn(async () => true);
        expect(app._agentPermMode()).toBe('all');
        await app._agentSetPermMode('chat');
        expect(localStorage.getItem('omt_agent_yolo')).toBe('0');
        expect(harness.setYolo).toHaveBeenCalledWith(false);
        expect(harness.sessionYolo).toBe(true);
    });
});

describe('provider and model switch in the composer', () => {
    it('lists the models of every provider', () => {
        const app = makeApp();
        const options = [...document.getElementById('agentModelSelect').options].map((o) => o.textContent);
        expect(options).toEqual(['Alpha/a-large', 'Alpha/a-small', 'Beta/b-one']);
        expect(app._agentSelectedModel()).toBe('a-large');
        expect(app._agentSelectedProfileId()).toBe('p-a');
    });

    it('moves the open chat to another provider and remembers it with the chat', () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness());
        const select = document.getElementById('agentModelSelect');
        select.value = app._agentModelOptionValue('p-b', 'b-one');
        select.dispatchEvent(new window.Event('change'));
        expect(app._agentState.activeProfileId).toBe('p-b');
        expect(localStorage.getItem('omt_agent_active_profile')).toBe('p-b');
        expect(harness.setProfile).toHaveBeenCalledTimes(1);
        expect(harness.setProfile.mock.calls[0][0]).toMatchObject({ id: 'p-b', model: 'b-one' });
        expect(app._agentUpdateMeta).toHaveBeenCalledWith('chat-1', { provider: 'p-b', model: 'b-one' });
    });

    it('reopens a chat on the model it was using', () => {
        const app = makeApp();
        const profile = app._agentProfileForMeta({ provider: 'p-a', model: 'a-small' });
        expect(profile.model).toBe('a-small');
        expect(storeMod.loadProfiles(localStorage).find((p) => p.id === 'p-a').model).toBe('a-small');
        // A model the provider no longer lists leaves the selection alone.
        expect(app._agentProfileForMeta({ provider: 'p-a', model: 'gone' }).model).toBe('a-small');
        expect(app._agentProfileForMeta({ provider: 'p-zzz', model: 'x' })).toBeNull();
    });
});

describe('context meter', () => {
    it('shows how full the context is and warns as it fills', () => {
        const app = makeApp();
        const usage = { used: 146000, limit: 200000, percent: 73, measured: true, totals: { requests: 4, input_tokens: 300000, output_tokens: 2000, cache_read_tokens: 250000 } };
        openChat(app, fakeHarness({ contextUsage: () => usage }));
        app._agentRenderContextMeter();
        const btn = document.getElementById('agentCtxBtn');
        expect(btn.querySelector('.agent-ctx-text').textContent).toBe('73%');
        expect(btn.querySelector('.agent-ctx-fill').style.width).toBe('73%');
        expect(btn.classList.contains('is-warn')).toBe(true);
        usage.percent = 93;
        app._agentRenderContextMeter();
        expect(btn.classList.contains('is-danger')).toBe(true);
        expect(btn.classList.contains('is-warn')).toBe(false);
        btn.click();
        const pop = document.getElementById('agentPopover');
        expect(pop.textContent).toContain('146k / 200k (93%)');
        expect(pop.textContent).toContain('agent_ctx_tokens_cached');
        expect(pop.querySelector('#agentCompactBtn').disabled).toBe(false);
    });

    it('summarizes on request and redraws what the model now has', async () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness());
        harness.compactNow = vi.fn(async () => {
            harness.messages = [{ role: 'user', blocks: [{ type: 'text', text: '[session history summary] x' }] }];
            return { ok: true };
        });
        expect(await app._agentCompactNow()).toBe(true);
        const transcript = document.getElementById('agentTranscript');
        expect(transcript.textContent).toContain('agent_compact_done');
        harness.compactNow = vi.fn(async () => ({ ok: false, reason: 'nothing' }));
        expect(await app._agentCompactNow()).toBe(false);
        expect(transcript.textContent).toContain('agent_compact_nothing');
    });
});

describe('slash commands', () => {
    it('offers matching commands while a command is being typed', () => {
        const app = makeApp();
        const input = document.getElementById('agentInput');
        const menu = document.getElementById('agentSlashMenu');
        input.value = '/';
        input.dispatchEvent(new window.Event('input'));
        expect(menu.hidden).toBe(false);
        expect(menu.querySelectorAll('.agent-slash-item').length).toBe(app._agentSlashCommands().length);
        input.value = '/co';
        input.dispatchEvent(new window.Event('input'));
        expect([...menu.querySelectorAll('code')].map((c) => c.textContent)).toEqual(['/compact']);
        // A finished command, ordinary text and a goal with its text need no menu.
        for (const value of ['/compact', 'hello /co', '/goal ship the release today']) {
            input.value = value;
            input.dispatchEvent(new window.Event('input'));
            expect(menu.hidden, value).toBe(true);
        }
    });

    it('moves through the menu with the arrow keys and applies with Enter', () => {
        const app = makeApp();
        app._agentSend = vi.fn(async () => {});
        const input = document.getElementById('agentInput');
        input.value = '/goal';
        input.dispatchEvent(new window.Event('input'));
        const key = (name) => {
            const ev = new window.KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true });
            input.dispatchEvent(ev);
            return ev;
        };
        expect(key('ArrowDown').defaultPrevented).toBe(true);
        expect(document.querySelector('.agent-slash-item.is-active code').textContent).toBe('/goal status');
        key('Enter');
        expect(input.value).toBe('/goal status');
        expect(app._agentSend).toHaveBeenCalledTimes(1);
        expect(document.getElementById('agentSlashMenu').hidden).toBe(true);
    });

    it('fills in a command that takes text without sending it', () => {
        const app = makeApp();
        app._agentSend = vi.fn(async () => {});
        app._agentApplySlashCommand(app._agentSlashCommands().find((c) => c.name === '/goal '));
        expect(document.getElementById('agentInput').value).toBe('/goal ');
        expect(app._agentSend).not.toHaveBeenCalled();
    });

    it('answers /status and /help in the transcript without a model call', async () => {
        const app = makeApp();
        const harness = openChat(app, fakeHarness());
        const clear = vi.fn();
        expect(await app._agentRunSlashCommand('/status', harness, clear)).toBe(true);
        expect(await app._agentRunSlashCommand('/help', harness, clear)).toBe(true);
        expect(await app._agentRunSlashCommand('/goal status', harness, clear)).toBe(false);
        expect(await app._agentRunSlashCommand('restart nginx', harness, clear)).toBe(false);
        expect(clear).toHaveBeenCalledTimes(2);
        const notices = [...document.querySelectorAll('#agentTranscript .agent-notice')].map((n) => n.textContent);
        expect(notices[0]).toContain('model=Alpha/a-large');
        expect(notices[1]).toContain('/compact');
        expect(harness.sendUserMessage).not.toHaveBeenCalled();
    });
});

describe('docked beside the terminal', () => {
    it('opens as a column of the main area and leaves the terminal alone', () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_placement', 'dock');
        const resized = vi.fn();
        window.addEventListener('resize', resized);
        app.switchAgentView(true);
        const view = document.getElementById('agentView');
        expect(document.body.classList.contains('agent-docked')).toBe(true);
        expect(document.body.classList.contains('agent-mode')).toBe(false);
        expect(view.parentNode.id).toBe('mainArea');
        expect(view.style.display).toBe('flex');
        expect(document.getElementById('terminal').style.display).toBe('block');
        expect(document.getElementById('viewTabTerminal').classList.contains('active')).toBe(true);
        expect(document.getElementById('viewTabAgent').classList.contains('is-docked')).toBe(true);
        expect(document.body.style.getPropertyValue('--osan-dock-width')).toBe('440px');
        expect(view.querySelector('.agent-dock-resize')).toBeTruthy();
        expect(resized).toHaveBeenCalled();
        expect(app._agentCompactLayout()).toBe(true);
        app.switchAgentView(false);
        expect(document.body.classList.contains('agent-docked')).toBe(false);
        expect(view.style.display).toBe('none');
        expect(app._agentDocked).toBe(false);
    });

    it('toggles between docked and full page from the header button', () => {
        const app = makeApp();
        app.switchAgentView(true);
        expect(document.body.classList.contains('agent-mode')).toBe(true);
        const btn = (name) => document.querySelector(`#agentPlacement [data-placement="${name}"]`);
        expect(btn('page').getAttribute('aria-pressed')).toBe('true');
        btn('dock').click();
        expect(document.body.classList.contains('agent-docked')).toBe(true);
        expect(document.body.classList.contains('agent-mode')).toBe(false);
        expect(localStorage.getItem('omt_agent_placement')).toBe('dock');
        expect(document.getElementById('agentBackBtn').textContent).toBe('agent_dock_close');
        btn('page').click();
        expect(document.body.classList.contains('agent-docked')).toBe(false);
        expect(document.body.classList.contains('agent-mode')).toBe(true);
        expect(localStorage.getItem('omt_agent_placement')).toBe('page');
    });

    it('stays full page where there is no room, and in the separate Osan window', () => {
        const narrow = makeApp({ width: 700 });
        localStorage.setItem('omt_agent_placement', 'dock');
        expect(narrow._agentDockAllowed()).toBe(false);
        narrow.switchAgentView(true);
        expect(document.body.classList.contains('agent-mode')).toBe(true);
        expect(document.querySelector('#agentPlacement [data-placement="dock"]').disabled).toBe(true);
        const mobile = makeApp();
        mobile.isMobile = true;
        expect(mobile._agentDockAllowed()).toBe(false);
    });

    it('keeps the dock open when the terminal area changes view, and the tab closes it', () => {
        const app = makeApp();
        app._agentDocked = true;
        app.switchAgentView = vi.fn();
        const body = /    switchView\(view\) \{([\s\S]*?)\n        const termEl = /.exec(filesSource)[1];
        const run = new Function('view', body + '\nreturn "fell through";');
        app._hideTerminalSelectionOverlay = () => {};
        app._cancelFileLongPress = () => {};
        app._filesPanelOpen = true;
        expect(run.call(app, 'terminal')).toBe('fell through');
        expect(app.switchAgentView).not.toHaveBeenCalled();
        run.call(app, 'agent');
        expect(app.switchAgentView).toHaveBeenCalledWith(false);
        app._agentDocked = false;
        app.switchAgentView.mockClear();
        run.call(app, 'terminal');
        expect(app.switchAgentView).toHaveBeenCalledWith(false);
    });

    it('opens beside a session the user picked and adds it to the chat scope', async () => {
        const app = makeApp();
        localStorage.setItem('omt_agent_enabled', '1');
        app.sessions = [{ id: 'sess-9', name: 'prod  db' }];
        const harness = openChat(app, fakeHarness());
        expect(app._agentCanAskFromSession()).toBe(true);
        expect(await app.openAgentForSession('sess-9')).toBe(true);
        expect(document.body.classList.contains('agent-docked')).toBe(true);
        expect(harness.setScope).toHaveBeenCalledWith({ mode: 'scoped', deviceIds: [], sessionIds: ['sess-9'] });
        expect(document.getElementById('agentInput').value).toBe('agent_ask_session_prefill name=prod db id=sess-9');
        // Asking again does not add the session twice or overwrite a draft.
        document.getElementById('agentInput').value = 'my draft';
        await app.openAgentForSession('sess-9');
        expect(harness.setScope).toHaveBeenCalledTimes(1);
        expect(document.getElementById('agentInput').value).toBe('my draft');
    });

    it('offers no session entry while Osan is off or lives in its own window', async () => {
        const app = makeApp();
        expect(app._agentCanAskFromSession()).toBe(false);
        expect(await app.openAgentForSession('sess-9')).toBe(false);
        localStorage.setItem('omt_agent_enabled', '1');
        app._shellInfo = { desktop_shell: true, agent_window: true };
        expect(app._agentCanAskFromSession()).toBe(false);
        // The user chose the dock instead of the shell's Osan window.
        localStorage.setItem('omt_agent_placement', 'dock');
        expect(app._agentCanAskFromSession()).toBe(true);
        app._shellInfo = { mobile_shell: true };
        expect(app._agentCanAskFromSession()).toBe(false);
    });
});

describe('chat list', () => {
    function listApp(count = 3) {
        const app = makeApp();
        app._agentState.sessions = Array.from({ length: count }, (_, i) => ({
            id: 'c' + i, title: 'chat ' + i, preview: 'p', updated_at: 1000 + i, model: 'a-large',
        }));
        return app;
    }

    it('marks the chat that is running and the chats on auto-approve', () => {
        const app = listApp();
        app._agentState.sessions[1].yolo = true;
        app._agentState.sessionId = 'c2';
        app._agentState.running = true;
        app._agentRenderSessionList();
        const rows = [...document.querySelectorAll('.agent-session-row')];
        const running = rows.filter((r) => r.querySelector('.osan-session-running'));
        expect(running.map((r) => r.dataset.sessionId)).toEqual(['c2']);
        const auto = rows.filter((r) => r.querySelector('.osan-session-chip.is-auto'));
        expect(auto.map((r) => r.dataset.sessionId)).toEqual(['c1']);
    });

    it('shows chats found by their content with the matching excerpt', () => {
        const app = listApp();
        const search = document.getElementById('agentSessionSearch');
        search.value = 'nginx';
        app._agentRenderSessionList();
        expect(document.querySelectorAll('.agent-session-row')).toHaveLength(0);
        app._agentState.searchHits = { query: 'nginx', byId: new Map([['c1', '…restart the nginx service']]) };
        app._agentRenderSessionList();
        const rows = [...document.querySelectorAll('.agent-session-row')];
        expect(rows.map((r) => r.dataset.sessionId)).toEqual(['c1']);
        expect(rows[0].querySelector('.agent-session-preview.is-search-hit').textContent).toBe('…restart the nginx service');
        // Hits of an earlier query do not leak into the next one.
        search.value = 'redis';
        app._agentRenderSessionList();
        expect(document.querySelectorAll('.agent-session-row')).toHaveLength(0);
    });

    it('searches stored chats after a pause in typing and drops a stale answer', async () => {
        vi.useFakeTimers();
        try {
            const app = listApp();
            const search = document.getElementById('agentSessionSearch');
            let release;
            app._agentStore = { searchMessages: vi.fn(() => new Promise((resolve) => { release = resolve; })) };
            search.value = 'ng';
            search.dispatchEvent(new window.Event('input'));
            await vi.advanceTimersByTimeAsync(300);
            expect(app._agentStore.searchMessages).toHaveBeenCalledWith('ng');
            search.value = 'ngi';
            release([{ session_id: 'c0', snippet: 'old' }]);
            await vi.advanceTimersByTimeAsync(0);
            expect(app._agentState.searchHits || null).toBeNull();
            search.value = 'x';
            search.dispatchEvent(new window.Event('input'));
            await vi.advanceTimersByTimeAsync(300);
            expect(app._agentStore.searchMessages).toHaveBeenCalledTimes(1);
        } finally {
            vi.useRealTimers();
        }
    });

    it('shows more than the first fifty chats on request', () => {
        const app = listApp(120);
        app._agentRenderSessionList();
        expect(document.querySelectorAll('.agent-session-row')).toHaveLength(50);
        const more = document.querySelector('.agent-session-more');
        expect(more.textContent).toBe('agent_show_more_chats n=70');
        more.click();
        expect(document.querySelectorAll('.agent-session-row')).toHaveLength(100);
        document.querySelector('.agent-session-more').click();
        expect(document.querySelectorAll('.agent-session-row')).toHaveLength(120);
        expect(document.querySelector('.agent-session-more')).toBeNull();
    });
});

describe('export and behaviour settings', () => {
    it('writes the stored conversation as Markdown', () => {
        const app = makeApp();
        const md = app._agentTranscriptMarkdown({ title: 'Deploy check' }, [
            { kind: 'session_meta', payload: {} },
            { kind: 'message', ts: 0, payload: { role: 'user', blocks: [
                { type: 'image', media_type: 'image/png', data: PNG, name: 'shot.png' },
                { type: 'text', text: coreMod.attachedFileText('notes.md', 'BODY') },
                { type: 'text', text: 'check the box' },
            ] } },
            { kind: 'message', ts: 0, payload: { role: 'assistant', blocks: [
                { type: 'text', text: 'On it.' },
                { type: 'tool_use', id: 't', name: 'terminal_exec', input: { command: 'echo ```' } },
            ] } },
            { kind: 'message', ts: 0, payload: { role: 'user', blocks: [
                { type: 'tool_result', tool_use_id: 't', content: 'ok' },
            ] } },
            { kind: 'message', ts: 0, payload: { role: 'user', blocks: [
                { type: 'text', text: '[interrupted] The previous run stopped here' },
            ] } },
        ]);
        expect(md.startsWith('# Deploy check\n')).toBe(true);
        expect(md).toContain('## agent_export_you\n\ncheck the box');
        expect(md).toContain('## Osan\n\nOn it.');
        expect(md).toContain('*agent_export_attached name=shot.png*');
        expect(md).toContain('*agent_export_attached name=notes.md*');
        expect(md).not.toContain(PNG);
        expect(md).not.toContain('BODY');
        expect(md).toContain('**terminal_exec**');
        // A fence inside the payload cannot end the block around it.
        expect(md).toContain('````\n{\n  "command": "echo ```"\n}\n````');
        expect(md).toContain('> [interrupted] The previous run stopped here');
    });

    it('has nothing to export for a chat that was never sent', async () => {
        const app = makeApp();
        expect(await app._agentExportCurrentSession()).toBe(false);
        expect(app.showMessageGuard).toHaveBeenCalledWith('agent_export_empty');
    });

    it('keeps the step budget and standing instructions, and applies them to the open chat', () => {
        const app = makeApp();
        expect(app._agentBehavior()).toEqual({
            maxIterations: null,
            maxDurationMin: 0,
            maxRunTokensK: 0,
            injectClock: true,
            instructions: '',
            customPrompt: null,
        });
        const harness = openChat(app, fakeHarness({ config: { maxIterations: 48, customPrompt: null } }));
        expect(app._agentSaveBehavior({ steps: '80', instructions: '  answer in English  ' })).toBe(true);
        expect(app._agentBehavior().maxIterations).toBe(80);
        expect(app._agentBehavior().customPrompt).toContain('answer in English');
        expect(harness.config.maxIterations).toBe(80);
        expect(harness.config.customPrompt).toContain('Standing instructions from the user');
        // No 1000 cap: large values and 0 (unlimited) are preserved; negative/blank reverts to default.
        expect(app._agentSaveBehavior({ steps: '2500' })).toBe(true);
        expect(app._agentBehavior().maxIterations).toBe(2500);
        expect(harness.config.maxIterations).toBe(2500);
        expect(app._agentSaveBehavior({ steps: '0' })).toBe(true);
        expect(app._agentBehavior().maxIterations).toBe(0);
        expect(harness.config.maxIterations).toBe(0);
        app._agentSaveBehavior({ steps: '-1', instructions: '' });
        expect(localStorage.getItem('omt_agent_max_steps')).toBeNull();
        expect(localStorage.getItem('omt_agent_instructions')).toBeNull();
        expect(harness.config.maxIterations).toBe(coreMod.MAX_ITERATIONS);
        expect(harness.config.customPrompt).toBeNull();
    });

    it('offers both in Settings and saves on change', () => {
        const app = makeApp();
        const host = document.createElement('div');
        document.body.appendChild(host);
        app._agentRenderBehaviorSection(host);
        const steps = host.querySelector('#agentMaxSteps');
        const text = host.querySelector('#agentInstructions');
        expect(steps.placeholder).toBe(String(coreMod.MAX_ITERATIONS));
        steps.value = '120';
        steps.dispatchEvent(new window.Event('change'));
        text.value = 'staging hosts are stg-*';
        text.dispatchEvent(new window.Event('change'));
        expect(localStorage.getItem('omt_agent_max_steps')).toBe('120');
        expect(localStorage.getItem('omt_agent_instructions')).toBe('staging hosts are stg-*');
        expect(host.querySelector('#agentBehaviorStatus').textContent).toBe('agent_behavior_saved');
    });
});

describe('provider setup', () => {
    const open = (app) => {
        const host = document.createElement('div');
        host.id = 'settingsContent';
        document.body.appendChild(host);
        app._agentRenderAgentSettingsInto(host);
        return host;
    };

    it('starts an empty chat with choosing a provider, and carries the choice to the form', () => {
        const app = makeApp();
        storeMod.saveProfiles(localStorage, []);
        app._agentState.activeProfileId = null;
        app.openSettingsTab = vi.fn();
        app._agentRenderTranscript([]);
        const chips = [...document.querySelectorAll('.agent-setup-card .osan-preset-chip')];
        chips.find((c) => c.textContent === 'DeepSeek').click();
        expect(app.openSettingsTab).toHaveBeenCalledWith('agent');
        open(app);
        expect(document.getElementById('agentProfileBaseUrl').value).toBe('https://api.deepseek.com/v1');
        expect(document.getElementById('agentKeyLink').href).toBe('https://platform.deepseek.com/api_keys');
        expect(document.getElementById('agentProviderTarget').textContent).toContain('https://api.deepseek.com');
        expect(document.getElementById('agentProfileAdvanced').open).toBe(false);
        expect(document.getElementById('agentProfileAdvanced').contains(document.getElementById('agentProfileBaseUrl'))).toBe(true);
        expect(document.getElementById('agentProfileAdvanced').contains(document.getElementById('agentProfileApiKey'))).toBe(false);
    });

    it('lists the provider models and adds the ticked ones with their limits', async () => {
        const app = makeApp();
        open(app);
        document.querySelector('.osan-provider-card').click();
        globalThis.fetch = vi.fn(async () => new Response(JSON.stringify({ data: [
            { id: 'z-new', context_length: 64000, architecture: { input_modalities: ['text', 'image'] } }, { id: 'a-large' },
        ] })));
        await app._agentFetchModels();
        expect(String(fetch.mock.calls[0][0])).toBe('https://a.example.com/v1/models');
        const boxes = [...document.querySelectorAll('#agentModelCatalog input[type=checkbox]')];
        expect(boxes.map((b) => [b.value, b.checked])).toEqual([['a-large', true], ['z-new', false]]);
        boxes[1].checked = true;
        boxes[1].dispatchEvent(new window.Event('change'));
        expect(app._agentReadModelRows().find((m) => m.id === 'z-new')).toMatchObject({ max_context: 64000, vision: true });
    });

    it('keeps a browser key in memory, bound to its provider, unless told to keep it for the tab', async () => {
        const app = makeApp();
        const [a, b] = storeMod.loadProfiles(localStorage);
        globalThis.sessionStorage = window.sessionStorage;
        expect(await app._agentSaveProviderSecret(a, 'EXAMPLE', 'https://a.example.com')).toBe(true);
        expect(app._agentDirectKeyFor(a)).toBe('EXAMPLE');
        expect(app._agentDirectKeyFor(b)).toBeNull();
        expect(app._agentDirectKeyFor({ ...a, base_url: 'https://elsewhere.example.com' })).toBeNull();
        expect(sessionStorage.length).toBe(0);
        expect(JSON.stringify({ ...localStorage })).not.toContain('EXAMPLE');
        // Switching the chat's provider takes the key away with it.
        const harness = openChat(app, fakeHarness({ _directApiKey: 'EXAMPLE' }));
        app._agentApplyProfile(harness, b);
        expect(harness._directApiKey).toBeNull();
        app._agentSetTabKey(a.id, 'EXAMPLE', 'https://a.example.com', true);
        app._agentTabKeyMap = null;
        expect(app._agentDirectKeyFor(a)).toBe('EXAMPLE');
        app._agentSetTabKey(a.id, null);
        expect(sessionStorage.length).toBe(0);
    });

    it('tests the key and the model apart', async () => {
        const app = makeApp();
        open(app);
        document.querySelector('.osan-provider-card').click();
        const status = () => document.getElementById('agentSettingsStatus').textContent;
        globalThis.fetch = vi.fn(async (url) => (String(url).endsWith('/models') ? new Response('{}')
            : new Response('{"error":"no such model"}', { status: 404 })));
        await app._agentTestProfileConnection();
        expect(status()).toContain('no such model');
        expect(status()).toContain('agent_advice_not_found');
        globalThis.fetch = vi.fn(async () => new Response('', { status: 401 }));
        await app._agentTestProfileConnection();
        expect(fetch).toHaveBeenCalledTimes(1);
        expect(status()).toContain('agent_advice_key');
        globalThis.fetch = vi.fn(async (url) => (String(url).endsWith('/models') ? new Response('{}')
            : new Response('data: {"choices":[{"delta":{"content":"ok"}}]}\n\n')));
        await app._agentTestProfileConnection();
        expect(status()).toContain('osan_test_model_ok model=a-large');
    });
});
