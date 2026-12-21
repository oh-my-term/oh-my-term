// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readSource, fragmentClass } from './helpers/source.js';
import { writeClipboardImage } from '../shell_bridge.js';

const filesMethods = fragmentClass(readSource('js/files.js')).prototype;
const PNG_BYTES = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00]);

describe('image preview right-click menu (Save as & Copy image)', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        delete window.__omtShellBridge;
        delete window.showSaveFilePicker;
    });

    it('renders context menu with Copy image and Save as, using native save_file_commit_as when desktop shell supports it', async () => {
        const calls = [];
        const app = Object.assign(Object.create(filesMethods), {
            _shellInfo: { desktop_shell: true, files_save: true, files_save_as: true },
            _fileT: (k) => k,
            showToast: vi.fn(),
            _shellDownloadInvoke: () => async (cmd, args) => {
                calls.push({ cmd, args });
                if (cmd === 'save_file_begin') return 'sf-1';
                if (cmd === 'save_file_commit_as') return '/Users/demo/Desktop/shot.png';
                return null;
            },
        });
        const img = document.createElement('img');
        const file = new File([PNG_BYTES], 'shot.png', { type: 'image/png' });
        app._showImageContextMenu({ img, x: 100, y: 120, name: 'shot.png', mime: 'image/png', file });

        const menu = document.getElementById('omtImageContextMenu');
        expect(menu).not.toBeNull();
        const items = menu.querySelectorAll('.omt-image-ctx-item');
        expect(items).toHaveLength(2);
        expect(items[0].textContent).toBe('image_ctx_copy');
        expect(items[1].textContent).toBe('image_ctx_save_as');

        // Trigger Save as
        const saved = await app._saveImageAs({ img, name: 'shot.png', mime: 'image/png', file });
        expect(saved).toBe(true);
        expect(calls.map(c => c.cmd)).toEqual(['save_file_begin', 'save_file_write', 'save_file_commit_as']);
        expect(app.showToast).toHaveBeenCalledWith('image_saved', 1800);
    });

    it('uses window.showSaveFilePicker in browser and treats AbortError as silent cancel', async () => {
        const written = [];
        window.showSaveFilePicker = vi.fn(async () => ({
            createWritable: async () => ({
                write: async (buf) => written.push(buf),
                close: async () => {},
            }),
        }));
        const app = Object.assign(Object.create(filesMethods), {
            _shellInfo: null,
            _fileT: (k) => k,
            showToast: vi.fn(),
        });
        const file = new File([PNG_BYTES], 'pic.png', { type: 'image/png' });
        expect(await app._saveImageAs({ name: 'pic.png', mime: 'image/png', file })).toBe(true);
        expect(window.showSaveFilePicker).toHaveBeenCalledTimes(1);
        expect(written).toHaveLength(1);

        // Cancel via AbortError does not toast an error
        const abortErr = new Error('cancelled');
        abortErr.name = 'AbortError';
        window.showSaveFilePicker = vi.fn(async () => { throw abortErr; });
        app.showToast.mockClear();
        expect(await app._saveImageAs({ name: 'pic.png', mime: 'image/png', file })).toBe(false);
        expect(app.showToast).not.toHaveBeenCalled();
    });

    it('writeClipboardImage tries desktop native command first and falls back to web ClipboardItem when host returns false', async () => {
        const invoked = [];
        const win = {
            __TAURI__: {
                core: {
                    invoke: async (cmd, args) => {
                        invoked.push({ cmd, args });
                        return false;
                    },
                },
            },
            navigator: {
                clipboard: {
                    write: vi.fn(async () => {}),
                },
            },
            ClipboardItem: class FakeClipboardItem {
                constructor(items) { this.items = items; }
            },
        };
        const blob = new Blob([PNG_BYTES], { type: 'image/png' });
        await writeClipboardImage(win, { contract_version: 6, desktop_shell: true }, { pngBlob: blob, pngB64: 'iVBORw0KGgoAAA==' });
        expect(invoked).toHaveLength(1);
        expect(invoked[0].cmd).toBe('clipboard_write_image');
        expect(win.navigator.clipboard.write).toHaveBeenCalledTimes(1);
    });
});
