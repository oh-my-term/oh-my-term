use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

struct Process {
    pid: u32,
    parent: u32,
    group: u32,
    session: u32,
    foreground_group: Option<u32>,
    started: u64,
    name: String,
}

impl Process {
    fn read(pid: u32) -> Option<Self> {
        let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
        // comm may contain parentheses, whitespace, and non-UTF-8 bytes.
        let stat = String::from_utf8_lossy(&stat);
        let (head, tail) = stat.rsplit_once(')')?;
        let fields: Vec<_> = tail.split_whitespace().collect();
        Some(Self {
            pid,
            name: head
                .split_once('(')?
                .1
                .chars()
                .filter(|ch| !ch.is_control())
                .collect(),
            parent: fields.get(1)?.parse().ok()?,
            group: fields.get(2)?.parse().ok()?,
            session: fields.get(3)?.parse().ok()?,
            foreground_group: fields.get(5)?.parse().ok(),
            started: fields.get(19)?.parse().ok()?,
        })
    }
}

#[derive(Serialize)]
struct Match {
    path: String,
    process: String,
    foreground: bool,
}

#[derive(Serialize)]
pub(crate) struct Matches {
    matches: Vec<Match>,
    complete: bool,
}

pub(crate) fn search(leader: u32, relative: &Path) -> Option<Matches> {
    let shell = Process::read(leader).filter(|p| p.session == leader)?;
    let namespace = fs::read_link("/proc/self/ns/mnt").ok()?;
    let root = fs::metadata("/proc/self/root").ok()?;
    let mut members = VecDeque::new();
    let mut children: HashMap<u32, Vec<Process>> = HashMap::new();
    for item in fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = item.file_name().to_str().and_then(|id| id.parse().ok()) else {
            continue;
        };
        let Some(proc) = Process::read(pid) else {
            continue;
        };
        if proc.session == leader {
            let foreground = Some(proc.group) == shell.foreground_group;
            members.push_back((proc, foreground));
        } else {
            children.entry(proc.parent).or_default().push(proc);
        }
    }
    // The session members are examined first. Some tools start children on
    // a new PTY; follow their parent chain and inherit their foreground rank.
    let mut found = BTreeMap::<PathBuf, Match>::new();
    let mut seen = HashSet::new();
    let mut complete = true;
    while let Some((proc, foreground)) = members.pop_front() {
        if !seen.insert(proc.pid) {
            continue;
        }
        if seen.len() > 256 || found.len() >= 24 {
            complete = false;
            break;
        }
        if let Some(descendants) = children.remove(&proc.pid) {
            members.extend(
                descendants
                    .into_iter()
                    .filter(|child| child.started >= proc.started)
                    .map(|child| (child, foreground)),
            );
        }
        let dir = PathBuf::from(format!("/proc/{}", proc.pid));
        // Files opens the target on omtc's filesystem. Skip private mount
        // namespaces and chroots where the same string could be another file.
        if fs::read_link(dir.join("ns/mnt")).ok().as_ref() != Some(&namespace)
            || !fs::metadata(dir.join("root"))
                .is_ok_and(|meta| (meta.dev(), meta.ino()) == (root.dev(), root.ino()))
        {
            complete = false;
            continue;
        }
        let cwd_link = dir.join("cwd");
        let Ok(cwd) = fs::read_link(&cwd_link) else {
            complete = false;
            continue;
        };
        let Ok(path) = fs::canonicalize(cwd.join(relative)) else {
            continue;
        };
        if !fs::metadata(&path).is_ok_and(|meta| meta.is_file() || meta.is_dir()) {
            continue;
        }
        if !Process::read(proc.pid).is_some_and(|current| {
            current.started == proc.started
                && current.parent == proc.parent
                && current.session == proc.session
                && current.group == proc.group
        }) || fs::read_link(cwd_link).ok().as_ref() != Some(&cwd)
        {
            complete = false;
            continue;
        }
        let Some(text) = path
            .to_str()
            .filter(|text| !text.chars().any(char::is_control))
        else {
            complete = false;
            continue;
        };
        if foreground || !found.contains_key(&path) {
            let hit = Match {
                path: text.into(),
                process: proc.name,
                foreground,
            };
            found.insert(path, hit);
        }
    }
    if Process::read(leader).is_none_or(|current| current.started != shell.started) {
        return None;
    }
    let mut matches: Vec<_> = found.into_values().collect();
    matches.sort_by_key(|hit| !hit.foreground);
    Some(Matches { matches, complete })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn resolves_against_a_live_pty_working_directory() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("README.md"), b"").unwrap();
        let args = [
            "-c".into(),
            "cd project && : > ready && exec sleep 10".into(),
        ];
        let pane = crate::pty::start_pty(
            "path-lookup",
            "/bin/sh",
            &args,
            temp.path().to_str().unwrap(),
            &HashMap::new(),
            80,
            24,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !project.join("ready").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let matches = search(pane.pid(), Path::new("README.md")).unwrap().matches;
        pane.kill();
        assert_eq!(matches.len(), 1);
        assert_eq!(Path::new(&matches[0].path), project.join("README.md"));
        assert!(matches[0].foreground);
    }
}
