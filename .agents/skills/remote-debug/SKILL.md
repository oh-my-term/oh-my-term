---
name: remote-debug
description: Diagnose a running Oh My Term workspace through an authorized Remote Debug connection. Use for terminal reconnect loops, missing output, input problems or snapshot replay, with the app's direct or relay address.
---

## Establish scope

Ask the owner to start Remote Debug in the affected app if it is not running. Confirm the workspace, device, terminal session and displayed address. An authorization can cover several accounts. Limit probes to the requested target.

- For direct mode, run the operator on the same machine for a loopback address. Do not expand the listener to other interfaces.
- For relay mode, use the selected profile's HTTPS base URL including its prefix. Keep any `@n<id>` suffix on the code. The operator builds the WebSocket path.
- Use the full code locally via a protected input. Do not send it in chat, put it in process arguments or save it with diagnostics. Serialize commands for each code. Stop on invalid or expired authorization.

## Probe from the checkout root

Use Python 3.11+ with `cryptography` and `websockets`. Inspect [the operator](../../../tests/remote_debug_operator.py) with `python3 tests/remote_debug_operator.py --help`. In an interactive Bash shell the owner can run the following, substituting the displayed address and the selected session ID at the prompts.

```bash
(
  set -eu
  set +x
  umask 077
  read -r -p 'Base URL: ' base
  read -r -p 'Session ID: ' sid
  test -n "$sid"
  read -rs -p 'Remote Debug code: ' code
  printf '\n'
  out=$(mktemp -d)
  printf 'Private diagnostics directory: %s\n' "$out"
  printf '%s\n' "$code" | python3 tests/remote_debug_operator.py \
    --base-url "$base" --code-stdin --session-id "$sid" \
    --command dumpTerminalDiagnostics > "$out/result.json"
)
```

Check JSON success and error fields even on exit code zero. Start with `ping` instead if testing connectivity alone. Do not share raw output. Separate transport, authentication and session attachment failures. An unattached session may have no terminal state yet.

## Narrow the probe

- For missing output compare `dumpTerminalState` and `dumpXtermOperationHistory` for the same session. Repeated bytes alone cannot prove duplicate rendering.
- For input problems use `startTerminalInteractionTrace`, reproduce, then `dumpTerminalInteractionTrace` and `stopTerminalInteractionTrace`. Stop traces you start even if collection fails.
- For passive snapshot capture use `traceNextSnapshotReplay --args-json '{"requestRefresh":false}'` as the command and option, then `dumpSnapshotReplayTrace` after a natural replay. Distinguish truncated samples from missing events.

Refresh, attach, input, reconnect and other writes require both the owner's request and current page write capability. A snapshot trace requests a refresh by default. Do not retry a denied write. Report timestamps, observed state and evidence gaps without session content or identifiers.
