#!/usr/bin/env python3
"""Exercise Linux omtc autostart and uninstall with BusyBox crond in Docker.

Requires local Docker, a cached alpine:latest image, readelf, cc and Cargo.
Run from the candidate checkout: python3 tests/test_autostart_linux.py
"""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import unittest
import uuid

from isolated_omtc import isolated_omtc


IMAGE = "alpine:latest"
OMTC = "/usr/local/bin/omtc"
LIB_DIR = "/opt/omtc-libs"
SPOOL = "/etc/crontabs/root"
STATE = "/root/.omt"
PID_RECORD = f"{STATE}/terminal.pid"
USER_JOB = b"0 9 * * * /bin/true # leave this job alone\n"
DOCKER_RUN = [
    "run", "--pull", "never", "--rm", "--init", "--user", "0:0",
    "--network", "none", "--read-only", "--cap-drop", "ALL",
    "--security-opt", "no-new-privileges",
    "--tmpfs", "/root:rw,nosuid,nodev,noexec,mode=0700",
    "--tmpfs", "/tmp:rw,nosuid,nodev,noexec,mode=1777",
    "--tmpfs", "/run:rw,nosuid,nodev,noexec",
    "--tmpfs", "/etc/crontabs:rw,nosuid,nodev,noexec",
    "--env", "HOME=/root", "--env", f"LD_LIBRARY_PATH={LIB_DIR}",
]


def command(args, *, data=None, expected=0):
    result = subprocess.run(
        args, input=data, capture_output=True, timeout=30,
        env={**os.environ, "LC_ALL": "C"},
    )
    if expected is not None and result.returncode != expected:
        output = (result.stdout + result.stderr).decode(errors="replace").strip()
        raise RuntimeError(f"{args!r} exited {result.returncode}; expected {expected}\n{output}")
    return result


def docker(*args, **kwargs):
    return command(["docker", *args], **kwargs)


def runtime_mounts(binary):
    """Use ELF metadata to find dependencies without running the candidate."""
    mounts = [(binary, OMTC)]
    headers = command(["readelf", "-Wl", str(binary)]).stdout.decode()
    interpreter = re.search(r"Requesting program interpreter: ([^\]]+)\]", headers)
    if interpreter:
        loader = Path(interpreter[1])
        mounts.append((loader.resolve(strict=True), loader))
        seen = {loader.name}
        pending = [binary]
        while pending:
            section = command(["readelf", "-Wd", str(pending.pop())]).stdout.decode()
            for name in re.findall(r"\(NEEDED\).*?\[([^\]]+)\]", section):
                if name in seen:
                    continue
                seen.add(name)
                library = Path(command(["cc", f"-print-file-name={name}"]).stdout.decode().strip())
                if not library.is_absolute():
                    raise RuntimeError(f"Cannot locate omtc's native library {name}")
                library = library.resolve(strict=True)
                pending.append(library)
                mounts.append((library, f"{LIB_DIR}/{name}"))
    args = []
    for source, destination in mounts:
        args.extend(["--mount", f"type=bind,src={source},dst={destination},readonly"])
    return args


class AutostartLinux(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        for program in ("docker", "cargo", "readelf", "cc"):
            if shutil.which(program) is None:
                raise RuntimeError(f"Linux autostart E2E requires {program}")
        docker("image", "inspect", IMAGE)
        docker(*DOCKER_RUN, IMAGE, "sh", "-ec", "which crond crontab pgrep timeout")
        cls.mounts = runtime_mounts(cls.enterClassContext(isolated_omtc()))

    def setUp(self):
        self.container = f"omtc-autostart-test-{uuid.uuid4().hex}"
        self.addCleanup(self.remove_container)
        # Bound the daemon lifetime even if the test runner is killed.
        docker(*DOCKER_RUN, "--detach", "--name", self.container, *self.mounts, IMAGE,
               "timeout", "-k", "5", "120", "crond", "-f", "-d", "8")
        self.inside("sh", "-ec", """
            for i in $(seq 1 50); do
                if [ -s /run/crond.pid ] && pgrep -x crond >/dev/null; then exit 0; fi
                sleep .1
            done
            echo 'crond failed to start' >&2
            exit 1
        """)
        self.set_jobs(USER_JOB)

    def tearDown(self):
        self.inside("pgrep", "-x", "crond")

    def remove_container(self):
        result = docker("rm", "-f", self.container, expected=None)
        if result.returncode and b"No such container" not in result.stderr:
            raise RuntimeError(result.stderr.decode(errors="replace"))

    def inside(self, *args, **kwargs):
        return docker("exec", "-i", self.container, *args, **kwargs)

    def set_jobs(self, jobs):
        self.inside("crontab", "-", data=jobs)

    def jobs(self):
        return self.inside("crontab", "-l").stdout

    def spool_inode(self):
        # BusyBox installs with a rename, so a rewrite replaces the inode.
        return self.inside("stat", "-c", "%i", SPOOL).stdout

    def autostart(self, action, *, expected=0):
        return self.inside(OMTC, "autostart", action, expected=expected)

    def test_enable_is_idempotent_and_disable_preserves_user_jobs(self):
        original = self.spool_inode()
        self.autostart("enable")
        enabled = self.jobs()
        self.assertTrue(enabled.startswith(USER_JOB), enabled)
        self.assertEqual(enabled.count(b"# BEGIN omtc-autostart"), 1)
        self.assertEqual(enabled.count(b" start >> "), 2)
        installed = self.spool_inode()
        self.assertNotEqual(installed, original)
        self.autostart("on")
        self.assertEqual(self.jobs(), enabled)
        self.assertEqual(self.spool_inode(), installed)
        self.autostart("disable")
        self.assertEqual(self.jobs(), USER_JOB)
        disabled = self.spool_inode()
        self.assertNotEqual(disabled, installed)
        self.autostart("off")
        self.assertEqual(self.jobs(), USER_JOB)
        self.assertEqual(self.spool_inode(), disabled)

    def test_pause_and_resume_affect_only_managed_commands(self):
        self.autostart("on")
        enabled = self.jobs()
        self.autostart("pause")
        paused = self.jobs()
        self.assertIn(b"# PAUSED: @reboot", paused)
        self.assertIn(b"# PAUSED: * * * * *", paused)
        self.assertEqual(paused.replace(b"# PAUSED: ", b""), enabled)
        self.autostart("resume")
        self.assertEqual(self.jobs(), enabled)
        self.autostart("off")
        self.assertEqual(self.jobs(), USER_JOB)

    def test_foreign_installations_survive_every_action(self):
        self.inside("env", "OMT_DIR=/root/other installation", OMTC, "autostart", "on")
        other = self.jobs() + b"@reboot /other/.omt/omtc-launcher terminal daemon\n"
        self.set_jobs(other)
        inode = self.spool_inode()
        self.assertIn(b"enabled: no\n", self.autostart("status").stdout)
        self.autostart("pause", expected=1)
        self.autostart("resume", expected=1)
        self.autostart("off")
        self.assertEqual(self.jobs(), other)
        self.assertEqual(self.spool_inode(), inode)
        self.autostart("on")
        enabled = self.jobs()
        self.assertTrue(enabled.startswith(other), enabled)
        self.autostart("pause")
        self.assertTrue(self.jobs().startswith(other))
        self.autostart("resume")
        self.assertEqual(self.jobs(), enabled)
        self.autostart("disable")
        self.assertEqual(self.jobs(), other)

    def test_legacy_cron_environment_scopes_jobs_with_the_same_binary(self):
        other_home = "/root/other profile"
        foreign = USER_JOB + (
            f'  HOME = "{other_home}"\n'
            f"OMT_DIR = '{STATE}'\n"
            "# BEGIN omtc-autostart\n"
            f'  @reboot "{STATE}/omtc" start\n'
            f"# PAUSED: * * * * * '{STATE}/omtc' terminal daemon\n"
            "# END omtc-autostart\n"
            "HOME='/root'\nOMT_DIR = '/root/another install'\n"
            "# BEGIN omtc-autostart\n"
            f'@reboot "{STATE}/omtc" start\n'
            "# END omtc-autostart\n"
        ).encode()
        self.set_jobs(foreign)
        inode = self.spool_inode()
        self.assertIn(b"enabled: no\n", self.autostart("status").stdout)
        self.autostart("pause", expected=1)
        self.autostart("resume", expected=1)
        self.autostart("off")
        self.assertEqual(self.jobs(), foreign)
        self.assertEqual(self.spool_inode(), inode)

        self.autostart("on")
        both = self.jobs()
        self.assertTrue(both.startswith(foreign), both)
        self.assertIn(b"HOME='/root' OMT_DIR='/root/.omt' exec", both[len(foreign):])
        self.assertIn(b"enabled: yes\n", self.autostart("status").stdout)
        self.autostart("pause")
        self.assertTrue(self.jobs().startswith(foreign))
        self.autostart("resume")
        self.assertEqual(self.jobs(), both)

        self.inside("mkdir", STATE)
        self.inside("touch", f"{STATE}/omtc-bin")
        installed = self.spool_inode()
        self.inside(OMTC, "uninstall", expected=1)
        self.assertEqual(self.jobs(), both)
        self.assertEqual(self.spool_inode(), installed)
        self.inside("test", "-f", f"{STATE}/omtc-bin")
        self.autostart("disable")
        self.assertEqual(self.jobs(), foreign)

        profile = ("env", f"HOME={other_home}", f"OMT_DIR={STATE}", OMTC, "autostart")
        self.assertIn(b"enabled: paused (mixed", self.inside(*profile, "status").stdout)
        self.inside(*profile, "resume")
        self.assertEqual(self.jobs(), foreign.replace(b"# PAUSED: ", b""))

    def test_generated_cron_entries_distinguish_quoted_homes_sharing_one_directory(self):
        install_dir = "/root/shared 'install'"
        other_home = "/root/other 'profile'"
        current = ("env", f"OMT_DIR={install_dir}", OMTC, "autostart")
        other = ("env", f"HOME={other_home}", *current[1:])
        self.inside(*other, "on")
        foreign = self.jobs()
        self.assertIn(b"enabled: no\n", self.inside(*current, "status").stdout)
        self.inside(*current, "on")
        both = self.jobs()
        self.assertTrue(both.startswith(foreign), both)
        self.assertEqual(both.count(b"# BEGIN omtc-autostart"), 2)
        self.inside(*current, "pause")
        self.assertTrue(self.jobs().startswith(foreign))
        self.assertIn(b"enabled: yes\n", self.inside(*other, "status").stdout)
        self.inside(*current, "resume")
        self.assertEqual(self.jobs(), both)
        self.inside(*current, "off")
        self.assertEqual(self.jobs(), foreign)
        self.inside(*other, "off")
        self.assertEqual(self.jobs(), USER_JOB)

    def test_missing_end_does_not_claim_following_user_jobs(self):
        self.autostart("on")
        tail = b"0 8 * * * /bin/true\n# PAUSED: @reboot /bin/false\n"
        enabled = self.jobs().replace(b"# END omtc-autostart\n", tail)
        self.set_jobs(enabled)
        self.autostart("pause")
        self.assertTrue(self.jobs().endswith(tail))
        self.autostart("resume")
        self.assertEqual(self.jobs(), enabled)
        self.autostart("off")
        self.assertEqual(self.jobs(), USER_JOB + tail)

    def test_pause_retries_transport_stop_after_record_is_repaired(self):
        self.autostart("on")
        self.inside(OMTC, "init", "--bootstrap-only")
        self.inside("ln", "-s", OMTC, f"{STATE}/omtc")
        docker("exec", "--detach", self.container, "sh", "-ec",
               f"exec {STATE}/omtc start --direct --listen 127.0.0.1:4322 >/tmp/transport.log 2>&1")
        self.inside("sh", "-ec", """
            for i in $(seq 1 100); do
                if [ -s "$1" ] && grep -q '0100007F:10E2 .* 0A ' /proc/net/tcp; then exit 0; fi
                sleep .1
            done
            cat /tmp/transport.log >&2
            exit 1
        """, "sh", PID_RECORD)
        pid = self.inside("cat", PID_RECORD).stdout.decode().strip()
        self.assertTrue(pid.isdecimal(), pid)
        self.assertIn(f"active: running (pid {pid})".encode(), self.autostart("status").stdout)

        saved = f"{PID_RECORD}.saved"
        self.inside("mv", PID_RECORD, saved)
        self.inside("sh", "-ec", 'cat > "$1"', "sh", PID_RECORD, data=b"incomplete")
        pause = self.autostart("pause", expected=1)
        self.assertIn(b"schedule paused, but could not stop the transport", pause.stderr)
        self.assertIn(b"enabled: paused\n", self.autostart("status").stdout)
        self.assertIn(b"# PAUSED: @reboot", self.jobs())
        paused = self.spool_inode()
        retry = self.autostart("pause", expected=1)
        self.assertIn(b"schedule paused, but could not stop the transport", retry.stderr)
        self.assertEqual(self.inside("cat", PID_RECORD).stdout, b"incomplete")
        self.inside("kill", "-0", pid)
        self.assertEqual(self.spool_inode(), paused)

        self.inside("mv", saved, PID_RECORD)
        self.autostart("pause")
        self.inside("test", "!", "-e", PID_RECORD)
        self.inside("sh", "-ec", """
            for i in $(seq 1 50); do
                if ! kill -0 "$1" 2>/dev/null; then exit 0; fi
                sleep .1
            done
            echo "transport $1 is still running" >&2
            exit 1
        """, "sh", pid)
        self.assertEqual(self.spool_inode(), paused)
        self.autostart("pause")
        self.assertEqual(self.spool_inode(), paused)

    def test_invalid_utf8_is_reported_and_schedule_preserved(self):
        corrupt = USER_JOB + b"# local text: \xff\n"
        self.set_jobs(corrupt)
        self.assertEqual(self.jobs(), corrupt)
        inode = self.spool_inode()
        for action in ("status", "on", "off", "pause", "resume"):
            with self.subTest(action=action):
                result = self.autostart(action, expected=1)
                self.assertIn(b"UTF-8", result.stderr)
                self.assertNotIn(b"enabled: no", result.stdout)
                self.assertEqual(self.jobs(), corrupt)
                self.assertEqual(self.spool_inode(), inode)
        overall = self.inside(OMTC, "status").stdout
        self.assertIn(b"autostart: unknown (crontab output is not valid UTF-8)", overall)

    def test_missing_schedule_is_reported_as_disabled(self):
        self.inside("crontab", "-r")
        self.assertIn(b"enabled: no\n", self.autostart("status").stdout)
        self.autostart("enable")
        self.assertEqual(self.jobs().count(b" start >> "), 2)

    def test_help_flags_are_only_help_outside_option_values(self):
        for args, usage in [
            (("mode", "tailscale", "--help"), b"omtc mode tailscale"),
            (("tailscale", "set-derp", "-h"), b"omtc tailscale set-derp"),
        ]:
            self.assertIn(usage, self.inside(OMTC, *args).stdout)
        self.inside("test", "!", "-e", STATE)

        derp = ("--derp", "https://relay.example/derp", "--derp-name")
        self.inside(OMTC, "mode", "tailscale", *derp, "-h", "--no-restart")
        self.assertIn(b"https://relay.example/derp (-h)", self.inside(OMTC, "tailscale", "status").stdout)
        self.inside(OMTC, "ts", "set-derp", *derp, "--help", "--no-restart")
        self.assertIn(b"https://relay.example/derp (--help)", self.inside(OMTC, "tailscale", "status").stdout)

    def test_uninstall_help_and_extra_args_leave_cron_and_state_untouched(self):
        self.autostart("on")
        installed = self.jobs()
        inode = self.spool_inode()
        self.inside("mkdir", STATE)
        self.inside("touch", f"{STATE}/omtc-bin")
        for help_flag in ("-h", "--help"):
            self.assertIn(b"omtc uninstall", self.inside(OMTC, "uninstall", help_flag).stdout)
        for args in [("--wrong",), ("--wrong", "--help"), ("--help", "--wrong")]:
            result = self.inside(OMTC, "uninstall", *args, expected=2)
            self.assertIn(b"takes no arguments", result.stderr)
        self.inside("test", "-f", f"{STATE}/omtc-bin")
        self.assertEqual(self.jobs(), installed)
        self.assertEqual(self.spool_inode(), inode)

    def test_uninstall_refuses_conflicting_scope_and_unreadable_records(self):
        foreign = "/root/other-install"
        self.inside("mkdir", STATE, foreign)
        config = f"{STATE}/client.conf"
        self.inside("touch", config, f"{foreign}/keep")
        other_jobs = USER_JOB + (
            f"# BEGIN omtc-autostart\n@reboot {foreign}/omtc start\n# END omtc-autostart\n"
        ).encode()
        self.set_jobs(other_jobs)
        self.inside("env", f"OMT_DIR={foreign}", OMTC, "uninstall", expected=1)
        self.inside(OMTC, "uninstall", expected=1)
        self.assertEqual(self.jobs(), other_jobs)

        own_jobs = USER_JOB + (
            f"# BEGIN omtc-autostart\n@reboot {STATE}/omtc terminal daemon\n# END omtc-autostart\n"
        ).encode()
        wrong_home = f"HOME={foreign}\n".encode() + own_jobs
        self.set_jobs(wrong_home)
        self.inside(OMTC, "uninstall", expected=1)
        self.assertEqual(self.jobs(), wrong_home)

        self.set_jobs(own_jobs)
        self.inside("mkdir", PID_RECORD)
        result = self.inside(OMTC, "uninstall", expected=1)
        self.assertIn(b"terminal.pid", result.stderr)
        self.assertEqual(self.jobs(), own_jobs)
        self.inside("test", "-d", PID_RECORD)
        self.inside("test", "-f", config)
        self.inside("test", "-f", f"{foreign}/keep")

    def test_uninstall_preserves_an_unrelated_process_named_by_stale_pids(self):
        self.inside("mkdir", STATE)
        docker("exec", "--detach", self.container, "sh", "-ec",
               'echo "$$" > /run/unrelated.pid; exec sleep 90')
        pid = self.inside("sh", "-ec", """
            for i in $(seq 1 50); do
                if [ -s /run/unrelated.pid ]; then
                    pid=$(cat /run/unrelated.pid)
                    if [ "$(cat "/proc/$pid/comm")" = sleep ]; then
                        echo "$pid"; exit 0
                    fi
                fi
                sleep .1
            done
            exit 1
        """).stdout.decode().strip()
        self.inside("sh", "-ec", """
            for file in terminal.pid pty-holder.pid worker.pid; do
                echo "$2" > "$1/$file"
            done
            touch "$1/omtc.sh" "$1/omtc-bin" "$1/omtc-run" "$1/omtc-launcher"
        """, "sh", STATE, pid)
        self.set_jobs(USER_JOB + (
            f"# BEGIN omtc-autostart\n@reboot {STATE}/omtc terminal daemon\n# END omtc-autostart\n"
        ).encode())
        self.inside(OMTC, "uninstall")
        self.inside("kill", "-0", pid)
        self.inside("test", "!", "-e", STATE)
        self.assertEqual(self.jobs(), USER_JOB)

    def test_uninstall_stops_a_verified_holder(self):
        self.inside("mkdir", STATE)
        self.inside("ln", "-s", OMTC, f"{STATE}/omtc")
        docker("exec", "--detach", self.container, f"{STATE}/omtc", "pty-holder")
        pid = self.inside("sh", "-ec", """
            for i in $(seq 1 50); do
                if [ -s "$1/pty-holder.pid" ] && [ -S "$1/pty.sock" ]; then
                    cat "$1/pty-holder.pid"; exit 0
                fi
                sleep .1
            done
            exit 1
        """, "sh", STATE).stdout.decode().strip()
        self.inside(OMTC, "uninstall")
        self.inside("sh", "-ec", """
            for i in $(seq 1 50); do
                if ! kill -0 "$1" 2>/dev/null; then exit 0; fi
                sleep .1
            done
            exit 1
        """, "sh", pid)
        self.inside("test", "!", "-e", STATE)

    def test_uninstall_removes_the_link_and_keeps_its_target(self):
        directory = "/root/linked-install"
        self.inside("mkdir", directory)
        self.inside("touch", f"{directory}/keep")
        self.inside("ln", "-s", directory, STATE)
        self.inside(OMTC, "uninstall")
        self.inside("test", "!", "-L", STATE)
        self.inside("test", "-f", f"{directory}/keep")
        self.inside(OMTC, "uninstall")
        self.assertEqual(self.jobs(), USER_JOB)

    def test_uninstall_without_a_cron_installation(self):
        docker(*DOCKER_RUN, "--tmpfs", "/usr/bin:rw", "--tmpfs", "/usr/sbin:rw",
               *self.mounts, IMAGE, "/bin/busybox", "sh", "-ec", """
            ! command -v crontab
            ! command -v crond
            ln -s /bin/busybox /usr/bin/id
            mkdir /root/.omt
            touch /root/.omt/omtc-bin
            /usr/local/bin/omtc uninstall
            test ! -e /root/.omt
        """)

    def test_uninstall_keeps_state_when_crontab_cannot_be_read(self):
        self.inside("mkdir", STATE)
        self.inside("touch", f"{STATE}/omtc-bin")
        self.inside("chmod", "000", SPOOL)
        try:
            self.inside(OMTC, "uninstall", expected=1)
            self.inside("test", "-f", f"{STATE}/omtc-bin")
        finally:
            self.inside("chmod", "600", SPOOL)
        self.assertEqual(self.jobs(), USER_JOB)

    def test_uninstall_removes_only_its_hooks_and_replaces_settings_atomically(self):
        settings = "/root/.claude/settings.json"
        self.inside("mkdir", STATE, "/root/.claude", "/root/.session-center")
        self.inside("touch", "/root/.session-center/session-client.sh")
        retained = [
            {"type": "command", "command": "echo session-client and omtc"},
            {"type": "command", "command": "/root/other-install/omtc update --auto"},
            {"type": "command", "command": "/root/.session-center/session-client.sh update --auto"},
            {"type": "command", "command": "/root/.omt/omtc update --auto --extra"},
        ]
        candidate = {"type": "command", "command": '"/root/.omt/omtc" update --auto'}
        stale = {"type": "command", "command": "/root/.claude-session-center/session-client session-start",
                 "timeout": 10}
        original = json.dumps({
            "permissions": {"allow": ["Bash"]},
            "hooks": {
                "SessionStart": [{"hooks": [stale]}],
                "UserPromptSubmit": [{"matcher": "*", "hooks": retained + [candidate]}],
            },
        }).encode()
        self.inside("sh", "-ec", 'cat > "$1"; chmod 640 "$1"', "sh", settings,
                    data=original)
        self.inside("chmod", "500", "/root/.claude")
        try:
            self.inside(OMTC, "uninstall")
            self.assertEqual(self.inside("cat", settings).stdout, original)
        finally:
            self.inside("chmod", "700", "/root/.claude")
        self.inside(OMTC, "uninstall")
        self.assertEqual(json.loads(self.inside("cat", settings).stdout), {
            "permissions": {"allow": ["Bash"]},
            "hooks": {"UserPromptSubmit": [{"matcher": "*", "hooks": retained}]},
        })
        self.assertEqual(self.inside("stat", "-c", "%a", settings).stdout.strip(), b"640")


if __name__ == "__main__":
    unittest.main(verbosity=2)
