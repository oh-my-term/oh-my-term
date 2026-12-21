const ESC = 0x1b;
const LBRACKET = 0x5b;
const J = 0x4a;
const H = 0x48;
const F = 0x66;
const SEMICOLON = 0x3b;
const ONE = 0x31;
const TWO = 0x32;
const CURSOR_MOVEMENT_FINALS = new Set([
    0x41, // A: cursor up
    0x42, // B: cursor down
    0x43, // C: cursor forward
    0x44, // D: cursor backward
    0x45, // E: cursor next line
    0x46, // F: cursor previous line
    0x47, // G: cursor horizontal absolute
    0x48, // H: cursor position
    0x49, // I: cursor forward tab
    0x5a, // Z: cursor backward tab
    0x60, // `: horizontal position absolute
    0x61, // a: horizontal position relative
    0x64, // d: vertical position absolute
    0x65, // e: vertical position relative
    0x66, // f: horizontal/vertical position
]);

function toBytes(data) {
    if (data instanceof Uint8Array) return data;
    return new TextEncoder().encode(String(data));
}

function findFullClearHome(bytes) {
    for (let i = 0; i <= bytes.length - 6; i++) {
        if (
            bytes[i] !== ESC ||
            bytes[i + 1] !== LBRACKET ||
            bytes[i + 2] !== TWO ||
            bytes[i + 3] !== J ||
            bytes[i + 4] !== ESC ||
            bytes[i + 5] !== LBRACKET
        ) {
            continue;
        }

        const h = bytes[i + 6];
        if (h === H || h === F) return i;

        if (
            i + 9 < bytes.length &&
            bytes[i + 6] === ONE &&
            bytes[i + 7] === SEMICOLON &&
            bytes[i + 8] === ONE &&
            (bytes[i + 9] === H || bytes[i + 9] === F)
        ) {
            return i;
        }
    }
    return -1;
}

function isDiscardableCursorPrefix(bytes, end) {
    let i = 0;
    while (i < end) {
        // These C0 controls only move the cursor. Keep line feeds and every
        // other control because they can mutate scrollback or terminal state.
        if (bytes[i] === 0x08 || bytes[i] === 0x09 || bytes[i] === 0x0d) {
            i++;
            continue;
        }
        if (bytes[i] !== ESC || bytes[i + 1] !== LBRACKET) return false;

        let finalAt = i + 2;
        while (
            finalAt < end && bytes[finalAt] >= 0x30 && bytes[finalAt] <= 0x3f
        ) finalAt++;
        while (
            finalAt < end && bytes[finalAt] >= 0x20 && bytes[finalAt] <= 0x2f
        ) finalAt++;
        if (finalAt >= end || !CURSOR_MOVEMENT_FINALS.has(bytes[finalAt])) return false;
        i = finalAt + 1;
    }
    return true;
}

export function sanitizeFullScreenRedrawPrefix(data) {
    const bytes = toBytes(data);
    const clearHomeAt = findFullClearHome(bytes);
    // A redraw makes preceding cursor motion redundant, but mode switches,
    // SGR, OSC, DCS, and other terminal controls remain semantically active
    // after the clear. In particular, fullscreen TUIs commonly send 1049
    // (alternate buffer) and mouse-tracking modes in this same output chunk.
    // Preserve the whole chunk unless the prefix is provably cursor-only.
    if (clearHomeAt <= 0 || !isDiscardableCursorPrefix(bytes, clearHomeAt)) return data;
    return bytes.subarray(clearHomeAt);
}

export function startsWithFullScreenRedraw(data) {
    return findFullClearHome(toBytes(data)) === 0;
}

function withProgrammaticScroll(entry, fn) {
    const scrollState = entry?.scrollState;
    if (scrollState && typeof scrollState.withProgrammaticScroll === 'function') {
        return scrollState.withProgrammaticScroll(fn);
    }
    return fn();
}

export function beforeFullScreenRedrawWrite(entry, data) {
    const term = entry?.term;
    const buffer = term?.buffer?.active;
    if (
        !startsWithFullScreenRedraw(data) ||
        !buffer ||
        !Number.isFinite(buffer.viewportY) ||
        !Number.isFinite(buffer.baseY) ||
        buffer.viewportY >= buffer.baseY ||
        typeof term.scrollToBottom !== 'function'
    ) {
        return null;
    }

    const guard = {
        viewportY: buffer.viewportY,
        autoFollow: entry?.scrollState?.autoFollow,
    };
    withProgrammaticScroll(entry, () => term.scrollToBottom());
    return guard;
}

export function afterFullScreenRedrawWrite(entry, guard) {
    if (!guard) return;
    const term = entry?.term;
    const buffer = term?.buffer?.active;
    if (!term || !buffer || !Number.isFinite(buffer.baseY)) return;

    const targetViewportY = Math.max(0, Math.min(guard.viewportY, buffer.baseY));
    withProgrammaticScroll(entry, () => {
        if (typeof term.scrollToLine === 'function') {
            term.scrollToLine(targetViewportY);
        } else if (
            typeof term.scrollLines === 'function' &&
            Number.isFinite(buffer.viewportY)
        ) {
            term.scrollLines(targetViewportY - buffer.viewportY);
        }
    });

    const scrollState = entry?.scrollState;
    if (scrollState) {
        scrollState.needsReconcile = false;
        if (
            typeof guard.autoFollow === 'boolean' &&
            typeof scrollState.setAutoFollow === 'function'
        ) {
            scrollState.setAutoFollow(guard.autoFollow);
        } else if (typeof guard.autoFollow === 'boolean') {
            scrollState.autoFollow = guard.autoFollow;
        }
    }
}

/**
 * Split a terminal byte payload into ordered slices of at most `chunkSize`
 * bytes. xterm keeps parser/decoder state across write() calls, so slicing
 * is safe; the only care is not to END a slice in the middle of a UTF-8
 * sequence when the next byte exists.
 *
 * The payload may be arbitrary binary (PTY output is not guaranteed valid
 * UTF-8): backtrack at most the three continuation bytes a valid sequence
 * can have, never return an empty slice (that would loop forever with no
 * progress), and when the boundary is ambiguous fall back to the plain byte
 * cut — xterm's decoder carries the partial sequence to the next write.
 */
export function chunkWriteSlices(data, chunkSize = 64 * 1024) {
    if (!(data instanceof Uint8Array)) return [data];
    // Only positive integers are meaningful; anything else keeps the
    // default (callers may pass a config value straight through).
    if (!Number.isInteger(chunkSize) || chunkSize <= 0) chunkSize = 64 * 1024;
    if (data.length <= chunkSize) return [data];
    const slices = [];
    let offset = 0;
    while (offset < data.length) {
        let end = Math.min(data.length, offset + chunkSize);
        if (end < data.length) {
            let back = 0;
            while (back < 3 && end - back > offset && (data[end - back] & 0xc0) === 0x80) {
                back++;
            }
            // data[end - back] is the leading byte of the sequence crossing
            // the boundary: cut before it so the next slice starts there.
            // Never backtrack to the slice start — with a tiny chunkSize the
            // sequence may start at `offset` itself, and an empty slice would
            // leave `offset` unchanged (infinite loop). A mid-sequence cut is
            // safe: xterm's decoder carries the partial bytes to the next
            // write.
            if (back > 0 && (data[end - back] & 0xc0) !== 0x80 && end - back > offset) {
                end -= back;
            }
        }
        slices.push(data.subarray(offset, end));
        offset = end;
    }
    return slices;
}

export function shouldDeferFullScreenRedrawWrite(entry, data) {
    const buffer = entry?.term?.buffer?.active;
    return (
        startsWithFullScreenRedraw(data) &&
        buffer &&
        Number.isFinite(buffer.viewportY) &&
        Number.isFinite(buffer.baseY) &&
        buffer.viewportY < buffer.baseY
    );
}
