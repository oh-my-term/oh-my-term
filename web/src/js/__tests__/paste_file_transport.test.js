import { setTimeout as delay } from 'node:timers/promises';
import { describe, expect, it } from 'vitest';
import { appDom } from './helpers/app_dom.js';
import { replyJson } from './helpers/local_http.js';
import { fileSession, readFileOp, readUpload, replyFileOp, replyUpload } from './helpers/paste_transport.js';

it.each([true, false])('pins operations and input to the original session (bracketed=%s)', async bracketed => {
    const { app, entry, transport, window, document, connect } = await fileSession({ bracketed });
    const other = await connect(app, { sessionId: 'other' });
    const files = ['a file.pdf', 'b\nline.zip'].map(name => ({
        file: new window.File([name], name), mime: 'application/octet-stream',
    }));
    app._pasteClipboardFiles(entry, files);
    const dir = await readFileOp(app, transport, 0, 'file_paste_dir');
    expect(dir.header.sid).toBe(entry.sessionId);
    await replyFileOp(app, transport, dir.header.reqId, {
        op: 'file_paste_dir_resp', data: new TextEncoder().encode(JSON.stringify({ dir: '/tmp/my drop' })),
    });
    await expect.poll(() => document.querySelector('#pasteFileDirInput')?.value, { timeout: 2000 }).toBe('/tmp/my drop');
    app.currentSessionId = 'other';
    document.querySelector('[data-pf-confirm]').click();
    const list = await readFileOp(app, transport, 1, 'file_list');
    expect(list.header.sid).toBe(entry.sessionId);
    expect(list.op.path).toBe('/tmp/my drop');
    await replyFileOp(app, transport, list.header.reqId, { op: 'file_list_resp', path: '/tmp/resolved drop' });

    for (const [index, name] of ['a_file.pdf', 'bline.zip'].entries()) {
        const upload = await readUpload(app, transport, 2 + index);
        expect([upload.name, upload.path]).toEqual([name, '/tmp/resolved drop']);
        expect(new TextDecoder().decode(upload.data)).toBe(files[index].file.name);
        await replyUpload(app, transport, upload);
    }
    const input = await transport.read(4);
    expect(input.header.type).toBe(app.MsgType.TYPE_INPUT);
    expect(input.header.sid).toBe(entry.sessionId);
    const paths = "'/tmp/resolved drop/a_file.pdf' '/tmp/resolved drop/bline.zip'";
    expect(new TextDecoder().decode(input.data)).toBe(bracketed ? `\x1b[200~${paths}\x1b[201~` : paths);
    await expect.poll(() => app._pasteActiveBySession.has(entry.sessionId), { timeout: 2000 }).toBe(false);
    expect(other.frames).toHaveLength(0);
});

describe('xterm bracketed input', () => {
    it.each([true, false])('quotes a file path and refuses a filename with a newline (bracketed=%s)', async bracketed => {
        const { app, document, transport } = await fileSession({ bracketed });
        const path = '/tmp/a b.txt';
        const expected = bracketed ? `\x1b[200~'${path}'\x1b[201~` : `'${path}'`;
        for (let i = 0; i < 2; i++) {
            expect(await app.insertFilePath(path)).toBe(true);
            const { header, data } = await transport.read(i);
            expect(header.type).toBe(app.MsgType.TYPE_INPUT);
            expect(new TextDecoder().decode(data)).toBe(expected);
        }
        await app.insertFilePath('/tmp/a\nb.txt');
        expect(document.getElementById('_msgOk').closest('.modal-content').textContent)
            .toContain(app._fileT('files_insert_path_ctrl_chars'));
        expect(transport.frames).toHaveLength(2);
    });

    it.each([true, false])('sends the rename command and Enter separately (bracketed=%s)', async bracketed => {
        const { app, entry, transport } = await fileSession({ bracketed });
        const command = '/rename build shell';
        for (let i = 0; i < 2; i++) {
            app._sendSessionCommand(entry.sessionId, command, entry);
            const text = await transport.read(i * 2);
            expect(text.header.type).toBe(app.MsgType.TYPE_INPUT);
            expect(new TextDecoder().decode(text.data)).toBe(bracketed ? `\x1b[200~${command}\x1b[201~` : command);
            const enter = await transport.read(i * 2 + 1);
            expect(enter.header.type).toBe(app.MsgType.TYPE_INPUT);
            expect(new TextDecoder().decode(enter.data)).toBe('\r');
        }
        expect(transport.frames).toHaveLength(4);
    });
});

describe('paste directory over a real connection', () => {
    it('ignores a background reply if the session has no active paste', async () => {
        const { app, entry, transport } = await fileSession();
        const pending = app._requestPasteDir(entry.sessionId, entry.ws);
        const { header } = await readFileOp(app, transport, 0, 'file_paste_dir');
        const reply = path => replyFileOp(app, transport, header.reqId, {
            op: 'file_paste_dir_resp', data: new TextEncoder().encode(JSON.stringify({ dir: path })),
        });
        app.currentSessionId = 'other';
        await reply('/stale');
        expect(app._pasteDirsBySession.has(entry.sessionId)).toBe(false);
        expect(app._fileCallbacks.file_paste_dir_resp[header.reqId]).toBeTypeOf('function');
        app.currentSessionId = entry.sessionId;
        await reply('/current');
        expect(await pending).toBe('/current');
    });

    it('requests the directory once and then uses the session cache', async () => {
        const { app, entry, transport } = await fileSession();
        const pending = app._requestPasteDir(entry.sessionId, entry.ws);
        const { header } = await readFileOp(app, transport, 0, 'file_paste_dir');
        expect(header.sid).toBe(entry.sessionId);
        const path = '/tmp/omtc/dev';
        await replyFileOp(app, transport, header.reqId, {
            op: 'file_paste_dir_resp', data: new TextEncoder().encode(JSON.stringify({ dir: path })),
        });
        expect(await pending).toBe(path);
        expect(await app._requestPasteDir(entry.sessionId, entry.ws)).toBe(path);
        expect(transport.frames).toHaveLength(1);
    });

    it.each(['close', 'replacement', 'send failure'])('leaves the directory uncached after %s', async reason => {
        const { app, entry, transport, connect } = await fileSession();
        if (reason === 'send failure') await transport.close();
        const pending = app._requestPasteDir(entry.sessionId, transport.ws);
        const rejection = expect(pending).rejects.toMatchObject({ pasteDisconnected: true });
        if (reason !== 'send failure') {
            await readFileOp(app, transport, 0, 'file_paste_dir');
            if (reason === 'replacement') await connect(app, entry);
            await transport.close();
        }
        await rejection;
        expect(app._pasteDirsBySession.has(entry.sessionId)).toBe(false);
    });

    it('ignores a directory reply after the request timed out', { timeout: 15000 }, async () => {
        const { app, entry, transport } = await fileSession();
        const pending = app._requestPasteDir(entry.sessionId, entry.ws);
        const timeout = expect(pending).rejects.toThrow(app._terminalT('paste_file_dir_timeout'));
        const { header } = await readFileOp(app, transport, 0, 'file_paste_dir');
        await timeout;
        await replyFileOp(app, transport, header.reqId, {
            op: 'file_paste_dir_resp', data: new TextEncoder().encode('{"dir":"/stale"}'),
        });
        expect(app._pasteDirsBySession.has(entry.sessionId)).toBe(false);
    });

    it.each([
        [{ error: 'cannot create' }, 'cannot create', 2],
        [{ data: new TextEncoder().encode('not json') }, 'malformed', 1],
    ])('reports a device or malformed reply and keeps the directory uncached', async (fields, error, calls) => {
        const { app, entry, transport } = await fileSession();
        for (let i = 0; i < calls; i++) {
            const request = app._requestPasteDir(entry.sessionId, entry.ws);
            const rejection = expect(request).rejects.toThrow(error);
            const { header } = await readFileOp(app, transport, i, 'file_paste_dir');
            await replyFileOp(app, transport, header.reqId, { op: 'file_paste_dir_resp', ...fields });
            await rejection;
        }
        expect(transport.frames).toHaveLength(calls);
        expect(app._pasteDirsBySession.has(entry.sessionId)).toBe(false);
    });
});

async function openPasteDialog(rig, names, options = {}, path = '/tmp/drop') {
    const { app, entry, document, window, transport } = rig;
    const files = names.map(name => ({ file: new window.File([name], name), mime: 'text/plain' }));
    app._pasteClipboardFiles(entry, files, options);
    const { header } = await readFileOp(app, transport, 0, 'file_paste_dir');
    await replyFileOp(app, transport, header.reqId, {
        op: 'file_paste_dir_resp', data: new TextEncoder().encode(JSON.stringify({ dir: path })),
    });
    await expect.poll(() => document.querySelector('#pasteFileDirInput')?.value, { timeout: 2000 }).toBe(path);
    return document.querySelector('.paste-file-dialog');
}

async function approveDirectory(rig, dialog, path) {
    const { app, transport } = rig;
    dialog.querySelector('[data-pf-confirm]').click();
    const { header, op } = await readFileOp(app, transport, 1, 'file_list');
    expect(op.path).toBe(path);
    await replyFileOp(app, transport, header.reqId, { op: 'file_list_resp', path });
}

function expectPasteReleased({ app, entry }) {
    return expect.poll(() => app._pasteActiveBySession.has(entry.sessionId), { timeout: 2000 }).toBe(false);
}

describe('file paste with real protocol replies and dialog actions', () => {
    it('describes a reconnecting session and waits for that session to regain a connection', async () => {
        const { app, entry, transport, document, connect } = await fileSession();
        await transport.close();
        const waiting = app._waitForPasteConnection(entry);
        expect(entry.reconnectAttemptActive).toBe(true);
        expect(document.querySelector('#terminalArea .omt-toast').textContent).toBe(app._terminalT('paste_file_reconnecting'));
        const next = await connect(app, entry);
        await expect(waiting).resolves.toBe(next.ws);
        expect(transport.frames).toHaveLength(0);
        expect(next.frames).toHaveLength(0);
    });

    it('keeps the relay connection open until the device comes back', async () => {
        const { app, entry, transport } = await fileSession();
        entry.deviceOffline = true;
        const waiting = app._waitForPasteConnection(entry);
        const wait = Symbol('still waiting');
        expect(await Promise.race([waiting, delay(300, wait)])).toBe(wait);
        expect(entry.reconnectAttemptActive).not.toBe(true);
        expect(entry.ws).toBe(transport.ws);
        entry.deviceOffline = false;
        await expect(waiting).resolves.toBe(transport.ws);
    });

    it('rejects an unrecognized device OS before opening the dialog or uploading', async () => {
        const { app, entry, transport, document } = await fileSession({ os: 'future-os' });
        await expect(app._confirmAndPasteFiles(entry, [])).rejects.toThrow('future-os');
        expect(transport.frames).toHaveLength(0);
        expect(document.querySelector('.paste-file-dialog')).toBeNull();
    });

    it('keeps Windows separators and quotes when bracketed paste is off', async () => {
        const rig = await fileSession({ os: 'windows' });
        const { app, transport } = rig;
        const path = 'C:\\drop space';
        const dialog = await openPasteDialog(rig, ['a.png'], {}, path);
        await approveDirectory(rig, dialog, path);
        const upload = await readUpload(app, transport, 2);
        expect([upload.name, upload.path]).toEqual(['a.png', path]);
        await replyUpload(app, transport, upload);
        const { header, data } = await transport.read(3);
        expect(header.type).toBe(app.MsgType.TYPE_INPUT);
        expect(new TextDecoder().decode(data)).toBe('"C:\\drop space\\a.png"');
        await expectPasteReleased(rig);
    });

    it('shows the file upload error and does not inject a path', async () => {
        const rig = await fileSession();
        const { app, transport, document } = rig;
        const dialog = await openPasteDialog(rig, ['a.pdf']);
        await approveDirectory(rig, dialog, '/tmp/drop');
        const upload = await readUpload(app, transport, 2);
        await replyUpload(app, transport, upload, 'permission denied');
        await expectPasteReleased(rig);
        expect(document.body.textContent).toContain('permission denied');
        const cancel = await transport.read(3);
        expect(cancel.header.type).toBe(app.MsgType.TYPE_FILE_TRANSFER_CANCEL);
        expect(transport.frames).toHaveLength(4);
    });

    it('keeps the dialog editable and sends nothing after a manual detach', async () => {
        const rig = await fileSession();
        const { app, entry, transport } = rig;
        const dialog = await openPasteDialog(rig, ['a.pdf']);
        app.contextSessionId = entry.sessionId;
        app.detachSession();
        dialog.querySelector('[data-pf-confirm]').click();
        const error = dialog.querySelector('[data-pf-dir-error]');
        await expect.poll(() => error.textContent, { timeout: 2000 }).toBe(app._terminalT('paste_file_retry_connection'));
        expect(dialog.isConnected).toBe(true);
        dialog.querySelector('[data-pf-cancel]').click();
        await expectPasteReleased(rig);
        expect(transport.frames).toHaveLength(1);
    });

    it('continues the approved batch on the new socket without resending the first file', async () => {
        const rig = await fileSession({ bracketed: true });
        const { app, document, entry, transport, connect } = rig;
        const dialog = await openPasteDialog(rig, ['a.pdf', 'b.pdf']);
        await approveDirectory(rig, dialog, '/tmp/drop');
        const first = await readUpload(app, transport, 2);
        expect(first.name).toBe('a.pdf');
        await replyUpload(app, transport, first);
        const interrupted = await readUpload(app, transport, 3);
        expect(interrupted.name).toBe('b.pdf');
        const resumed = await connect(app, entry);
        transport.ws.addEventListener('close', () => app._abortPendingTransferOnDisconnect(entry.sessionId), { once: true });
        await transport.close();
        const retry = await readUpload(app, resumed, 0);
        expect(retry.name).toBe('b.pdf');
        expect(retry.path).toBe('/tmp/drop');
        await replyUpload(app, resumed, retry);
        const { header, data } = await resumed.read(1);
        expect(header.type).toBe(app.MsgType.TYPE_INPUT);
        expect(new TextDecoder().decode(data)).toBe("\x1b[200~'/tmp/drop/a.pdf' '/tmp/drop/b.pdf'\x1b[201~");
        await expectPasteReleased(rig);
        expect(resumed.frames).toHaveLength(2);
        expect(document.querySelector('.paste-file-dialog')).toBeNull();
    });

    it.each([true, false])('respects an off switch at approval unless the user opened the picker (gated=%s)', async gated => {
        const rig = await fileSession();
        const { app, entry, transport } = rig;
        if (!gated) app._updatePasteFileOffDevices(['dev-1']);
        const dialog = await openPasteDialog(rig, ['gated.pdf'], { gated });
        if (gated) app._updatePasteFileOffDevices(['dev-1']);
        expect(app._pasteFileEnabledForSession(entry.sessionId)).toBe(false);
        await approveDirectory(rig, dialog, '/tmp/drop');
        if (!gated) {
            const upload = await readUpload(app, transport, 2);
            expect(upload.name).toBe('gated.pdf');
            await replyUpload(app, transport, upload);
            expect((await transport.read(3)).header.type).toBe(app.MsgType.TYPE_INPUT);
        }
        await expectPasteReleased(rig);
        expect(transport.frames).toHaveLength(gated ? 2 : 4);
    });

    it.each([true, false])('releases an active paste after cancellation or an error (cancel=%s)', async cancel => {
        const rig = await fileSession();
        const { app, document, entry, transport, window } = rig;
        if (cancel) {
            const dialog = await openPasteDialog(rig, ['a.pdf']);
            expect(app._pasteActiveBySession.has(entry.sessionId)).toBe(true);
            dialog.querySelector('[data-pf-cancel]').click();
        } else {
            app._pasteClipboardFiles(entry, [{ file: new window.File(['x'], 'x.pdf'), mime: 'application/pdf' }]);
            expect(app._pasteActiveBySession.has(entry.sessionId)).toBe(true);
            const { header } = await readFileOp(app, transport, 0, 'file_paste_dir');
            await replyFileOp(app, transport, header.reqId, { op: 'file_paste_dir_resp', error: 'boom' });
        }
        await expectPasteReleased(rig);
        const toast = document.querySelector('#terminalArea .omt-toast');
        if (cancel) expect(toast).toBeNull();
        else expect(toast.textContent).toContain('boom');
    });
});

describe('loading devices for file paste', () => {
    it('reuses the device list after loading it for the first time', async () => {
        const { app, requests } = await fileSession({ loadDevices: false });
        const reads = () => requests.filter(({ path }) => path === '/api/v1/devices').length;
        const before = reads();
        expect(app.allDevices).toBeUndefined();
        await app._ensurePasteDevicesLoaded();
        await app._ensurePasteDevicesLoaded();
        expect(reads()).toBe(before + 1);
        expect(app.allDevices.map(device => device.id)).toEqual(['dev-1']);
    });

    it.each(['3.54.0', '3.50.0', '3.49.9'])('opens the picker while querying a device at version %s', async version => {
        const { app, document, window, requests, routes } = await fileSession({ loadDevices: false, version });
        const devices = '/api/v1/devices';
        const before = requests.filter(({ path }) => path === devices).length;
        routes.set('GET ' + devices, [() => {}]);
        await app.pasteFileFromMenu();
        const pickers = document.querySelectorAll('body > input[type="file"]');
        expect(pickers).toHaveLength(1);
        expect(pickers[0].multiple).toBe(true);
        expect(document.querySelector('.paste-file-dialog')).toBeNull();
        const reads = () => requests.filter(({ path }) => path === devices);
        await expect.poll(() => reads().length, { timeout: 2000 }).toBe(before + 1);
        expect(app.allDevices).toBeUndefined();
        pickers[0].dispatchEvent(new window.Event('cancel'));
        expect(pickers[0].isConnected).toBe(false);
        replyJson(reads().at(-1).response, { devices: [{ id: 'dev-1', client_os: 'linux', client_version: version }] });
        await expect.poll(() => app.allDevices?.[0].client_version, { timeout: 2000 }).toBe(version);
        await app.pasteFileFromMenu();
        const next = document.querySelector('body > input[type="file"]');
        if (version === '3.49.9') {
            expect(next).toBeNull();
            expect(document.querySelector('#terminalArea .omt-toast').textContent).toContain(version);
        } else {
            expect(next).toBeTruthy();
            next.dispatchEvent(new window.Event('cancel'));
        }
        expect(reads()).toHaveLength(before + 1);
    });

    it('shows an error without opening a picker when there is no active terminal', async () => {
        const { app, document } = appDom();
        await app.pasteFileFromMenu();
        expect(document.querySelector('body > input[type="file"]')).toBeNull();
        expect(document.querySelector('#terminalArea .omt-toast').textContent).toBe(app._terminalT('paste_file_not_connected'));
    });
});
