# Takeover Bug Test Plan

## Bugs Under Test

### Bug 1: Output Doubled After Takeover
**Root cause**: During takeover, the new transport's holder relay connects to the PTY holder immediately (before WS takeover completes). The holder broadcasts output to ALL connected UDS clients. Both old and new transports forward the same output to the server, causing the browser to display everything twice.

### Bug 2: Session Closed After Takeover
**Root cause (primary)**: The doubled output can overflow the browser's 1024-message buffer in the server hub, causing the server to drop the browser WS connection. On reconnect, the browser may see stale state.

**Root cause (secondary)**: In `claim_on_connect`, `list_sessions` uses `unwrap_or_default()`. If the holder connection fails, reconcile sends an empty live-ID list, causing the server to mark ALL running sessions for the device as exited.

## Test Environment

- test server: `dev.example.com:7443` (user `omt`)
- Test auth: `--enable-test-auth --test-token <token>` (temporary, removed after testing)

## Test Cases

### TC1: Verify output is NOT doubled after takeover

**Setup**:
1. Start transport: `omtc start` (foreground, PID1)
2. Create a session running `yes | head -100` (generates predictable output)
3. Connect browser WS to the session
4. Capture output count

**Action**:
5. Run `omtc takeover` (PID2)
6. Wait for takeover to complete (PID1 exits)

**Verify**:
7. Browser received output lines WITHOUT duplicates
8. PID1 process has exited
9. PID2 is the active transport (check terminal.pid)

### TC2: Verify session survives takeover

**Setup**:
1. Start transport
2. Create a long-running session (e.g., `sleep 3600`)
3. Note session ID and verify status = "running"

**Action**:
4. Run `omtc takeover`
5. Wait for takeover to complete

**Verify**:
6. Session status is still "running" in DB (via API)
7. Browser can still send input and receive output
8. Session route exists for the new client_key

### TC3: Verify reconcile doesn't kill sessions on successful takeover

**Setup**:
1. Start transport
2. Create 3 sessions (mix of running and exited)
3. Note running session IDs

**Action**:
4. Run `omtc takeover`

**Verify**:
5. All previously-running sessions are still running
6. Previously-exited sessions remain exited
7. Server logs show claim with correct session IDs

### TC4: Verify reconcile is skipped when list_sessions fails

**Setup**:
1. Start transport with sessions running
2. Stop the PTY holder process (kill holder PID)
3. Remove holder socket

**Action**:
4. Run `omtc takeover`

**Verify**:
5. Transport logs show "list_sessions failed, skipping reconcile"
6. Running sessions in DB are NOT marked as exited
7. New holder is started by the new transport

### TC5: Browser WS survives takeover without buffer overflow

**Setup**:
1. Start transport
2. Create a session running a high-output command (e.g., `yes | head -1000`)
3. Connect browser WS

**Action**:
4. During active output, run `omtc takeover`

**Verify**:
5. Browser WS connection is not dropped (no reconnect triggered by buffer overflow)
6. After takeover, browser receives `device_reconnected` and reconnects cleanly
7. Terminal shows correct output (snapshot from refresh)

### TC6: Takeover survives calling-shell close

**Setup**:
1. Ensure a fresh omtc transport is running; record `old_pid`.
2. Clear the TC6 log at `/tmp/tc6-takeover.log`.

**Action**:
3. Spawn `omtc takeover` inside a `setsid bash -c ...` wrapper so
   it has its own session.
4. Wait ~1s, then `kill -HUP -<wrapper_pid>` followed by `kill -KILL -<wrapper_pid>`
   to simulate the user closing their terminal mid-handoff.

**Verify**:
5. Within 30s, `transport_pid` returns a PID different from `old_pid` — the
   detached worker has reached steady state.
6. omts reports the device as online.

**Rationale**:

The supervisor/worker split's core promise is that the worker detaches
(via setsid/DETACHED_PROCESS) before the supervisor returns. A SIGHUP to
the supervisor's process group must not reach the worker. TC6 verifies
this property end-to-end.

## E2E Test Script

See `tests/test_takeover.sh` for automated E2E script.
