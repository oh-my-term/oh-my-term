// Terminal clipboard-file paste bridging.
//
// A local terminal's file paste cannot work over a remote session as-is:
// agent CLIs (claude, codex, …) read the clipboard by shelling out on the
// device they run on (xclip / osascript / PowerShell), but the copied file
// lives in the BROWSER clipboard, which the headless device can never see.
// omta bridges the gap: intercept the terminal's paste event when it carries
// files (and no plain text), upload them through the chunked file-transfer
// channel into the device's paste drop dir (`<tmp>/omtc/<user>`, served by
// the `file_paste_dir` op), then inject the absolute paths into the PTY —
// exactly what dragged-in file paths look like to the CLI.
//
// Pure helpers only (no DOM, no network); the orchestration lives in
// terminal.js. Tested with vitest.

// Picking rule: files are pasted ONLY when the clipboard carries no plain
// text. Image copies from browsers/office apps ride along with text/html —
// that decoration must not block the paste; real text means the user copied
// text and the normal text-paste path owns the event. Any file kind counts
// (images, PDFs, zips, …), and multiple files are returned together.
export function pickClipboardFiles(clipboardData) {
    if (!clipboardData) return null;
    let plainText = false;
    const files = [];
    if (clipboardData.items) {
        for (const item of clipboardData.items) {
            if (item.kind === 'string' && item.type === 'text/plain') {
                plainText = true;
            } else if (item.kind === 'file' && item.getAsFile) {
                const f = item.getAsFile();
                if (f) files.push({ file: f, mime: f.type || 'application/octet-stream' });
            }
        }
    }
    if (!files.length && clipboardData.files) {
        for (const f of clipboardData.files) {
            if (f) files.push({ file: f, mime: f.type || 'application/octet-stream' });
        }
    }
    if (plainText || !files.length) return null;
    return files;
}

function imageExtension(mime) {
    const subtype = (String(mime || '').split('/')[1] || '').toLowerCase();
    if (subtype === 'jpeg') return 'jpg';
    // Parameterized/aliased subtypes (image/x-ms-bmp) degrade to their last
    // dash segment; real clipboard mimes are png/jpeg/jpg/gif/webp/bmp anyway.
    const cleaned = (subtype.split('-').pop() || '').replace(/[^a-z0-9]/g, '');
    return cleaned || 'png';
}

export function generatedPasteExtension(mime) {
    return String(mime || '').startsWith('image/') ? imageExtension(mime) : 'bin';
}

// Name for clipboard content that carries no usable filename (screenshots
// pasted from clipboard tools arrive as "image.png" / "clipboard"): fall
// back to the timestamped omt-paste name so two pastes never overwrite
// each other in the drop dir.
export function generatedPasteFilename(mime, nowMs) {
    return 'omt-paste-' + nowMs + '.' + generatedPasteExtension(mime);
}

// Screenshot/tool clipboard images have no real name — Chromium hands over
// "image.png", the omtn native reader and some editors hand over
// "clipboard". Those must keep the generated timestamped name; a user file
// that genuinely IS named image.png is rare enough to absorb.
export function isGenericClipboardName(name) {
    const n = String(name || '').trim();
    if (!n) return true;
    return /^(image(-\d+)?|clipboard)(\.\w+)?$/i.test(n);
}

// Injected text travels as raw keystrokes, so anything a shell would
// interpret must be neutralized. Filenames are sanitized at the source
// (they can be rewritten freely); DIRECTORY paths must survive verbatim
// (they point at real storage), so buildPasteInjection quotes each full
// path with the destination OS's rule instead.
export function sanitizePasteFilename(rawName) {
    let name = String(rawName || '');
    // Some sources include directory components; keep the basename only.
    name = name.split(/[\\/]/).pop() || '';
    // Control chars + Windows-reserved: < > : " / \ | ? *
    name = name.replace(/[\u0000-\u001f\u007f<>:"|?*]/g, '');
    // Shell-hostile survivors (whitespace, quotes, glob/brace/escape
    // metachars, and cmd's % ^): fold runs of whitespace to one underscore,
    // swap the rest.
    name = name.replace(/\s+/g, '_').replace(/[`$&;!#[\]{}\\'()~%^]/g, '_');
    // A leading dash would inject as a CLI flag.
    name = name.replace(/^-+/, '_');
    // Windows ignores trailing dots/spaces — and a trailing dot can also
    // hide the real extension from the user.
    name = name.replace(/[. ]+$/, '');
    // Windows reserved device names keep their meaning WITH an extension
    // (CON.txt is reserved too) — disambiguate before the first dot.
    if (/^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\.|$)/i.test(name)) {
        const devDot = name.indexOf('.');
        name = devDot === -1 ? name + '_' : name.slice(0, devDot) + '_' + name.slice(devDot);
    }
    // Cap by UTF-8 BYTES (not JS chars — CJK names cost 3 bytes each) so the
    // name fits common filesystems' 255-byte component limit. The budget
    // covers the whole pipeline: the chunked uploader writes
    // `<name>.partial.<transfer-id>` (+9 and up to +36 bytes) and dedupe may
    // add a suffix (≤8): 120 + 45 + 9 + 36 + 8 = 218 < 255.
    const dot = name.lastIndexOf('.');
    const ext = dot > 0 ? name.slice(dot) : '';
    const base = dot > 0 ? name.slice(0, dot) : name;
    name = capUtf8Bytes(base, 120) + capUtf8Bytes(ext, 45);
    return name;
}

function byteLengthUtf8(s) {
    if (typeof TextEncoder === 'function') return new TextEncoder().encode(s).length;
    let n = 0;
    for (const c of s) {
        const cp = c.codePointAt(0);
        n += cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
    }
    return n;
}

// Truncate at a code-point boundary under a UTF-8 byte budget.
function capUtf8Bytes(s, maxBytes) {
    if (byteLengthUtf8(s) <= maxBytes) return s;
    let out = '';
    let used = 0;
    for (const c of s) {
        const len = byteLengthUtf8(c);
        if (used + len > maxBytes) break;
        out += c;
        used += len;
    }
    return out;
}

// The browser-side name this paste should land under: real files keep
// their (sanitized) name; nameless/generic clipboard content gets the
// timestamped omt-paste name.
export function pasteTargetName(file, mime, nowMs) {
    const cleaned = sanitizePasteFilename(file && file.name);
    if (!cleaned || isGenericClipboardName(cleaned)) {
        return generatedPasteFilename(mime, nowMs);
    }
    return cleaned;
}

// Two files in one paste must not collide in the drop dir: append -2, -3…
// before the extension, mirroring browser download behavior. Membership is
// tracked CASE-INSENSITIVELY — mac/Windows filesystems treat A.pdf and
// a.pdf as the same file, so collisions are judged on the folded name while
// the first spelling is kept for display.
export function dedupePasteNames(names) {
    const used = new Set();
    return names.map((name) => {
        if (!used.has(name.toLowerCase())) {
            used.add(name.toLowerCase());
            return name;
        }
        const dot = name.lastIndexOf('.');
        const base = dot > 0 ? name.slice(0, dot) : name;
        const ext = dot > 0 ? name.slice(dot) : '';
        let n = 2;
        while (used.has((base + '-' + n + ext).toLowerCase())) n++;
        const deduped = base + '-' + n + ext;
        used.add(deduped.toLowerCase());
        return deduped;
    });
}

// Join the device-side dir with the sanitized name. The separator follows
// the OS when known (the paste dialog knows) and only falls back to
// sniffing the dir string for unknown devices.
export function joinPastePath(dir, name, osKind) {
    if (!dir) return name;
    let winStyle;
    if (osKind === 'windows') winStyle = true;
    else if (osKind === 'linux' || osKind === 'darwin' || osKind === 'mac') winStyle = false;
    else winStyle = /^[A-Za-z]:/.test(dir) || dir.includes('\\');
    const sep = winStyle ? '\\' : '/';
    return dir.endsWith('/') || dir.endsWith('\\') ? dir + name : dir + sep + name;
}

// Quote one full path for the destination OS. Filenames are pre-sanitized;
// this covers the DIRECTORY part, which the user may point anywhere —
// including dirs with spaces ($TMPDIR variants, "C:\Users\John Doe\…").
//   posix (linux/mac/darwin): single quotes, interior quotes escaped — true
//     literals, no expansions
//   windows: double quotes — covers spaces; NOT a true literal (cmd %VAR%
//     and PowerShell $() still interpolate), so the dialog refuses dirs
//     carrying those metachars instead of trusting the quoting
//   unknown: no quoting — callers must refuse to paste for unknown devices
export function quotePastePath(path, osKind) {
    const p = String(path || '');
    if (osKind === 'windows') return '"' + p + '"';
    if (osKind === 'linux' || osKind === 'darwin' || osKind === 'mac') {
        return "'" + p.replace(/'/g, "'\\''") + "'";
    }
    return p;
}

// Windows quoting is the only non-literal rule: refuse dirs carrying cmd /
// PowerShell metachars rather than trusting the double quotes.
export function dirNeedsLiteralCheck(osKind) {
    return osKind === 'windows';
}

export function dirHasShellMetachars(dir) {
    return /[%$`!]/.test(String(dir || ''));
}

// Build the PTY injection payload: per-OS quoted paths, space-joined into
// ONE paste (safe — sanitized names carry no whitespace), wrapped in
// bracketed paste when the host CLI enabled it so the TUI treats the whole
// list as one paste instead of a burst of keystrokes.
export function buildPasteInjection(paths, osKind, bracketedPaste) {
    const list = Array.isArray(paths) ? paths : [paths];
    const text = list.map((p) => quotePastePath(p, osKind)).join(' ');
    return bracketedPaste ? '\x1b[200~' + text + '\x1b[201~' : text;
}

// Whether this browser needs omta to read the clipboard itself when the user
// presses Ctrl+V in the terminal. WebKitGTK (omtn-linux, Epiphany) cannot
// hand clipboard image data to web content at all — paste events carry no
// files and the async clipboard API has no image support (WebKit bug 218519,
// fixed on main 2025-10 but no stable release ships it yet) — so omta asks
// the omtn host shell to read the image instead. Chromium/WebView2 keep the
// native paste flow; Firefox lacks AppleWebKit, Safari lacks the Linux
// platform token, and iOS WKWebView reports a like-Mac OS X platform, so
// none of them match.
export function needsPasteKeydownTakeover(userAgent) {
    const ua = String(userAgent || '');
    if (!/AppleWebKit\//.test(ua) || /Chrome\//.test(ua)) return false;
    return /\b(X11|Linux)\b/.test(ua);
}
