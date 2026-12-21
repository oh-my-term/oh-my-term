import { describe, it, expect } from 'vitest';
import {
    pickClipboardFiles,
    generatedPasteExtension,
    generatedPasteFilename,
    isGenericClipboardName,
    sanitizePasteFilename,
    pasteTargetName,
    dedupePasteNames,
    joinPastePath,
    quotePastePath,
    buildPasteInjection,
    dirNeedsLiteralCheck,
    dirHasShellMetachars,
    needsPasteKeydownTakeover,
} from '../paste_file.js';

function clipboardData(items, files = []) {
    return {
        items,
        files,
    };
}

function textItem() {
    return { kind: 'string', type: 'text/plain', getAsFile: () => null };
}

function htmlItem() {
    return { kind: 'string', type: 'text/html', getAsFile: () => null };
}

function fileItem(name, type = 'application/octet-stream', size = 1234) {
    const file = { name, type, size };
    return { kind: 'file', type, getAsFile: () => file };
}

describe('pickClipboardFiles', () => {
    it('picks a single file', () => {
        const picked = pickClipboardFiles(clipboardData([fileItem('report.pdf', 'application/pdf')]));
        expect(picked).not.toBeNull();
        expect(picked).toHaveLength(1);
        expect(picked[0].mime).toBe('application/pdf');
        expect(picked[0].file.size).toBe(1234);
    });

    it('picks multiple files together', () => {
        const picked = pickClipboardFiles(clipboardData([
            fileItem('a.zip', 'application/zip'),
            fileItem('b.png', 'image/png'),
        ]));
        expect(picked.map((p) => p.file.name)).toEqual(['a.zip', 'b.png']);
    });

    it('still picks images (the old image-paste flow is a subset)', () => {
        const picked = pickClipboardFiles(clipboardData([fileItem('unknown', 'image/png')]));
        expect(picked).not.toBeNull();
        expect(picked[0].mime).toBe('image/png');
    });

    it('picks the files even when text/html decoration rides along', () => {
        // Copying files in a browser/office app also emits text/html;
        // that decoration must not block the paste.
        const picked = pickClipboardFiles(clipboardData([htmlItem(), fileItem('doc.pdf', 'application/pdf')]));
        expect(picked).not.toBeNull();
    });

    it('declines when plain text is present (text paste owns the event)', () => {
        expect(pickClipboardFiles(clipboardData([textItem(), fileItem('a.txt', 'text/plain')]))).toBeNull();
        expect(pickClipboardFiles(clipboardData([textItem()]))).toBeNull();
    });

    it('declines a text-only or empty clipboard', () => {
        expect(pickClipboardFiles(clipboardData([htmlItem()]))).toBeNull();
        expect(pickClipboardFiles(clipboardData([]))).toBeNull();
        expect(pickClipboardFiles(null)).toBeNull();
    });

    it('falls back to clipboardData.files when items yield nothing', () => {
        const file = { name: 'shot.png', type: 'image/png', size: 10 };
        const data = { items: [htmlItem()], files: [file] };
        const picked = pickClipboardFiles(data);
        expect(picked).not.toBeNull();
        expect(picked[0].file).toBe(file);
    });

    it('defaults unknown mimes to application/octet-stream', () => {
        const picked = pickClipboardFiles(clipboardData([fileItem('blob', '')]));
        expect(picked[0].mime).toBe('application/octet-stream');
    });
});

describe('sanitizePasteFilename', () => {
    it('keeps clean names untouched (including CJK)', () => {
        expect(sanitizePasteFilename('report.pdf')).toBe('report.pdf');
        expect(sanitizePasteFilename('最终版.pdf')).toBe('最终版.pdf');
    });

    it('replaces whitespace and shell metachars with underscores', () => {
        expect(sanitizePasteFilename('my report final.pdf')).toBe('my_report_final.pdf');
        expect(sanitizePasteFilename("bob's $file `x`.txt")).toBe('bob_s__file__x_.txt');
        expect(sanitizePasteFilename('a;b&c|d.txt')).toBe('a_b_cd.txt');
        expect(sanitizePasteFilename('brace{1}[2].zip')).toBe('brace_1__2_.zip');
    });

    it('strips directory components the source app may include', () => {
        expect(sanitizePasteFilename('C:\\Users\\dev\\evil.exe')).toBe('evil.exe');
        expect(sanitizePasteFilename('/etc/passwd')).toBe('passwd');
    });

    it('strips Windows-reserved characters and control chars', () => {
        expect(sanitizePasteFilename('a<b>c:d"e?f*.txt')).toBe('abcdef.txt');
        // Control chars (tab included) are stripped outright; only literal
        // spaces reach the whitespace fold.
        expect(sanitizePasteFilename('tab\tname.txt')).toBe('tabname.txt');
        expect(sanitizePasteFilename('two  spaces.txt')).toBe('two_spaces.txt');
    });

    it('neutralizes a leading dash (CLI flag injection)', () => {
        expect(sanitizePasteFilename('-rf.zip')).toBe('_rf.zip');
    });

    it('strips trailing dots (Windows)', () => {
        // Whitespace folds to underscores first, so trailing-dot names are
        // the case this rule still meets.
        expect(sanitizePasteFilename('name.')).toBe('name');
        expect(sanitizePasteFilename('report.final..')).toBe('report.final');
    });

    it('suffixes Windows reserved device names, extension or not', () => {
        // CON.txt is reserved on Windows too — the suffix goes before the dot.
        expect(sanitizePasteFilename('CON')).toBe('CON_');
        expect(sanitizePasteFilename('com1')).toBe('com1_');
        expect(sanitizePasteFilename('LPT9.txt')).toBe('LPT9_.txt');
        expect(sanitizePasteFilename('NUL.zip')).toBe('NUL_.zip');
        expect(sanitizePasteFilename('console.log')).toBe('console.log'); // prefix, not a device name
    });

    it('neutralizes cmd metachars % and ^', () => {
        expect(sanitizePasteFilename('%PATH%.txt')).toBe('_PATH_.txt');
        expect(sanitizePasteFilename('a^b.txt')).toBe('a_b.txt');
    });

    it('caps the basename by UTF-8 bytes and preserves the extension', () => {
        const long = 'x'.repeat(200) + '.pdf';
        const out = sanitizePasteFilename(long);
        expect(out.length).toBe(124); // 120-byte basename + '.pdf'
        expect(out.endsWith('.pdf')).toBe(true);
    });

    it('caps CJK names by bytes, not chars (a 70-char CJK name is 210 bytes)', () => {
        const cjk = '汉'.repeat(70) + '.txt';
        const out = sanitizePasteFilename(cjk);
        // 120-byte basename budget = 40 CJK chars; extension rides along.
        expect(out).toBe('汉'.repeat(40) + '.txt');
    });

    it('returns an empty string for junk so the caller can fall back', () => {
        expect(sanitizePasteFilename('')).toBe('');
        expect(sanitizePasteFilename('///')).toBe('');
        expect(sanitizePasteFilename(null)).toBe('');
    });
});

describe('isGenericClipboardName / pasteTargetName', () => {
    it('recognizes the nameless screenshot placeholders', () => {
        expect(isGenericClipboardName('image.png')).toBe(true);
        expect(isGenericClipboardName('image')).toBe(true);
        expect(isGenericClipboardName('Image-3.PNG')).toBe(true);
        expect(isGenericClipboardName('clipboard')).toBe(true);
        expect(isGenericClipboardName('clipboard.png')).toBe(true);
        expect(isGenericClipboardName('')).toBe(true);
        expect(isGenericClipboardName('report.pdf')).toBe(false);
    });

    it('keeps real file names', () => {
        expect(pasteTargetName({ name: 'report final.pdf' }, 'application/pdf', 1000)).toBe('report_final.pdf');
    });

    it('falls back to the timestamped name for generic/missing names', () => {
        expect(pasteTargetName({ name: 'image.png' }, 'image/png', 1725000000000))
            .toBe('omt-paste-1725000000000.png');
        expect(pasteTargetName({ name: '' }, 'application/zip', 1725000000000))
            .toBe('omt-paste-1725000000000.bin');
        expect(pasteTargetName({}, 'image/jpeg', 1725000000000))
            .toBe('omt-paste-1725000000000.jpg');
    });
});

describe('generatedPasteExtension / generatedPasteFilename', () => {
    it('maps common image mimes to conventional extensions', () => {
        expect(generatedPasteExtension('image/png')).toBe('png');
        expect(generatedPasteExtension('image/jpeg')).toBe('jpg');
        expect(generatedPasteExtension('image/webp')).toBe('webp');
        expect(generatedPasteExtension('image/x-ms-bmp')).toBe('bmp');
    });

    it('falls back to png for unknown image mimes, bin for non-images', () => {
        expect(generatedPasteExtension('image/')).toBe('png');
        expect(generatedPasteExtension('')).toBe('bin');
        expect(generatedPasteExtension('application/zip')).toBe('bin');
        expect(generatedPasteFilename('image/jpeg', 1725000000000)).toBe('omt-paste-1725000000000.jpg');
    });
});

describe('dedupePasteNames', () => {
    it('leaves unique names alone', () => {
        expect(dedupePasteNames(['a.pdf', 'b.pdf'])).toEqual(['a.pdf', 'b.pdf']);
    });

    it('suffixes in-batch collisions before the extension', () => {
        expect(dedupePasteNames(['a.pdf', 'a.pdf', 'a.pdf'])).toEqual(['a.pdf', 'a-2.pdf', 'a-3.pdf']);
        expect(dedupePasteNames(['image', 'image'])).toEqual(['image', 'image-2']);
    });

    it('does not jump over names that already exist', () => {
        expect(dedupePasteNames(['a.txt', 'a-2.txt', 'a.txt'])).toEqual(['a.txt', 'a-2.txt', 'a-3.txt']);
    });

    it('folds CASE when judging collisions (mac/Windows filesystems)', () => {
        // Every FOLDED name ends up distinct; each collision takes the
        // lowest free suffix.
        expect(dedupePasteNames(['A.pdf', 'a.pdf', 'a-2.pdf', 'A.pdf']))
            .toEqual(['A.pdf', 'a-2.pdf', 'a-2-2.pdf', 'A-3.pdf']);
    });
});

describe('joinPastePath', () => {
    it('joins posix-style dirs with /', () => {
        expect(joinPastePath('/tmp/omtc/robin', 'omt-paste-1.png')).toBe('/tmp/omtc/robin/omt-paste-1.png');
    });

    it('joins windows-style dirs with \\', () => {
        expect(joinPastePath('C:\\Users\\dev\\AppData\\Local\\Temp\\omtc\\dev', 'p.png'))
            .toBe('C:\\Users\\dev\\AppData\\Local\\Temp\\omtc\\dev\\p.png');
    });

    it('does not double the separator when the dir already ends with one', () => {
        expect(joinPastePath('/tmp/omtc/x/', 'p.png')).toBe('/tmp/omtc/x/p.png');
        expect(joinPastePath('C:\\tmp\\', 'p.png')).toBe('C:\\tmp\\p.png');
    });
});

describe('quotePastePath / buildPasteInjection', () => {
    it('posix: single-quotes and escapes interior single quotes', () => {
        expect(quotePastePath('/tmp/my files/a.pdf', 'linux')).toBe("'/tmp/my files/a.pdf'");
        expect(quotePastePath("/tmp/it's/a.pdf", 'darwin')).toBe("'/tmp/it'\\''s/a.pdf'");
        // os_icons classifies macOS as 'mac' — it must quote like posix.
        expect(quotePastePath('/tmp/my files/a.pdf', 'mac')).toBe("'/tmp/my files/a.pdf'");
        expect(quotePastePath('/tmp/$(x)/a.pdf', 'mac')).toBe("'/tmp/\$(x)/a.pdf'");
    });

    it('windows: double-quotes (sanitized names carry no quote chars)', () => {
        expect(quotePastePath('C:\\Users\\John Doe\\a.pdf', 'windows')).toBe('"C:\\Users\\John Doe\\a.pdf"');
    });

    it('unknown OS never quotes (callers must refuse to paste)', () => {
        expect(quotePastePath('/tmp/a b.pdf', null)).toBe('/tmp/a b.pdf');
    });

    it('brackets a single quoted path when the host enabled bracketed paste', () => {
        expect(buildPasteInjection(['/tmp/x.png'], 'linux', true)).toBe('\x1b[200~\'/tmp/x.png\'\x1b[201~');
    });

    it('space-joins quoted multi-paths into one paste', () => {
        expect(buildPasteInjection(['/tmp/a b.pdf', '/tmp/c.zip'], 'linux', false))
            .toBe("'/tmp/a b.pdf' '/tmp/c.zip'");
        expect(buildPasteInjection(['/tmp/a.pdf', '/tmp/b.zip'], 'windows', true))
            .toBe('\x1b[200~"/tmp/a.pdf" "/tmp/b.zip"\x1b[201~');
    });
});

describe('dir literal checks (windows quoting is not literal)', () => {
    it('flags windows only', () => {
        expect(dirNeedsLiteralCheck('windows')).toBe(true);
        expect(dirNeedsLiteralCheck('linux')).toBe(false);
        expect(dirNeedsLiteralCheck('mac')).toBe(false);
    });

    it('detects cmd / PowerShell metachars in user-typed dirs', () => {
        expect(dirHasShellMetachars('C:\\Users\\% public%')).toBe(true);
        expect(dirHasShellMetachars('/tmp/$(x)')).toBe(true);
        expect(dirHasShellMetachars('C:\\Users\\John Doe')).toBe(false);
        expect(dirHasShellMetachars('/tmp/plain')).toBe(false);
    });
});

describe('joinPastePath with a known OS', () => {
    it('uses the OS separator instead of sniffing the dir string', () => {
        expect(joinPastePath('/tmp/a\\b', 'p.pdf', 'linux')).toBe('/tmp/a\\b/p.pdf');
        expect(joinPastePath('C:\\tmp', 'p.pdf', 'windows')).toBe('C:\\tmp\\p.pdf');
        expect(joinPastePath('/tmp', 'p.pdf', 'mac')).toBe('/tmp/p.pdf');
        // unknown OS keeps the sniffing fallback
        expect(joinPastePath('/tmp', 'p.pdf', null)).toBe('/tmp/p.pdf');
    });
});

describe('needsPasteKeydownTakeover', () => {
    const omtnLinux = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 '
        + '(KHTML, like Gecko) Version/605.1.15 Safari/605.1.15';

    it('takes over on WebKitGTK (omtn-linux / Epiphany)', () => {
        expect(needsPasteKeydownTakeover(omtnLinux)).toBe(true);
    });

    it('leaves Chromium-shaped hosts on the native paste flow', () => {
        const webview2 = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 '
            + '(KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36 Edg/128.0.0.0';
        const chromeLinux = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 '
            + '(KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36';
        const androidWebView = 'Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 '
            + '(KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36';
        expect(needsPasteKeydownTakeover(webview2)).toBe(false);
        expect(needsPasteKeydownTakeover(chromeLinux)).toBe(false);
        expect(needsPasteKeydownTakeover(androidWebView)).toBe(false);
    });

    it('leaves Firefox and Apple platforms on their native paths', () => {
        const firefox = 'Mozilla/5.0 (X11; Linux x86_64; rv:130.0) Gecko/20100101 Firefox/130.0';
        const safariMac = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 '
            + '(KHTML, like Gecko) Version/17.4 Safari/605.1.15';
        const wkWebViewIos = 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) '
            + 'AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1';
        expect(needsPasteKeydownTakeover(firefox)).toBe(false);
        expect(needsPasteKeydownTakeover(safariMac)).toBe(false);
        expect(needsPasteKeydownTakeover(wkWebViewIos)).toBe(false);
    });

    it('is conservative on unknown agents', () => {
        expect(needsPasteKeydownTakeover('')).toBe(false);
        expect(needsPasteKeydownTakeover(undefined)).toBe(false);
    });
});
