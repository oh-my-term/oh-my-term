use anyhow::{Context, Result, anyhow, bail};
use omt_common::paths;
use std::process::Command;

const TASK_NAME: &str = "OhMyTerm";

pub fn install() -> Result<()> {
    if !is_elevated()? {
        self_elevate()?;
        // self_elevate spawned a new elevated process; this one returns OK.
        return Ok(());
    }
    ensure_task_scheduler_running()?;
    let sid = current_user_sid_string()?;
    let username = current_username()?;
    if !is_administrator()? {
        grant_se_batch_logon_right(&sid)?;
    }
    let exe = paths::omtc_path();
    let workdir = paths::omt_dir();
    // gitea#29: the task runs omtc itself — `omtc start` bootstraps the
    // omtc-run slot in-process. (It used to run the retired omtc-launcher
    // binary; existing tasks are migrated by migrate_legacy_spelling.)
    let xml = render_task_xml(&sid, &exe, &workdir);
    let xml_path = std::env::temp_dir().join(format!("omtc-autostart-{}.xml", std::process::id()));
    std::fs::write(&xml_path, xml_utf16_bom(&xml)).context("write task xml")?;
    run_ok(Command::new("schtasks").args([
        "/Create",
        "/TN",
        TASK_NAME,
        "/XML",
        xml_path.to_string_lossy().as_ref(),
        "/F",
    ]))
    .context("schtasks /Create")?;
    let _ = std::fs::remove_file(&xml_path);
    // One-shot run so the user doesn't have to reboot to verify install.
    let _ = Command::new("schtasks")
        .args(["/Run", "/TN", TASK_NAME])
        .status();
    let _ = username;
    Ok(())
}

/// One-shot migration: re-creates the scheduled task when it predates the
/// current command/host spelling — the 3.43.0 `terminal daemon` rename, and
/// the gitea#29 launcher retirement (the task's Command pointed at the
/// deleted omtc-launcher.exe). Staleness is judged from the task's actual
/// Exec action parsed out of its XML definition (element names are
/// schema-fixed; verbose LIST labels are localized), case-insensitively —
/// NTFS preserves case, so an OMTC-LAUNCHER.EXE task must migrate too
/// (codex round 3). Re-creating an admin-created task needs elevation, so
/// this may raise a UAC prompt — acceptable because upgrades are
/// user-initiated.
pub fn migrate_legacy_spelling() -> Result<bool> {
    let xml = query_task_xml()?;
    if !super::task_xml::action_is_stale(&xml) {
        return Ok(false); // already current
    }
    install().map(|_| true)
}

/// Whether the scheduled task's Exec command is exactly the current omtc
/// path. `Err` = the query or the parse failed (task not found vs service
/// down vs access denied are indistinguishable across locales) — callers
/// must treat Err as "unknown", never as "clean" (gitea#29 codex reviews
/// P0-2/P0-3: a failed query or a fire-and-forget elevated re-create must
/// not green-light deleting the launcher file while the task may still
/// point at it).
pub fn task_points_at_omtc() -> Result<bool> {
    let xml = query_task_xml()?;
    Ok(super::task_xml::command_matches(
        &xml,
        &paths::omtc_path().to_string_lossy(),
    ))
}

fn query_task_xml() -> Result<String> {
    let query = Command::new("schtasks")
        .args(["/Query", "/TN", TASK_NAME, "/XML"])
        .output()
        .context("schtasks /Query /XML")?;
    if !query.status.success() {
        // schtasks exits non-zero for "task not found" AND for real
        // failures (service stopped, access denied) with locale-dependent
        // diagnostics we cannot reliably tell apart. Conservatively report
        // Err: the only cost is the retired launcher file surviving one
        // more boot, whereas a false "no task" would delete the file a
        // live task still points at.
        return Err(anyhow!(
            "schtasks /Query /XML {} exited {} (cannot verify the task command)",
            TASK_NAME,
            query.status
        ));
    }
    Ok(super::task_xml::decode_output(&query.stdout))
}

pub fn uninstall() -> Result<()> {
    if !is_elevated()? {
        self_elevate()?;
        return Ok(());
    }
    let _ = Command::new("schtasks")
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .status();
    Ok(())
}

pub fn disable_for_uninstall() -> Result<()> {
    let script = r#"
$ErrorActionPreference = 'Stop'
$service = New-Object -ComObject 'Schedule.Service'
$service.Connect()
$folder = $service.GetFolder('\')
try { $task = $folder.GetTask('OhMyTerm') }
catch {
    if ($_.Exception.GetBaseException().HResult -eq -2147024894) { exit 0 }
    throw
}
$definition = $task.Definition
$principal = $definition.Principal.UserId
if ($principal -notlike 'S-*') {
    $account = New-Object System.Security.Principal.NTAccount($principal)
    $principal = $account.Translate([System.Security.Principal.SecurityIdentifier]).Value
}
if ($principal -ne [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value) {
    throw 'OhMyTerm task belongs to another user.'
}
$allowed = @($env:OMT_UNINSTALL_EXE, $env:OMT_UNINSTALL_LAUNCHER)
if ($definition.Actions.Count -eq 0) { throw 'OhMyTerm task has no actions.' }
foreach ($action in $definition.Actions) {
    if ($action.Type -ne 0 -or $allowed -notcontains $action.Path.Trim('"') -or
        $action.Arguments -notin @('start', 'terminal daemon')) {
        throw 'OhMyTerm task points at another installation or uses an unknown action.'
    }
}
$folder.DeleteTask('OhMyTerm', 0)
"#;
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("OMT_UNINSTALL_EXE", paths::omtc_path())
        .env("OMT_UNINSTALL_LAUNCHER", paths::omtc_launcher_path())
        .output()
        .context("读取 Windows 任务计划程序")?;
    if !output.status.success() {
        bail!(
            "无法确认或移除 OhMyTerm 任务。请核对任务的运行用户和程序路径，必要时以同一用户的管理员权限重试。{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub fn status() -> Result<String> {
    let out = Command::new("schtasks")
        .args(["/Query", "/TN", TASK_NAME, "/V", "/FO", "LIST"])
        .output()
        .context("schtasks /Query")?;
    if !out.status.success() {
        return Ok("mechanism: Windows Scheduled Task\nstate: not installed".to_string());
    }
    Ok(format!(
        "mechanism: Windows Scheduled Task\nstate: installed\n---\n{}",
        String::from_utf8_lossy(&out.stdout)
    ))
}

fn render_task_xml(sid: &str, launcher: &std::path::Path, workdir: &std::path::Path) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
<Task xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\" version=\"1.2\">\n  \
<Triggers><BootTrigger><Enabled>true</Enabled></BootTrigger></Triggers>\n  \
<Principals>\n    <Principal id=\"Author\">\n      <UserId>{sid}</UserId>\n      <LogonType>S4U</LogonType>\n      <RunLevel>LeastPrivilege</RunLevel>\n    </Principal>\n  </Principals>\n  \
<Settings>\n    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n    <StartWhenAvailable>true</StartWhenAvailable>\n    <RestartOnFailure>\n      <Interval>PT1M</Interval>\n      <Count>3</Count>\n    </RestartOnFailure>\n  </Settings>\n  \
<Actions Context=\"Author\">\n    <Exec>\n      <Command>{cmd}</Command>\n      <Arguments>start</Arguments>\n      <WorkingDirectory>{wd}</WorkingDirectory>\n    </Exec>\n  </Actions>\n</Task>\n",
        cmd = launcher.display(),
        wd = workdir.display(),
    )
}

fn xml_utf16_bom(xml: &str) -> Vec<u8> {
    let u16s: Vec<u16> = xml.encode_utf16().collect();
    let mut out = Vec::with_capacity(2 + u16s.len() * 2);
    out.extend_from_slice(&[0xFF, 0xFE]); // UTF-16 LE BOM
    for w in u16s {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

fn current_user_sid_string() -> Result<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        let mut buf = vec![0u8; needed as usize];
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        )?;
        let tu: &TOKEN_USER = &*(buf.as_ptr() as *const TOKEN_USER);
        let sid: PSID = tu.User.Sid;
        let mut pwstr = windows::core::PWSTR::null();
        ConvertSidToStringSidW(sid, &mut pwstr)?;
        let s = pwstr.to_string()?;
        let _ = windows::Win32::Foundation::LocalFree(Some(HLOCAL(pwstr.0 as _)));
        CloseHandle(token)?;
        Ok(s)
    }
}

fn current_username() -> Result<String> {
    std::env::var("USERNAME").context("USERNAME not set")
}

fn is_elevated() -> Result<bool> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut elev = TOKEN_ELEVATION::default();
        let mut size: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .is_ok();
        CloseHandle(token)?;
        if !ok {
            return Err(anyhow!("GetTokenInformation(TokenElevation) failed"));
        }
        Ok(elev.TokenIsElevated != 0)
    }
}

fn is_administrator() -> Result<bool> {
    // Membership in BUILTIN\Administrators group.
    use windows::Win32::Security::{
        AllocateAndInitializeSid, CheckTokenMembership, FreeSid, PSID, SECURITY_NT_AUTHORITY,
    };
    use windows::Win32::System::SystemServices::{
        DOMAIN_ALIAS_RID_ADMINS, SECURITY_BUILTIN_DOMAIN_RID,
    };
    use windows::core::BOOL;
    unsafe {
        let mut sid: PSID = PSID::default();
        AllocateAndInitializeSid(
            &SECURITY_NT_AUTHORITY,
            2,
            SECURITY_BUILTIN_DOMAIN_RID as u32,
            DOMAIN_ALIAS_RID_ADMINS as u32,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut sid,
        )?;
        let mut is_member = BOOL::default();
        let res = CheckTokenMembership(None, sid, &mut is_member).is_ok();
        let _ = FreeSid(sid);
        if !res {
            return Err(anyhow!("CheckTokenMembership failed"));
        }
        Ok(is_member.as_bool())
    }
}

fn self_elevate() -> Result<()> {
    // ShellExecuteW verb "runas" re-launches the current exe elevated.
    // If we are not attached to an interactive desktop (e.g. invoked from SSH),
    // this prompt goes to Secure Desktop and is invisible — fail fast.
    if !has_interactive_console() {
        bail!(
            "autostart enable requires an interactive Windows desktop — the UAC prompt cannot be shown over SSH. Run from a local PowerShell with Administrator privileges."
        );
    }
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::core::HSTRING;
    let exe = std::env::current_exe().context("current_exe")?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args_joined = args.join(" ");
    let verb = HSTRING::from("runas");
    let file = HSTRING::from(exe.to_string_lossy().as_ref());
    let params = HSTRING::from(args_joined);
    unsafe {
        let h = ShellExecuteW(
            None,
            &verb,
            &file,
            &params,
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_NORMAL,
        );
        if (h.0 as isize) <= 32 {
            bail!("ShellExecuteW(runas) failed (hr={})", h.0 as isize);
        }
    }
    Ok(())
}

fn has_interactive_console() -> bool {
    use windows::Win32::System::Console::GetConsoleWindow;
    unsafe { !GetConsoleWindow().0.is_null() }
}

fn ensure_task_scheduler_running() -> Result<()> {
    let out = Command::new("sc")
        .args(["query", "Schedule"])
        .output()
        .context("sc query")?;
    let s = String::from_utf8_lossy(&out.stdout);
    if !s.contains("RUNNING") {
        bail!(
            "Windows Task Scheduler service (Schedule) is not RUNNING. Enable it via `services.msc` -> Task Scheduler -> Startup type: Automatic, then retry."
        );
    }
    Ok(())
}

fn grant_se_batch_logon_right(sid: &str) -> Result<()> {
    // Use the Win32 LSA API. Implementation abbreviated — full FFI is long.
    // For the plan we rely on `powershell` to shell out, avoiding per-call FFI.
    let ps = format!(
        "$sid = New-Object System.Security.Principal.SecurityIdentifier('{sid}'); \
         $acct = $sid.Translate([System.Security.Principal.NTAccount]); \
         secedit /export /cfg $env:TEMP\\sec.cfg /quiet; \
         (Get-Content $env:TEMP\\sec.cfg) -replace '(SeBatchLogonRight\\s*=.*)', \"`$1,$($sid.Value)\" | Set-Content $env:TEMP\\sec.cfg; \
         secedit /configure /db $env:TEMP\\sec.sdb /cfg $env:TEMP\\sec.cfg /quiet"
    );
    let status = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .status()
        .context("grant SeBatchLogonRight")?;
    if !status.success() {
        bail!("failed to grant SeBatchLogonRight to {sid}");
    }
    Ok(())
}

fn run_ok(cmd: &mut Command) -> Result<()> {
    let status = cmd.status().context("spawn")?;
    if !status.success() {
        return Err(anyhow!("{:?} failed with {status}", cmd));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_xml_has_s4u_logon() {
        let xml = render_task_xml(
            "S-1-5-21-0-0-0-1001",
            std::path::Path::new("C:\\Users\\x\\.omt\\omtc-launcher.exe"),
            std::path::Path::new("C:\\Users\\x\\.omt"),
        );
        assert!(xml.contains("<LogonType>S4U</LogonType>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(xml.contains("<UserId>S-1-5-21-0-0-0-1001</UserId>"));
    }

    #[test]
    fn task_xml_has_restart_on_failure() {
        let xml = render_task_xml(
            "S-1-5-21-1",
            std::path::Path::new("x"),
            std::path::Path::new("y"),
        );
        assert!(xml.contains("<RestartOnFailure>"));
        assert!(xml.contains("<Count>3</Count>"));
    }

    #[test]
    fn utf16_bom_first_two_bytes() {
        let out = xml_utf16_bom("A");
        assert_eq!(&out[..2], &[0xFF, 0xFE]);
    }
}
