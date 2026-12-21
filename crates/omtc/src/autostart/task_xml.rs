//! Pure parsing for the Windows scheduled task's XML definition
//! (`schtasks /Query /TN OhMyTerm /XML`), used by the gitea#29 launcher
//! retirement to judge task staleness and completion. The verbose LIST
//! listing is unusable for this: its field labels are localized (a Chinese
//! host does not say "Task To Run"), and scanning the whole listing let an
//! unrelated command with an omtc-named working directory pass as clean
//! (codex round 3). Kept free of cfg gates so the parsing is unit-tested
//! on every platform (there is no Windows CI); the schtasks invocation
//! itself stays in windows.rs.

/// Decode schtasks /XML stdout: UTF-16 LE with a BOM in the usual case,
/// plain bytes otherwise (a UTF-8 BOM is stripped).
pub fn decode_output(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let words: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&words);
    }
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    String::from_utf8_lossy(stripped).into_owned()
}

/// All occurrences of one element's trimmed text content, matched
/// ASCII-case-insensitively (the Task Scheduler schema spells PascalCase;
/// match defensively). A longer element with the same prefix does not
/// match. A task definition may legally carry several Exec actions (up to
/// 32), so single-element accessors are not enough — callers must judge
/// EVERY action (codex round 4: an omtc.exe action followed by an
/// OMTC-LAUNCHER.EXE action read as "clean" when only the first was
/// checked). A self-closing tag contributes "".
pub fn element_texts(xml: &str, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (pos, _) in xml.match_indices('<') {
        let after = &xml[pos + 1..];
        let Some(rest) = strip_prefix_ignore_ascii_case(after, name) else {
            continue;
        };
        // A real tag boundary, not a longer element name (<Command> vs
        // <CommandExtra>).
        if !rest.starts_with(['>', '/', ' ', '\t', '\r', '\n']) {
            continue;
        }
        if rest.starts_with('/') {
            out.push(String::new()); // self-closing <name/>
            continue;
        }
        // 'gt' is ASCII, so this byte offset is always a char boundary.
        let Some(gt) = rest.find('>') else {
            continue;
        };
        let content_start = pos + 1 + name.len() + gt + 1;
        let Some(close) = find_close_tag(xml, name, content_start) else {
            continue;
        };
        out.push(xml[content_start..close].trim().to_string());
    }
    out
}

/// Whether the task's Exec commands are exactly `expected` — EVERY one of
/// them (ignoring surrounding quotes and ASCII case; NTFS preserves case,
/// so an uppercased spelling of the same path must still count). No
/// Command element at all, or any action pointing elsewhere, is a no.
pub fn command_matches(xml: &str, expected: &str) -> bool {
    let commands = element_texts(xml, "Command");
    !commands.is_empty()
        && commands
            .iter()
            .all(|cmd| cmd.trim().trim_matches('"').eq_ignore_ascii_case(expected))
}

/// Whether any of the task's actions still uses a retired spelling: the
/// pre-3.43 `terminal daemon` arguments, or the retired omtc-launcher
/// binary (gitea#29). Judged from the Exec actions only.
pub fn action_is_stale(xml: &str) -> bool {
    let mentions_retired = |texts: &[String]| {
        texts.iter().any(|t| {
            let lower = t.to_lowercase();
            lower.contains("terminal daemon") || lower.contains("omtc-launcher")
        })
    };
    mentions_retired(&element_texts(xml, "Command"))
        || mentions_retired(&element_texts(xml, "Arguments"))
}

fn find_close_tag(xml: &str, name: &str, from: usize) -> Option<usize> {
    let mut search = from;
    while let Some(found) = xml[search..].find('<') {
        let abs = search + found;
        let is_our_close = xml[abs + 1..]
            .strip_prefix('/')
            .and_then(|rest| strip_prefix_ignore_ascii_case(rest, name))
            .is_some_and(|tail| tail.starts_with('>'));
        if is_our_close {
            return Some(abs);
        }
        search = abs + 1;
    }
    None
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
<Task xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\" version=\"1.2\">\n  \
<Actions Context=\"Author\">\n    <Exec>\n      \
<Command>C:\\Users\\x\\.omt\\omtc.exe</Command>\n      \
<Arguments>start</Arguments>\n      \
<WorkingDirectory>C:\\Users\\x\\.omt</WorkingDirectory>\n    \
</Exec>\n  </Actions>\n</Task>\n";

    #[test]
    fn decodes_utf16_le_with_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend("Command".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_output(&bytes), "Command");
    }

    #[test]
    fn decodes_plain_bytes_and_strips_utf8_bom() {
        assert_eq!(decode_output(b"plain"), "plain");
        assert_eq!(decode_output(&[0xEF, 0xBB, 0xBF, b'x']), "x");
    }

    #[test]
    fn element_texts_finds_exec_fields() {
        assert_eq!(
            element_texts(SAMPLE, "Command"),
            [r"C:\Users\x\.omt\omtc.exe"]
        );
        assert_eq!(element_texts(SAMPLE, "Arguments"), ["start"]);
        assert_eq!(
            element_texts(SAMPLE, "WorkingDirectory"),
            [r"C:\Users\x\.omt"]
        );
    }

    #[test]
    fn element_texts_is_case_insensitive_and_rejects_longer_names() {
        let xml = "<t><COMMAND>a</COMMAND><Cmd>b</Cmd></t>";
        assert_eq!(element_texts(xml, "Command"), ["a"]);
        assert_eq!(element_texts(xml, "Cmd"), ["b"]);
        assert!(element_texts(xml, "Comman").is_empty());
    }

    #[test]
    fn element_texts_handles_attributes_self_closing_and_multibyte() {
        let xml = "<Command attr=\"1\">中文路径</Command><Empty/>";
        assert_eq!(element_texts(xml, "Command"), ["中文路径"]);
        assert_eq!(element_texts(xml, "Empty"), [""]);
    }

    #[test]
    fn element_texts_collects_every_occurrence() {
        let xml = "<Command>a</Command><Command>b</Command>";
        assert_eq!(element_texts(xml, "Command"), ["a", "b"]);
    }

    #[test]
    fn command_matches_exact_and_quoted_and_case_folded() {
        assert!(command_matches(SAMPLE, r"c:\users\X\.omt\OMTC.exe"));
        assert!(command_matches(
            "<Command>\"C:\\a\\omtc.exe\"</Command>",
            r"C:\a\omtc.exe"
        ));
        assert!(!command_matches(
            SAMPLE,
            r"C:\Users\x\.omt\omtc-launcher.exe"
        ));
    }

    #[test]
    fn command_requires_the_element() {
        assert!(!command_matches("<Arguments>start</Arguments>", "whatever"));
    }

    #[test]
    fn stale_detects_retired_spellings_case_insensitively() {
        let upper = "<Command>C:\\A\\OMTC-LAUNCHER.EXE</Command><Arguments>start</Arguments>";
        assert!(action_is_stale(upper));
        let old_args = format!(
            "<Command>{}</Command><Arguments>terminal daemon</Arguments>",
            r"C:\a\omtc.exe"
        );
        assert!(action_is_stale(&old_args));
        assert!(!action_is_stale(SAMPLE));
    }

    /// codex round 3 counterexample: an unrelated command must not pass as
    /// ours (or as stale) just because another field mentions omtc.
    #[test]
    fn unrelated_command_with_omtc_workdir_is_never_ours_nor_stale() {
        let xml = "<Exec><Command>C:\\tools\\unrelated.exe</Command><Arguments></Arguments>\
<WorkingDirectory>C:\\tools\\omtc</WorkingDirectory></Exec>";
        assert!(!action_is_stale(xml));
        assert!(!command_matches(xml, r"C:\Users\x\.omt\omtc.exe"));
    }

    /// codex round 4 counterexample: a task definition may carry several
    /// Exec actions. With only the first Command checked, an omtc.exe
    /// action followed by an OMTC-LAUNCHER.EXE action read as clean and
    /// green-lit deleting the launcher the second action still runs. Every
    /// action must be judged.
    #[test]
    fn multi_exec_task_with_launcher_action_is_stale_and_not_clean() {
        let xml = "<Actions>\
<Exec><Command>C:\\Users\\x\\.omt\\omtc.exe</Command><Arguments>start</Arguments></Exec>\
<Exec><Command>C:\\Users\\x\\.omt\\OMTC-LAUNCHER.EXE</Command><Arguments>start</Arguments></Exec>\
</Actions>";
        assert!(
            action_is_stale(xml),
            "the second action still runs the retired launcher — must migrate"
        );
        assert!(
            !command_matches(xml, r"C:\Users\x\.omt\omtc.exe"),
            "not every action points at omtc — must not green-light deletion"
        );
    }

    #[test]
    fn multi_exec_task_all_omtc_is_clean() {
        let xml = "<Actions>\
<Exec><Command>C:\\Users\\x\\.omt\\omtc.exe</Command><Arguments>start</Arguments></Exec>\
<Exec><Command>c:\\users\\x\\.omt\\OMTC.EXE</Command><Arguments>start</Arguments></Exec>\
</Actions>";
        assert!(!action_is_stale(xml));
        assert!(command_matches(xml, r"C:\Users\x\.omt\omtc.exe"));
    }
}
