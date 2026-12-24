---
name: e2e-test
description: Verify Oh My Term native entry, direct terminal recovery, PTY I/O and takeover behavior using isolated local tests or a dedicated testing environment. Use for integration regressions, not ordinary unit tests.
---

Run at the repository root. Record the commit, local changes and target. Choose the smallest test that crosses the affected boundary. Do not use a personal client profile or production database.

## Local checks

Use [build prerequisites](../../../docs/build.md), Python 3.11+ and a virtual environment. Install Playwright and a websockets version with the asyncio API. Build the app assets before testing.

```bash
npm ci --prefix web
make check
python3 -m pip install playwright 'websockets>=14'
python3 -m playwright install chromium
python3 tests/native_entry_check.py
```

The entry check verifies blocked browser access and simulated native startup. For PTY recovery on Linux, use Docker, OpenSSL and a locally available compatible image with Bash. The test uses `--pull=never`. For the default image run the following commands.

```bash
docker image inspect nginx:1.31.9 >/dev/null
python3 tests/e2e_direct_terminal_reconnect.py
```

If the image is missing, pull it from a trusted registry or pass an available compatible image with `--image`. The [direct test](../../../tests/e2e_direct_terminal_reconnect.py) builds omtc or takes a candidate binary as its positional argument. It uses an internal Docker network, temporary device home and Chromium with a simulated shell. Check actual terminal output before and after reconnect. This does not exercise a packaged mobile or desktop WebView.

## Takeover and shared testing

Run these local checks with Bash, Python and ripgrep. They test the environment guard, takeover script contract and lease behavior with simulated responses.

```bash
bash scripts/test-e2e-guard.sh
bash scripts/test-e2e-takeover-contract.sh
bash tests/e2e_lease_helper.sh
```

For live takeover, use a dedicated, authorized Linux test account. Review [the takeover runner](../../../tests/e2e-takeover.sh) and [environment loader](../../../scripts/load-env.sh) first. The runner changes autostart and replaces the test transport. Confirm the selected environment has role `testing`, the target's actual client configuration points to that test service, the test credentials are scoped to it and the candidate is deployed. Never print exported secrets. If those prerequisites are absent, report live coverage as pending.

For takeover regressions, [test_takeover.sh](../../../tests/test_takeover.sh) runs on the test device itself against a server with test authentication enabled. It stops the transport and holder of the current user's `~/.omt`, so use a dedicated account. It covers these cases.

| Case | Expected result |
|---|---|
| TC1 | The new transport connects and the old one exits. Check duplicate output separately. |
| TC2, TC3 | One and then three running sessions survive |
| TC4 | After the holder is killed, its session is reported as exited or still running, never another state |
| TC5 | A session survives three rapid takeovers and one transport remains |
| TC6 | Takeover completes after the calling shell is closed |

The browser step in `tests/e2e_browser_pty.py` expects a lab harness that serves an authenticated UI at the base URL. A stock omts API endpoint cannot run that step. Without the harness, use the isolated PTY test above and verify takeover separately in two native app windows on a dedicated device. Send a unique marker from each window, check both receive it, then confirm session continuity after transport replacement.

The runner acquires its own [lease](../../../scripts/e2e/e2e_lease.sh). Do not bypass contention or wrap it in another lease. Confirm the expected device, terminal marker and session continuity across takeover. Check the lease is released and autostart restored. Clean up only resources created by this run. Record local, simulated, and real-device results separately.
