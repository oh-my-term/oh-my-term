//! Linux autostart via user crontab (replaces prior systemd-user mechanism).
//! See: (archived specs, see git history)

use anyhow::{anyhow, Context, Result};
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const BEGIN_MARKER: &str = "# BEGIN omtc-autostart";
const END_MARKER: &str = "# END omtc-autostart";
const PAUSED_PREFIX: &str = "# PAUSED: ";
const DEFAULT_PATH_ENV: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn cron_path(path: &Path) -> Result<String> {
    let value = path
        .to_str()
        .ok_or_else(|| anyhow!("autostart path must be valid UTF-8"))?;
    if value.contains(['\n', '\r']) {
        return Err(anyhow!("autostart path must not contain a newline"));
    }
    // Percent is processed by cron BEFORE the shell, even inside quotes.
    // Quote each piece separately so a path's backslash cannot swallow the
    // escape protecting the following percent from cron.
    Ok(value
        .split('%')
        .map(|piece| format!("'{}'", piece.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join("\\%"))
}

/// True when `trimmed` begins with `marker` AND the byte immediately after the
/// marker (if any) is a word boundary — space or `(`. Guards against false
/// positives like `# BEGIN omtc-autostart-monitoring` matching `BEGIN_MARKER`.
fn line_starts_with_marker(trimmed: &str, marker: &str) -> bool {
    if !trimmed.starts_with(marker) {
        return false;
    }
    match trimmed.as_bytes().get(marker.len()) {
        None => true, // bare marker, end of line
        Some(b) => matches!(b, b' ' | b'\t' | b'('),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BlockState {
    Absent,
    Active,
    Paused,
    Mixed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Inspect,
    Enable,
    Disable,
    DisableForUninstall,
    Pause,
    Resume,
    Migrate,
}

// Match the executable as a word, including the pre-#11 unquoted spelling.
// Looking for its basename anywhere in a line also matches arguments, comments
// and installations belonging to a different HOME or OMT_DIR.
fn after_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(word)?;
    rest.starts_with([' ', '\t']).then(|| rest.trim_start())
}

struct Job<'a> {
    prefix: &'a str,
    suffix: &'a str,
    paused: bool,
    launcher: bool,
    legacy: bool,
}

struct CronPaths {
    home: PathBuf,
    account_home: Option<PathBuf>,
    omtc: PathBuf,
    launcher: PathBuf,
    log: PathBuf,
}

impl CronPaths {
    fn current() -> Self {
        let config = omtc_lib::config::ClientConfig::default_config_path();
        Self {
            home: config
                .parent()
                .and_then(Path::parent)
                .unwrap_or(Path::new(""))
                .to_path_buf(),
            account_home: cron_account_home(),
            omtc: omt_common::paths::omtc_path(),
            launcher: omt_common::paths::omtc_launcher_path(),
            log: omt_common::paths::autostart_log_path(),
        }
    }

    fn render_block(&self) -> Result<String> {
        let dir = self.omtc.parent().expect("omtc has a parent path");
        anyhow::ensure!(
            self.home.is_absolute() && dir.is_absolute(),
            "omtc autostart requires absolute HOME and OMT_DIR paths"
        );
        let cmd = format!(
            "{DEFAULT_PATH_ENV} HOME={} OMT_DIR={} exec {} start >> {} 2>&1",
            cron_path(&self.home)?,
            cron_path(dir)?,
            cron_path(&self.omtc)?,
            cron_path(&self.log)?
        );
        Ok(format!(
            "{BEGIN_MARKER} (DO NOT EDIT — managed by `omtc autostart`)\n\
             @reboot    {cmd}\n\
             * * * * *  {cmd}\n\
             {END_MARKER}\n"
        ))
    }

    fn matches_scope(&self, inline: CronEnv<'_>, table: CronEnv<'_>) -> bool {
        let home_matches = match inline.home {
            Some(home) => matches_cron_path(home, &self.home),
            None => {
                table.home.map(Path::new).or(self.account_home.as_deref())
                    == Some(self.home.as_path())
            }
        };
        let dir = self.omtc.parent().expect("omtc has a parent path");
        // Old entries used the installed executable's absolute path without
        // assigning OMT_DIR. Keep identifying them by that path when unset.
        let dir_matches = match inline.dir {
            Some(override_dir) => matches_cron_path(override_dir, dir),
            None => table.dir.is_none_or(|override_dir| Path::new(override_dir) == dir),
        };
        home_matches && dir_matches
    }

    fn job<'a>(&self, line: &'a str, launch: LaunchCommand<'a>) -> Option<Job<'a>> {
        let launcher = matches_cron_path(launch.program, &self.launcher);
        if !launcher && !matches_cron_path(launch.program, &self.omtc) {
            return None;
        }
        let args = launch.args;
        let (suffix, legacy) = if let Some(rest) = args.strip_prefix("terminal daemon") {
            (rest, true)
        } else {
            (args.strip_prefix("start")?, false)
        };
        // The old management commands (e.g. "terminal daemon list") and
        // compound shell commands are never autostart entries.
        if !suffix.trim().is_empty() {
            let log = suffix.trim_start().strip_prefix(">>")?.trim_start();
            let (log, rest) = split_cron_word(log)?;
            if !matches_cron_path(log, &self.log) || rest.trim() != "2>&1" {
                return None;
            }
        }
        Some(Job {
            prefix: &line[..line.len() - if launcher { launch.cmd.len() } else { args.len() }],
            suffix,
            paused: launch.paused,
            launcher,
            legacy,
        })
    }

    fn edit(&self, input: &str, edit: Edit) -> Result<(BlockState, String)> {
        let mut replacement = (edit == Edit::Enable).then(|| self.render_block()).transpose()?;
        let mut out = String::with_capacity(input.len());
        let (mut active, mut paused) = (false, false);
        let mut table_env = CronEnv::default();
        let mut rest = input;
        while !rest.is_empty() {
            let mut lines = rest.split_inclusive('\n');
            let first = lines.next().unwrap();
            rest = &rest[first.len()..];
            let managed = line_starts_with_marker(first.trim(), BEGIN_MARKER);
            let mut body = first;
            let mut end = None;
            if managed {
                let mut len = 0;
                for line in lines {
                    if line_starts_with_marker(line.trim(), BEGIN_MARKER) {
                        break;
                    }
                    if line_starts_with_marker(line.trim(), END_MARKER) {
                        end = Some(line);
                        break;
                    }
                    len += line.len();
                }
                body = &rest[..len];
                rest = &rest[len + end.map_or(0, str::len)..];
            }
            let start = out.len();
            if managed {
                out.push_str(first);
            }
            let mut removed = false;
            let mut foreign_job = false;
            let mut in_block = managed;
            for line in body.split_inclusive('\n') {
                if let Some((name, value)) = line.trim().split_once('=')
                    && table_env.set(name.trim_end(), cron_env_value(value))
                {
                    if end.is_none() {
                        in_block = false;
                    }
                    out.push_str(line);
                    continue;
                }
                let launch = launch_command(line);
                let Some((job, inline_env)) = launch
                    .and_then(|launch| self.job(line, launch).map(|job| (job, launch.env)))
                    .filter(|(job, _)| in_block || job.launcher || edit == Edit::DisableForUninstall)
                else {
                    let other_installation = launch.is_some_and(LaunchCommand::looks_like_start);
                    if edit == Edit::DisableForUninstall {
                        let line = line.trim();
                        if other_installation
                            || (in_block
                                && !line.is_empty()
                                && (!line.starts_with('#') || line.starts_with(PAUSED_PREFIX)))
                        {
                            anyhow::bail!(
                                "crontab 中存在无法归属当前安装的 omtc 自启项，请用 `crontab -l` 核对其路径"
                            );
                        }
                    }
                    // An unfinished block ends at the first unrelated line.
                    if other_installation {
                        foreign_job |= in_block;
                    } else if end.is_none() {
                        in_block = false;
                    }
                    out.push_str(line);
                    continue;
                };
                if !self.matches_scope(inline_env, table_env) {
                    if edit == Edit::DisableForUninstall {
                        anyhow::bail!(
                            "crontab 的 HOME 或 OMT_DIR 与当前安装不一致，请用 `crontab -l` 核对"
                        );
                    }
                    foreign_job |= in_block;
                    out.push_str(line);
                    continue;
                }
                paused |= job.paused;
                active |= !job.paused;
                match edit {
                    Edit::Disable | Edit::DisableForUninstall | Edit::Enable => removed |= in_block,
                    Edit::Pause if !job.paused => {
                        out.push_str(PAUSED_PREFIX);
                        out.push_str(line);
                    }
                    Edit::Resume if job.paused => {
                        out.push_str(&line.replacen(PAUSED_PREFIX, "", 1))
                    }
                    Edit::Migrate if job.legacy || job.launcher => {
                        // A standalone launcher line still needs to be identifiable
                        // as ours after the retired launcher is removed.
                        if !in_block {
                            out.push_str(BEGIN_MARKER);
                            out.push('\n');
                        }
                        out.push_str(job.prefix);
                        if job.launcher {
                            out.push_str(&cron_path(&self.omtc)?);
                            out.push(' ');
                        }
                        out.push_str("start");
                        out.push_str(job.suffix);
                        if !in_block {
                            if !out.ends_with('\n') {
                                out.push('\n');
                            }
                            out.push_str(END_MARKER);
                            out.push('\n');
                        }
                    }
                    _ => out.push_str(line),
                }
            }
            if managed && removed && !foreign_job && (end.is_none() || out.len() == start + first.len())
            {
                // Replace the first owned block in place. Keep both markers
                // around any surviving commands from another installation.
                out.replace_range(
                    start..start + first.len(),
                    replacement.take().as_deref().unwrap_or(""),
                );
            } else if let Some(end) = end {
                out.push_str(end);
            }
        }
        if let Some(block) = replacement {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&block);
        }
        let state = match (active, paused) {
            (false, false) => BlockState::Absent,
            (true, false) => BlockState::Active,
            (false, true) => BlockState::Paused,
            (true, true) => BlockState::Mixed,
        };
        Ok((state, out))
    }
}

#[derive(Clone, Copy, Default)]
struct CronEnv<'a> {
    home: Option<&'a str>,
    dir: Option<&'a str>,
}

impl<'a> CronEnv<'a> {
    fn set(&mut self, name: &str, value: &'a str) -> bool {
        match name {
            "HOME" => self.home = Some(value),
            "OMT_DIR" => self.dir = Some(value),
            _ => return false,
        }
        true
    }
}

fn cron_env_value(value: &str) -> &str {
    let value = value.trim();
    for quote in ['\'', '"'] {
        if let Some(literal) = value
            .strip_prefix(quote)
            .and_then(|value| value.strip_suffix(quote))
        {
            return literal;
        }
    }
    value
}

// These words contain literal paths written by omtc or the older plain path
// spelling. Reject shell substitutions and unescaped cron percent characters.
fn matches_cron_path(word: &str, path: &Path) -> bool {
    let Some(value) = path.to_str() else {
        return false;
    };
    cron_path(path).is_ok_and(|quoted| quoted == word)
        || (word == value
            && !value.chars().any(|ch| {
                ch.is_ascii_whitespace() || "\\'\"%`;|&<>()$*?[]{}~#".contains(ch)
            }))
        || (!value.contains(['\\', '"', '$', '`', '%', '\r', '\n'])
            && word
                .strip_prefix('"')
                .and_then(|word| word.strip_suffix('"'))
                == Some(value))
}

// Split one shell word without interpreting it. This keeps the original slices
// for migration and accepts the adjacent quoted fragments emitted by cron_path.
fn split_cron_word(command: &str) -> Option<(&str, &str)> {
    let mut chars = command.char_indices();
    let mut quote = None;
    while let Some((index, ch)) = chars.next() {
        match (quote, ch) {
            (Some(delimiter), ch) if delimiter == ch => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None | Some('"'), '\\') => {
                chars.next()?;
            }
            (None, ' ' | '\t') => return Some((&command[..index], command[index..].trim_start())),
            (_, '\r' | '\n') => break,
            _ => {}
        }
    }
    None
}

#[derive(Clone, Copy)]
struct LaunchCommand<'a> {
    cmd: &'a str,
    program: &'a str,
    args: &'a str,
    paused: bool,
    env: CronEnv<'a>,
}

impl LaunchCommand<'_> {
    fn looks_like_start(self) -> bool {
        let program = self.program.trim_end_matches(['\'', '"']);
        (program.ends_with("/omtc") || program.ends_with("/omtc-launcher"))
            && (self.args.starts_with("start") || self.args.starts_with("terminal daemon"))
    }
}

fn launch_command(line: &str) -> Option<LaunchCommand<'_>> {
    let trimmed = line.trim_start();
    let paused = trimmed.strip_prefix(PAUSED_PREFIX);
    let mut cmd = paused.unwrap_or(trimmed).trim_start();
    if let Some(rest) = after_word(cmd, "@reboot") {
        cmd = rest;
    } else {
        for _ in 0..5 {
            cmd = after_word(cmd, "*")?;
        }
    }
    let mut env = CronEnv::default();
    loop {
        let (word, rest) = split_cron_word(cmd)?;
        let Some((name, value)) = word.split_once('=') else {
            break;
        };
        if name != "PATH" && !env.set(name, value) {
            break;
        }
        cmd = rest;
    }
    let cmd = after_word(cmd, "exec").unwrap_or(cmd);
    let (program, args) = split_cron_word(cmd)?;
    Some(LaunchCommand {
        cmd,
        program,
        args,
        paused: paused.is_some(),
        env,
    })
}

// Cron defaults HOME from the account database. The caller may have overridden
// its own HOME while editing that same UID's crontab.
fn cron_account_home() -> Option<PathBuf> {
    let mut buffer = vec![0; 1024];
    loop {
        let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: the passwd record and its string buffer both outlive the call
        // and pw_dir is copied before either is released.
        let code = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                record.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        if code != libc::ERANGE {
            if code != 0 || result.is_null() {
                return None;
            }
            // SAFETY: on success result points at the initialized record.
            let home = unsafe { (*result).pw_dir };
            if home.is_null() {
                return None;
            }
            // SAFETY: the non-null field points to a NUL-terminated string in buffer.
            let home = unsafe { CStr::from_ptr(home) };
            return Some(PathBuf::from(OsStr::from_bytes(home.to_bytes())));
        }
        buffer.resize(buffer.len() * 2, 0);
    }
}

/// Pure: turn a `crontab -l` outcome into a crontab string or an error.
/// An empty schedule is reported as exit 1 with no stdout. Cronie and
/// Vixie cron say "no crontab". BusyBox may instead report a missing spool file.
/// Never interpret a signal or a partial read as permission to start over.
fn parse_crontab_l_result(exit_code: i32, stdout: &str, stderr: &str) -> Result<String> {
    if exit_code == 0 {
        return Ok(stdout.to_string());
    }
    let diagnostic = stderr.trim();
    let busybox_missing = diagnostic
        .strip_prefix("crontab: can't open '")
        .is_some_and(|rest| rest.ends_with("': No such file or directory"));
    if exit_code == 1
        && stdout.is_empty()
        && (diagnostic.is_empty()
            || diagnostic.to_lowercase().contains("no crontab")
            || busybox_missing)
    {
        return Ok(String::new());
    }
    Err(anyhow!("crontab -l failed (exit {exit_code}): {diagnostic}"))
}

fn read_crontab_safe() -> Result<String> {
    let out = Command::new("crontab")
        .env("LC_ALL", "C")
        .arg("-l")
        .output()
        .context("spawn `crontab -l`")?;
    let code = out.status.code().unwrap_or(-1);
    let stdout = std::str::from_utf8(&out.stdout).context("crontab output is not valid UTF-8")?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    parse_crontab_l_result(code, stdout, &stderr)
}

fn ensure_crontab_available() -> Result<()> {
    let out = Command::new("which").arg("crontab").output();
    if matches!(&out, Ok(o) if o.status.success()) {
        Ok(())
    } else {
        Err(anyhow!(
            "omtc autostart requires `crontab`. Install it with `sudo apt install cron` \
             (Debian/Ubuntu) or `sudo dnf install cronie` (RHEL/Fedora)."
        ))
    }
}

fn ensure_cron_daemon_running() -> Result<()> {
    for name in ["cron", "crond"] {
        let out = Command::new("pgrep").arg("-x").arg(name).output();
        if matches!(&out, Ok(o) if o.status.success()) {
            return Ok(());
        }
    }
    Err(anyhow!(
        "cron daemon is not running. Start it with `sudo systemctl start cron` \
         (Debian/Ubuntu) or `sudo systemctl start crond` (RHEL/Fedora)."
    ))
}

/// Create a secure (mode 0600, O_CREAT|O_EXCL via tempfile) temp file holding
/// `contents`, in `$XDG_RUNTIME_DIR` if available, else `std::env::temp_dir`.
/// Returns the NamedTempFile guard AND its path; drop the guard to unlink.
fn create_secure_crontab_tmpfile(contents: &str) -> Result<(tempfile::NamedTempFile, PathBuf)> {
    use std::io::Write;
    let dir: PathBuf = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let mut tmp = tempfile::Builder::new()
        .prefix("omtc-crontab-")
        .suffix(".tmp")
        .tempfile_in(&dir)
        .context("create secure tmp crontab")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600))
            .context("chmod 0600")?;
    }
    tmp.write_all(contents.as_bytes())
        .context("write tmp crontab")?;
    tmp.as_file_mut().sync_all().ok(); // best-effort flush
    let path = tmp.path().to_path_buf();
    Ok((tmp, path))
}

fn write_crontab_atomically(contents: &str) -> Result<()> {
    let (tmp, path) = create_secure_crontab_tmpfile(contents)?;
    let status = Command::new("crontab")
        .arg(path.as_os_str())
        .status()
        .with_context(|| format!("spawn `crontab {}`", path.display()))?;
    // Drop tmp regardless; if unlink fails tempfile logs via its Drop impl.
    drop(tmp);
    if !status.success() {
        return Err(anyhow!(
            "`crontab <tmpfile>` exited with {status}; crontab was NOT updated"
        ));
    }
    Ok(())
}

fn kick_off_immediate_start() {
    let omtc = omt_common::paths::omtc_path();
    if !omtc.exists() {
        return;
    }
    let mut cmd = Command::new(&omtc);
    cmd.args(["start"]);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: pre_exec runs in the child's post-fork/pre-exec context where
        // only async-signal-safe functions may be called (see signal-safety(7)
        // and std::os::unix::process::CommandExt::pre_exec). libc::setsid() is
        // async-signal-safe per POSIX. It creates a new session so the child
        // is detached from the parent's controlling terminal; SIGHUP / tty
        // close from the cron session do not propagate to the spawned daemon.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let _ = cmd.spawn();
}

fn terminal_pid_path() -> PathBuf {
    omtc_lib::config::ClientConfig::default_config_path()
        .parent()
        .unwrap_or_else(|| Path::new("/tmp"))
        .join("terminal.pid")
}

fn unit_path_systemd_legacy() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".config/systemd/user/omtc.service")
}

fn migrate_systemd_if_present() {
    let path = unit_path_systemd_legacy();
    if !path.exists() {
        return;
    }
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "--now", "omtc.service"])
        .status();
    let _ = std::fs::remove_file(&path);
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status();
}

struct CrontabLock {
    _file: std::fs::File,
}

fn default_crontab_lock_dir() -> PathBuf {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    let euid = unsafe { libc::geteuid() };
    if let Some(dir) = std::env::var_os("OMT_CRONTAB_LOCK_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
    {
        return dir;
    }
    // Prefer the real passwd account home (independent of $HOME and
    // $XDG_RUNTIME_DIR) so interactive shells, cron shells, and custom-HOME
    // installs for the same OS UID all serialize on the same private directory.
    if let Some(account_home) = cron_account_home() {
        let dir = account_home.join(".cache").join("oh-my-term");
        let _ = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir);
        if std::fs::metadata(&dir).is_ok_and(|m| m.is_dir() && m.uid() == euid) {
            return dir;
        }
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_dir() && m.uid() == euid)
        })
    {
        return dir;
    }
    std::env::temp_dir()
}

fn acquire_crontab_lock_in(dir: &Path) -> Result<CrontabLock> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::unix::io::AsRawFd as _;
    let euid = unsafe { libc::geteuid() };
    let lock_path = dir.join(format!("omtc-crontab-{euid}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .with_context(|| format!("open crontab lock {}", lock_path.display()))?;
    let meta = file.metadata().context("stat crontab lock")?;
    anyhow::ensure!(
        meta.is_file() && meta.uid() == euid,
        "refusing unsafe crontab lock file {}",
        lock_path.display()
    );
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            return Ok(CrontabLock { _file: file });
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err).with_context(|| format!("flock {}", lock_path.display()));
    }
}

fn acquire_crontab_lock() -> Result<CrontabLock> {
    acquire_crontab_lock_in(&default_crontab_lock_dir())
}

fn apply_edit_with_ops(
    paths: &CronPaths,
    edit: Edit,
    lock_dir: &Path,
    read_table: impl Fn() -> Result<String>,
    write_table: impl Fn(&str) -> Result<()>,
) -> Result<(BlockState, bool)> {
    let _lock = acquire_crontab_lock_in(lock_dir)?;
    let old = read_table()?;
    let (state, new) = paths.edit(&old, edit)?;
    let changed = old != new;
    if changed {
        anyhow::ensure!(
            read_table()? == old,
            "crontab changed externally while editing; verify and retry"
        );
        write_table(&new)?;
    }
    Ok((state, changed))
}

fn apply_edit(edit: Edit) -> Result<(BlockState, bool)> {
    apply_edit_with_ops(
        &CronPaths::current(),
        edit,
        &default_crontab_lock_dir(),
        read_crontab_safe,
        write_crontab_atomically,
    )
}

pub fn install() -> Result<()> {
    ensure_crontab_available()?;
    ensure_cron_daemon_running()?;
    apply_edit(Edit::Enable)?;
    migrate_systemd_if_present();
    kick_off_immediate_start();
    Ok(())
}

pub fn migrate_legacy_spelling() -> Result<bool> {
    Ok(apply_edit(Edit::Migrate)?.1)
}

pub fn uninstall() -> Result<()> {
    apply_edit(Edit::Disable)?;
    migrate_systemd_if_present();
    Ok(())
}

pub fn disable_for_uninstall() -> Result<()> {
    let _lock = acquire_crontab_lock()?;
    let old = match read_crontab_safe() {
        Ok(table) => table,
        Err(error) if error.downcast_ref::<std::io::Error>().is_some_and(|error| {
            error.kind() == std::io::ErrorKind::NotFound
        }) && no_cron_installation()? => String::new(),
        Err(error) => return Err(error),
    };
    let (_, new) = CronPaths::current().edit(&old, Edit::DisableForUninstall)?;
    disable_legacy_unit_for_uninstall()?;
    if old != new {
        anyhow::ensure!(
            read_crontab_safe()? == old,
            "crontab 已发生变动，请核对后重试"
        );
        write_crontab_atomically(&new)?;
    }
    Ok(())
}

fn no_cron_installation() -> Result<bool> {
    for dir in ["/usr/bin", "/usr/sbin", "/bin", "/sbin"] {
        for program in ["crontab", "cron", "crond"] {
            if Path::new(dir).join(program).try_exists()? {
                return Ok(false);
            }
        }
    }
    let user = Command::new("id").arg("-un").output().context("id -un")?;
    anyhow::ensure!(user.status.success(), "无法核对当前用户的 cron 任务");
    let user = std::str::from_utf8(&user.stdout)?.trim();
    anyhow::ensure!(
        !user.is_empty() && Path::new(user).file_name().is_some_and(|name| name == user),
        "无法核对当前用户的 cron 任务"
    );
    for dir in ["/var/spool/cron/crontabs", "/var/spool/cron", "/etc/crontabs"] {
        if Path::new(dir).join(user).try_exists()? {
            return Ok(false);
        }
    }
    Ok(ensure_cron_daemon_running().is_err())
}

fn disable_legacy_unit_for_uninstall() -> Result<()> {
    let unit = unit_path_systemd_legacy();
    let body = match std::fs::read_to_string(&unit) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("读取 {}", unit.display())),
    };
    let paths = CronPaths::current();
    let mut commands = body
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ExecStart="));
    let known_start = commands.next().is_some_and(|command| {
        [&paths.omtc, &paths.launcher].into_iter().any(|path| {
            let Some(path) = path.to_str() else {
                return false;
            };
            after_word(command, path)
                .is_some_and(|args| matches!(args, "start" | "terminal daemon"))
        })
    });
    if !known_start || commands.next().is_some() {
        anyhow::bail!(
            "无法确认旧自启服务 {} 属于此安装，请核对 ExecStart 后重试",
            unit.display()
        );
    }
    let output = Command::new("systemctl")
        .args([
            "--user",
            "show",
            "--property=FragmentPath,DropInPaths",
            "omtc.service",
        ])
        .output()
        .context("systemctl --user show omtc.service")?;
    let properties = std::str::from_utf8(&output.stdout)?;
    let fragment = properties
        .lines()
        .find_map(|line| line.strip_prefix("FragmentPath="));
    let drop_ins = properties
        .lines()
        .find_map(|line| line.strip_prefix("DropInPaths="));
    if !output.status.success()
        || fragment.map(Path::new) != Some(unit.as_path())
        || drop_ins != Some("")
    {
        anyhow::bail!(
            "无法确认生效的 omtc.service 配置，请运行 `systemctl --user cat omtc.service` 核对"
        );
    }
    let status = Command::new("systemctl")
        .args(["--user", "disable", "omtc.service"])
        .status()
        .context("systemctl --user disable omtc.service")?;
    anyhow::ensure!(status.success(), "无法停用旧服务 omtc.service（{status}）");
    std::fs::remove_file(&unit).with_context(|| format!("移除 {}", unit.display()))?;
    let status = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status()
        .context("systemctl --user daemon-reload")?;
    anyhow::ensure!(status.success(), "无法重新加载用户服务配置（{status}）");
    Ok(())
}

pub fn status() -> Result<String> {
    let crontab = read_crontab_safe()?;
    let enabled_label = match CronPaths::current().edit(&crontab, Edit::Inspect)?.0 {
        BlockState::Absent => "no",
        BlockState::Active => "yes",
        BlockState::Paused => "paused",
        BlockState::Mixed => "paused (mixed — user edit detected)",
    };
    let active = transport_active_string();
    let log_tail = tail_autostart_log_from(&omt_common::paths::autostart_log_path());
    Ok(status_template_preview(enabled_label, &active, &log_tail))
}

fn status_template_preview(enabled: &str, active: &str, log_tail: &str) -> String {
    format!(
        "mechanism: user-crontab\n\
         enabled: {enabled}\n\
         active: {active}\n\
         --- last 5 autostart.log lines ---\n\
         {log_tail}"
    )
}

fn tail_autostart_log_from(path: &Path) -> String {
    let Ok(content) = std::fs::read_to_string(path) else {
        return "(no log yet)".to_string();
    };
    let lines: Vec<&str> = content.lines().collect();
    let start = lines.len().saturating_sub(5);
    lines[start..].join("\n")
}

fn transport_active_string() -> String {
    use omtc_launcher::probe::{Liveness, ProcessProbe, RealProbe};
    let pid_path = terminal_pid_path();
    let Ok(pid_str) = std::fs::read_to_string(&pid_path) else {
        return "stopped".to_string();
    };
    let Ok(pid) = pid_str.trim().parse::<u32>() else {
        return "stopped".to_string();
    };
    let p = RealProbe;
    if p.liveness(pid) != Liveness::Alive {
        return "stopped".to_string();
    }
    let omtc_path = omt_common::paths::omtc_path();
    let old_run_path = omt_common::paths::omtc_run_path();
    match p.exe_path(pid) {
        Some(exe) if canon_eq(&exe, &omtc_path) || canon_eq(&exe, &old_run_path) => {
            format!("running (pid {pid})")
        }
        _ => "stopped".to_string(),
    }
}

fn canon_eq(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

pub fn pause() -> Result<()> {
    let state = apply_edit(Edit::Pause)?.0;
    if state == BlockState::Absent {
        anyhow::bail!("not enabled; run `omtc autostart enable` first");
    }
    // A previous pause may have saved the schedule before failing to stop the transport.
    crate::daemon_ctl::look_and_end_tracked_transport(crate::runtime::end_transport_pinned)
        .map_err(|why| anyhow!("schedule paused, but could not stop the transport: {why}"))?;
    if state == BlockState::Paused {
        eprintln!("warning: already paused");
    }
    Ok(())
}

pub fn resume() -> Result<()> {
    match apply_edit(Edit::Resume)?.0 {
        BlockState::Absent => anyhow::bail!("not installed"),
        BlockState::Active => eprintln!("warning: not paused, already active"),
        BlockState::Paused | BlockState::Mixed => kick_off_immediate_start(),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_block() -> String {
        paths("/home/u/.omt").render_block().unwrap()
    }

    #[test]
    fn render_block_contains_markers_and_cron_lines() {
        let b = sample_block();
        assert!(b.contains(BEGIN_MARKER));
        assert!(b.contains(END_MARKER));
        assert!(b.contains("@reboot"));
        assert!(b.contains("* * * * *"));
        assert!(b.contains("exec '/home/u/.omt/omtc' start"));
        assert!(!b.contains("omtc-launcher"));
        assert!(b.contains(">> '/home/u/.omt/autostart.log' 2>&1"));
    }

    #[test]
    fn issue11_cron_command_preserves_spaces_quotes_backslashes_and_percent() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().unwrap();
        let exe = temp.path().join("a space'quote\\%percent");
        let log = temp.path().join("log' \\% file");
        std::fs::write(&exe, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut paths = paths("/home/u/.omt");
        paths.omtc = exe;
        paths.log = log.clone();
        let block = paths.render_block().unwrap();
        let reboot = block
            .lines()
            .find_map(|l| l.strip_prefix("@reboot"))
            .unwrap();
        // Cron removes the escape on literal percent before invoking sh.
        let shell_command = reboot.replace("\\%", "%");
        // Retry transient Linux ETXTBSY: another parallel test thread may have
        // forked while `std::fs::write(&exe, ...)` held the write fd open,
        // causing `/bin/sh` to exit 126 ("Text file busy") until that child execs.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let _ = std::fs::remove_file(&log);
            let status = Command::new("/bin/sh")
                .args(["-c", &shell_command])
                .status()
                .unwrap();
            if status.success() {
                break;
            }
            let log_text = std::fs::read_to_string(&log).unwrap_or_default();
            if status.code() == Some(126)
                && log_text.contains("Text file busy")
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            panic!("cron shell command failed ({status}): {log_text}");
        }
        assert_eq!(std::fs::read_to_string(log).unwrap(), "start\n");
        paths.omtc = PathBuf::from("/bad\npath");
        assert!(paths.render_block().is_err());
    }

    #[test]
    fn render_block_has_no_standalone_path_env_line() {
        // Regression guard: `PATH=...` must only appear as a shell inline prefix,
        // never as a standalone crontab env-assignment line (which would leak
        // file-wide per `man 5 crontab`).
        let b = sample_block();
        for line in b.lines() {
            let t = line.trim_start();
            if t.starts_with("PATH=") {
                panic!("PATH=... must not start a line (file-scope leak); found: {line:?}");
            }
        }
    }

    #[test]
    fn render_block_ends_with_newline() {
        assert!(sample_block().ends_with('\n'));
    }

    fn paths(dir: &str) -> CronPaths {
        let dir = Path::new(dir);
        CronPaths {
            home: PathBuf::from("/home/u"),
            account_home: Some(PathBuf::from("/home/u")),
            omtc: dir.join("omtc"),
            launcher: dir.join("omtc-launcher"),
            log: dir.join("autostart.log"),
        }
    }

    fn edit(input: &str, action: Edit) -> String {
        paths("/home/u/.omt").edit(input, action).unwrap().1
    }

    fn state(input: &str) -> BlockState {
        paths("/home/u/.omt").edit(input, Edit::Inspect).unwrap().0
    }

    #[test]
    fn disable_strips_only_generated_jobs_including_paused_and_repeated_blocks() {
        let block = sample_block();
        let paused = edit(&block, Edit::Pause);
        let input = format!("before\r\n{block}between\n{paused}after");
        assert_eq!(state(&input), BlockState::Mixed);
        assert_eq!(edit(&input, Edit::Disable), "before\r\nbetween\nafter");
        assert_eq!(
            edit(&input, Edit::Enable),
            format!("before\r\n{block}between\nafter")
        );
        assert_eq!(edit(&input, Edit::Pause).matches(PAUSED_PREFIX).count(), 4);
        assert_eq!(state(&edit(&input, Edit::Resume)), BlockState::Active);
    }

    #[test]
    fn pause_and_resume_are_idempotent_and_preserve_indentation_and_comments() {
        let input = "# BEGIN omtc-autostart (foo)\n# keep me\n  @reboot /home/u/.omt/omtc start\n\n# END omtc-autostart\n";
        let paused = input.replace("  @reboot", "# PAUSED:   @reboot");
        assert_eq!(state(input), BlockState::Active);
        assert_eq!(edit(input, Edit::Pause), paused);
        assert_eq!(edit(&paused, Edit::Pause), paused);
        assert_eq!(state(&paused), BlockState::Paused);
        assert_eq!(edit(&paused, Edit::Resume), input);
        assert_eq!(edit(input, Edit::Resume), input);
    }

    #[test]
    fn unrelated_and_incomplete_markers_do_not_claim_user_lines() {
        for input in [
            "",
            "0 9 * * * /bin/true\r\n@reboot echo hi",
            "# BEGIN omtc-autostart\n# END omtc-autostart\n",
            "# BEGIN omtc-autostart-monitoring\n@reboot /home/u/.omt/omtc start\n# END omtc-autostart-monitoring\n",
            "user line\n# END omtc-autostart\nmore\n",
            "keep\n# BEGIN omtc-autostart\nother\n@reboot /home/u/.omt/omtc start\n",
        ] {
            assert_eq!(state(input), BlockState::Absent);
            for action in [Edit::Disable, Edit::Pause, Edit::Resume, Edit::Migrate] {
                assert_eq!(edit(input, action), input);
            }
        }
    }

    #[test]
    fn missing_end_stops_before_another_block_or_unrelated_tail() {
        let orphan = "# BEGIN omtc-autostart\n@reboot /home/u/.omt/omtc start\n";
        let tail = "0 2 * * * /bin/date\n# PAUSED: @reboot /bin/true\n";
        let input = format!("before\n{orphan}{tail}{}", sample_block());
        assert_eq!(state(orphan), BlockState::Active);
        assert_eq!(edit(&input, Edit::Disable), format!("before\n{tail}"));
        let paused = edit(&input, Edit::Pause);
        assert!(paused.contains(tail));
        assert_eq!(edit(&paused, Edit::Resume), input);
    }

    #[test]
    fn mixed_block_retains_other_installation_and_user_commands() {
        let input = "# BEGIN omtc-autostart\n# END omtc-autostart-elsewhere\n@reboot /other/.omt/omtc start\n# PAUSED: @reboot /home/u/.omt/omtc start\n0 2 * * * date\n# END omtc-autostart\n";
        assert_eq!(state(input), BlockState::Paused);
        assert_eq!(edit(input, Edit::Pause), input);
        assert_eq!(edit(input, Edit::Resume), input.replace(PAUSED_PREFIX, ""));
        let survivors = input.replace("# PAUSED: @reboot /home/u/.omt/omtc start\n", "");
        assert_eq!(edit(input, Edit::Disable), survivors);
        assert_eq!(state(&survivors), BlockState::Absent);
    }

    #[test]
    fn migration_changes_only_the_old_autostart_invocation() {
        let unrelated = "# terminal daemon\n@reboot /home/u/.omt/omtc terminal daemon\n@reboot echo /home/u/.omt/omtc-launcher terminal daemon\n@reboot /other/.omt/omtc-launcher terminal daemon\n";
        let user_inside = "@reboot echo terminal daemon\n@reboot /home/u/.omt/omtc terminal daemon list\n@reboot /other/.omt/omtc terminal daemon\n";
        let old = "# PAUSED: * * * * * PATH=/usr/bin:/bin exec /home/u/.omt/omtc terminal daemon >> /home/u/.omt/autostart.log 2>&1\n";
        let new = "# PAUSED: * * * * * PATH=/usr/bin:/bin exec /home/u/.omt/omtc start >> /home/u/.omt/autostart.log 2>&1\n";
        let block = |job| format!("{unrelated}{BEGIN_MARKER}\n{user_inside}{job}{END_MARKER}\n");
        assert_eq!(edit(&block(old), Edit::Migrate), block(new));
        assert_eq!(edit(&block(new), Edit::Migrate), block(new));
        assert_eq!(state(&block(new)), BlockState::Paused);
    }

    #[test]
    fn standalone_launcher_migration_preserves_pause_and_remains_removable() {
        let input = "0 9 * * * /bin/true\n\
                     @reboot    PATH=/usr/bin:/bin /home/u/.omt/omtc-launcher terminal daemon >> /home/u/.omt/autostart.log 2>&1\n\
                     # PAUSED: * * * * *  PATH=/usr/bin:/bin /home/u/.omt/omtc-launcher terminal daemon >> /home/u/.omt/autostart.log 2>&1\n\
                     0 2 * * * /bin/date\n";
        let user_jobs = "0 9 * * * /bin/true\n0 2 * * * /bin/date\n";
        assert_eq!(edit(input, Edit::Disable), user_jobs);
        let migrated = edit(input, Edit::Migrate);
        assert_eq!(migrated.matches("'/home/u/.omt/omtc' start").count(), 2);
        assert_eq!(state(&migrated), BlockState::Mixed);
        assert_eq!(edit(&migrated, Edit::Migrate), migrated);
        assert_eq!(edit(&migrated, Edit::Disable), user_jobs);
        assert_eq!(
            edit(input, Edit::Enable),
            format!("{user_jobs}{}", sample_block())
        );
    }

    #[test]
    fn launcher_substrings_and_other_schedules_are_not_autostart() {
        let input = "0 9 * * * /home/u/.omt/omtc-launcher terminal daemon\n\
                     @rebooted /home/u/.omt/omtc-launcher terminal daemon\n\
                     * * * * * /home/u/.omt/omtc-launcher terminal daemon restart\n\
                     @reboot /home/u/.omt/omtc-launcher terminal daemon && echo ok\n\
                     @reboot /home/u/.omt/omtc-launcher-other terminal daemon\n\
                     @reboot /other/.omt/omtc-launcher terminal daemon >> /home/u/.omt/autostart.log 2>&1\n";
        for action in [Edit::Disable, Edit::Pause, Edit::Resume, Edit::Migrate] {
            assert_eq!(edit(input, action), input);
        }
    }

    #[test]
    fn quoted_paths_round_trip_even_when_the_path_contains_legacy_words() {
        let paths = paths("/home/terminal daemon 'quote\\%percent");
        let block = paths.render_block().unwrap();
        let old = block.replace(" start >> ", " terminal daemon >> ");
        assert_eq!(paths.edit(&old, Edit::Migrate).unwrap().1, block);
        let paused = paths.edit(&block, Edit::Pause).unwrap().1;
        assert_eq!(paths.edit(&paused, Edit::Resume).unwrap().1, block);
        assert_eq!(paths.edit(&paused, Edit::Disable).unwrap().1, "");
        assert_eq!(edit(&block, Edit::Disable), block);
    }

    #[test]
    fn enable_preserves_existing_position_and_adds_only_a_missing_newline() {
        let block = sample_block();
        assert_eq!(edit("", Edit::Enable), block);
        assert_eq!(edit("before", Edit::Enable), format!("before\n{block}"));
        let input = format!("before\n{block}after\n");
        assert_eq!(edit(&input, Edit::Enable), input);
    }

    #[test]
    fn parse_crontab_l_ok_returns_stdout() {
        let r = parse_crontab_l_result(0, "0 9 * * * x\n", "");
        assert_eq!(r.unwrap(), "0 9 * * * x\n");
    }

    #[test]
    fn parse_crontab_l_no_crontab_returns_empty() {
        // cronie/vixie: exit 1 with "no crontab for <user>" on stderr
        let r = parse_crontab_l_result(1, "", "no crontab for testuser\n");
        assert_eq!(r.unwrap(), "");
    }

    #[test]
    fn parse_crontab_l_busybox_empty_stderr_returns_empty() {
        // busybox crond: exit 1 with no output at all
        let r = parse_crontab_l_result(1, "", "");
        assert_eq!(r.unwrap(), "");
    }

    #[test]
    fn parse_crontab_l_real_error_is_error() {
        let r = parse_crontab_l_result(2, "", "crontab: must be suid root or something unusual\n");
        assert!(r.is_err());
        assert!(parse_crontab_l_result(-1, "", "").is_err());
        assert!(parse_crontab_l_result(1, "partial output", "").is_err());
    }

    #[test]
    fn parse_crontab_l_case_insensitive_no_crontab() {
        let r = parse_crontab_l_result(1, "", "NO CRONTAB FOR root\n");
        assert_eq!(r.unwrap(), "");
    }

    #[test]
    fn write_crontab_tmpfile_is_mode_0600_and_unlinked() {
        // Smoke: assert tempfile creation + mode bits. We can't assert the
        // `crontab <tmpfile>` call succeeds without touching real crontab, so
        // factor out the tmpfile creation for a focused test.
        use std::os::unix::fs::PermissionsExt;
        let (tmp, path) = create_secure_crontab_tmpfile("hello world\n").expect("create tmp");
        let md = std::fs::metadata(&path).unwrap();
        let mode = md.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "tmpfile should be mode 0600, got {mode:o}");
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "hello world\n");
        drop(tmp); // triggers cleanup
        assert!(!path.exists(), "tmpfile must be unlinked on drop");
    }

    #[test]
    fn status_string_shape() {
        // Assert key labels are present in the format() template to prevent
        // silent drift of the user-facing surface.
        let rendered = status_template_preview("yes", "running (pid 12345)", "line1\nline2");
        assert!(rendered.starts_with("mechanism: user-crontab\n"));
        assert!(rendered.contains("enabled: yes\n"));
        assert!(rendered.contains("active: running (pid 12345)\n"));
        assert!(rendered.contains("--- last 5 autostart.log lines ---\n"));
        assert!(rendered.contains("line1\nline2"));
    }

    #[test]
    fn tail_autostart_log_missing_returns_placeholder() {
        let missing = std::path::PathBuf::from("/nonexistent/absolutely/not/a/path/omtc.log");
        assert_eq!(tail_autostart_log_from(&missing), "(no log yet)");
    }

    #[test]
    fn tail_autostart_log_returns_last_5_lines() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("log");
        std::fs::write(&p, "1\n2\n3\n4\n5\n6\n7\n").unwrap();
        let tail = tail_autostart_log_from(&p);
        assert_eq!(tail, "3\n4\n5\n6\n7");
    }

    #[test]
    fn install_fails_fast_if_crontab_absent() {
        // Poison PATH so `which crontab` fails deterministically.
        temp_env::with_var("PATH", Some("/nonexistent"), || {
            let err = install().expect_err("must fail without crontab");
            let msg = format!("{err:#}");
            assert!(msg.contains("requires `crontab`"), "got: {msg}");
        });
    }

    #[test]
    fn concurrent_installs_are_serialized_by_per_uid_flock_and_preserve_all_entries() {
        use std::sync::{Arc, Barrier};
        let dir = tempfile::tempdir().unwrap();
        let lock_dir = dir.path().join("locks");
        std::fs::create_dir_all(&lock_dir).unwrap();
        let table_path = dir.path().join("crontab.txt");
        std::fs::write(&table_path, "0 3 * * * /usr/local/bin/user-backup\n").unwrap();

        let paths_a = paths(dir.path().join("inst-a").to_str().unwrap());
        let paths_b = paths(dir.path().join("inst-b").to_str().unwrap());
        let barrier = Arc::new(Barrier::new(2));

        let run_one = |p: CronPaths| {
            let barrier = Arc::clone(&barrier);
            let lock_dir = lock_dir.clone();
            let table_path = table_path.clone();
            std::thread::spawn(move || {
                barrier.wait();
                apply_edit_with_ops(
                    &p,
                    Edit::Enable,
                    &lock_dir,
                    || Ok(std::fs::read_to_string(&table_path)?),
                    |next| {
                        // Sleep inside critical section to prove flock serializes the two writers.
                        std::thread::sleep(std::time::Duration::from_millis(60));
                        std::fs::write(&table_path, next)?;
                        Ok(())
                    },
                )
            })
        };

        let h1 = run_one(paths(dir.path().join("inst-a").to_str().unwrap()));
        let h2 = run_one(paths(dir.path().join("inst-b").to_str().unwrap()));
        h1.join().unwrap().unwrap();
        h2.join().unwrap().unwrap();

        let final_table = std::fs::read_to_string(&table_path).unwrap();
        assert!(final_table.contains("/usr/local/bin/user-backup"));
        assert!(final_table.contains("inst-a/omtc"));
        assert!(final_table.contains("inst-b/omtc"));
        assert_eq!(paths_a.edit(&final_table, Edit::Inspect).unwrap().0, BlockState::Active);
        assert_eq!(paths_b.edit(&final_table, Edit::Inspect).unwrap().0, BlockState::Active);
    }

    #[test]
    fn external_crontab_modification_aborts_write() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path().to_str().unwrap());
        let reads = AtomicUsize::new(0);
        let writes = AtomicUsize::new(0);
        let err = apply_edit_with_ops(
            &p,
            Edit::Enable,
            dir.path(),
            || {
                let n = reads.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok("0 1 * * * /bin/true\n".into())
                } else {
                    Ok("0 2 * * * /bin/external-edit\n".into())
                }
            },
            |_| {
                writes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .expect_err("external edit must abort crontab overwrite");
        assert!(err.to_string().contains("changed externally"));
        assert_eq!(writes.load(Ordering::SeqCst), 0);
    }
}
