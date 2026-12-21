import { describe, it, expect } from 'vitest';
import {
    afterFullScreenRedrawWrite,
    beforeFullScreenRedrawWrite,
    sanitizeFullScreenRedrawPrefix,
    shouldDeferFullScreenRedrawWrite,
    startsWithFullScreenRedraw,
} from '../terminal_output_sanitizer.js';

const enc = new TextEncoder();
const dec = new TextDecoder();

describe('sanitizeFullScreenRedrawPrefix', () => {
    it('drops cursor movement before a full clear-home redraw', () => {
        const input = enc.encode('\x1b[2D\x1b[3B\x1b[2J\x1b[Hscreen');
        const output = sanitizeFullScreenRedrawPrefix(input);
        expect(dec.decode(output)).toBe('\x1b[2J\x1b[Hscreen');
    });

    it('keeps data unchanged when the clear-home starts the chunk', () => {
        const input = enc.encode('\x1b[2J\x1b[Hscreen');
        expect(sanitizeFullScreenRedrawPrefix(input)).toBe(input);
    });

    it('keeps ordinary terminal output unchanged', () => {
        const input = enc.encode('\x1b[2D\x1b[3Bscreen');
        expect(sanitizeFullScreenRedrawPrefix(input)).toBe(input);
    });

    it('recognizes explicit 1;1H home after full clear', () => {
        const input = enc.encode('\x1b[2D\x1b[2J\x1b[1;1Hscreen');
        const output = sanitizeFullScreenRedrawPrefix(input);
        expect(dec.decode(output)).toBe('\x1b[2J\x1b[1;1Hscreen');
    });

    it('preserves alternate-buffer and mouse modes before a clear-home redraw', () => {
        const input = enc.encode(
            '\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[2J\x1b[Hscreen',
        );
        expect(sanitizeFullScreenRedrawPrefix(input)).toBe(input);
    });

    it('preserves a mixed cursor and state-changing prefix', () => {
        const input = enc.encode('\x1b[2D\x1b[?25l\x1b[2J\x1b[Hscreen');
        expect(sanitizeFullScreenRedrawPrefix(input)).toBe(input);
    });

    it('does not read past a truncated explicit home sequence', () => {
        const input = enc.encode('\x1b[2D\x1b[2J\x1b[1;1');
        expect(sanitizeFullScreenRedrawPrefix(input)).toBe(input);
    });

    it('detects sanitized full-screen redraw writes', () => {
        expect(startsWithFullScreenRedraw(enc.encode('\x1b[2J\x1b[Hscreen'))).toBe(true);
        expect(startsWithFullScreenRedraw(enc.encode('\x1b[3J\x1b[2J\x1b[Hscreen'))).toBe(false);
        expect(startsWithFullScreenRedraw(enc.encode('screen'))).toBe(false);
    });

    it('writes full-screen redraws at bottom then restores the scrolled-back viewport', () => {
        const calls = [];
        const buffer = { viewportY: 10, baseY: 20 };
        const term = {
            buffer: { active: buffer },
            scrollToBottom() {
                calls.push('bottom');
                buffer.viewportY = buffer.baseY;
            },
            scrollToLine(line) {
                calls.push(['line', line]);
                buffer.viewportY = line;
            },
        };
        const scrollState = {
            autoFollow: false,
            needsReconcile: true,
            withProgrammaticScroll(fn) {
                calls.push('guard-on');
                try {
                    return fn();
                } finally {
                    calls.push('guard-off');
                }
            },
            setAutoFollow(next) {
                calls.push(['autoFollow', next]);
                this.autoFollow = next;
            },
        };

        const guard = beforeFullScreenRedrawWrite(
            { term, scrollState },
            enc.encode('\x1b[2J\x1b[Hscreen'),
        );
        expect(guard).toEqual({ viewportY: 10, autoFollow: false });
        expect(buffer.viewportY).toBe(20);

        buffer.baseY = 20;
        afterFullScreenRedrawWrite({ term, scrollState }, guard);

        expect(buffer.viewportY).toBe(10);
        expect(scrollState.autoFollow).toBe(false);
        expect(scrollState.needsReconcile).toBe(false);
        expect(calls).toEqual([
            'guard-on',
            'bottom',
            'guard-off',
            'guard-on',
            ['line', 10],
            'guard-off',
            ['autoFollow', false],
        ]);
    });

    it('does not guard ordinary output or redraws already at bottom', () => {
        const term = {
            buffer: { active: { viewportY: 20, baseY: 20 } },
            scrollToBottom() {
                throw new Error('should not scroll');
            },
        };
        expect(beforeFullScreenRedrawWrite({ term }, enc.encode('\x1b[2J\x1b[Hscreen'))).toBeNull();

        term.buffer.active.viewportY = 10;
        expect(beforeFullScreenRedrawWrite({ term }, enc.encode('ordinary'))).toBeNull();
    });

    it('defers full-screen redraw writes only while xterm is scrolled back', () => {
        const entry = {
            term: {
                buffer: { active: { viewportY: 10, baseY: 20 } },
            },
        };
        expect(shouldDeferFullScreenRedrawWrite(entry, enc.encode('\x1b[2J\x1b[Hscreen'))).toBe(true);
        expect(shouldDeferFullScreenRedrawWrite(entry, enc.encode('ordinary'))).toBe(false);

        entry.term.buffer.active.viewportY = 20;
        expect(shouldDeferFullScreenRedrawWrite(entry, enc.encode('\x1b[2J\x1b[Hscreen'))).toBe(false);
    });
});
