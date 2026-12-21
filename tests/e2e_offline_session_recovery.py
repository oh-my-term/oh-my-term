#!/usr/bin/env python3
"""Verify that attaching while omtc is offline stays recoverable."""

from contextlib import ExitStack
import os
import shlex
import time

import urllib3
from playwright.sync_api import sync_playwright

from e2e_browser_pty import (
    new_authed_page,
    paste_to_xterm,
    refresh_session_until_visible,
    wait_for_buffer_contains,
    wait_for_ws_open,
)
from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    create_test_session,
    registered_linux_device,
    run_on_test_device,
    open_test_api_session,
)

urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)


def wait_until(predicate, timeout_s=15):
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.25)
    return False


def is_relay_probe(message):
    # omt.v3 frame: u16be header length, protobuf Header, then an opaque body.
    if not isinstance(message, bytes) or len(message) < 2:
        return False
    if int.from_bytes(message[:2], "big") != len(message) - 2:
        return False

    def read_varint(offset):
        value = 0
        for shift in range(0, 70, 7):
            byte = message[offset]
            offset += 1
            value |= (byte & 127) << shift
            if byte < 128:
                return value, offset
        raise ValueError("invalid varint")

    offset = 2
    try:
        while offset < len(message):
            tag, offset = read_varint(offset)
            value, offset = read_varint(offset)
            if tag == 2 << 3:  # Header.type (enum), TYPE_RELAY_PROBE = 58
                return value == 58
            if tag & 7 == 2:
                offset += value
            elif tag & 7 != 0:
                return False
    except (IndexError, ValueError):
        return False
    return False


class RelayTraffic:
    def __init__(self):
        self.current = None
        self.delay_probes = None
        self.probe_replies = []
        self.block_downlink = None
        self.block_uplink = None
        self.dropped_downlink = 0
        self.dropped_uplink = 0

    def install(self, page):
        page.route_web_socket("**/ws/terminal/**", self.connect)

    def connect(self, browser):
        relay = browser.connect_to_server()
        self.current = browser

        def from_relay(message):
            if browser is self.block_downlink:
                self.dropped_downlink += 1
            elif browser is self.delay_probes and is_relay_probe(message):
                self.probe_replies.append((time.monotonic() + 1.7, message))
            else:
                browser.send(message)

        def from_browser(message):
            if browser is self.block_uplink:
                self.dropped_uplink += 1
            else:
                relay.send(message)

        relay.on_message(from_relay)
        browser.on_message(from_browser)


def verify_adaptive_relay(page, session_id, traffic):
    page.wait_for_function("sid => !!app.terminals[sid]?._relayPathProbe", arg=session_id)
    browser_connection = traffic.current
    if browser_connection is None:
        raise RuntimeError("omta did not open a routed terminal WebSocket")
    cdp = page.context.new_cdp_session(page)

    def signal_network_change():
        # Change Chromium's online state without tearing down the live socket.
        for offline in (True, False):
            cdp.send("Network.overrideNetworkState", {
                "offline": offline, "latency": 0,
                "downloadThroughput": -1, "uploadThroughput": -1,
            })
        page.wait_for_function(
            "sid => app.terminals[sid]?._relayPathProbe?.checking === true", arg=session_id,
        )

    def wait_for_route_event(predicate, timeout):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return True
            page.wait_for_timeout(20)
        return False

    def wait_for_replacement(previous):
        if not wait_for_route_event(lambda: traffic.current is not previous, 18):
            raise RuntimeError("omta did not open a replacement relay WebSocket")
        page.wait_for_function("""sid => {
            const entry = app.terminals[sid];
            return entry?.ws?.readyState === WebSocket.OPEN && entry.wsConfirmed
                && entry.observer?.helloPending !== true && entry.e2eReady;
        }""", arg=session_id, timeout=18_000)

    try:
        traffic.delay_probes = browser_connection
        signal_network_change()
        if not wait_for_route_event(lambda: traffic.probe_replies, 5):
            raise RuntimeError("omts did not return a real relay probe reply")
        paste_to_xterm(page, session_id, "printf '%s%s\\n' 'INPUT_DURING_' 'RELAY_PROBE'\r")
        if not wait_for_buffer_contains(page, session_id, "INPUT_DURING_RELAY_PROBE", 1.5):
            raise RuntimeError("relay probe blocked live terminal input")
        release_at = traffic.probe_replies[0][0]
        page.wait_for_timeout(max(0, (release_at - time.monotonic()) * 1000))
        traffic.delay_probes = None
        browser_connection.send(traffic.probe_replies[0][1])
        page.wait_for_function("sid => !app.terminals[sid]?._relayPathProbe?.checking", arg=session_id)
        if traffic.current is not browser_connection:
            raise RuntimeError("a delayed relay reply replaced the original WebSocket")
        print("delayed relay replies kept the WebSocket and terminal input working")

        traffic.block_downlink = browser_connection
        started = time.monotonic()
        signal_network_change()
        wait_for_replacement(browser_connection)
        if traffic.dropped_downlink == 0:
            raise RuntimeError("the downlink fault did not drop real relay traffic")
        paste_to_xterm(page, session_id, "printf '%s%s\\n' 'INPUT_AFTER_' 'RELAY_REPLACEMENT'\r")
        if not wait_for_buffer_contains(page, session_id, "INPUT_AFTER_RELAY_REPLACEMENT", 8):
            raise RuntimeError("the replacement relay did not recover PTY input")
        print(f"silent downlink recovered in {time.monotonic() - started:.2f}s")

        paste_to_xterm(
            page, session_id,
            "(for i in $(seq 1 100); do printf '%s_%s\\n' RELAY_TICK \"$i\"; sleep 0.2; done)"
            " & relay_test_pid=$!\r",
        )
        if not wait_for_buffer_contains(page, session_id, "RELAY_TICK_1", 5):
            raise RuntimeError("the PTY did not start the downlink test traffic")

        browser_connection = traffic.current
        traffic.block_uplink = browser_connection
        started = time.monotonic()
        signal_network_change()
        page.wait_for_function("""sid => {
            const probe = app.terminals[sid]?._relayPathProbe?._check;
            return probe?.handover && probe.lastInbound > probe.startedAt;
        }""", arg=session_id, timeout=5_000)
        if traffic.current is not browser_connection:
            raise RuntimeError("the browser replaced the socket before receiving PTY output")
        wait_for_replacement(browser_connection)
        if traffic.dropped_uplink == 0:
            raise RuntimeError("the uplink fault did not drop real relay traffic")
        paste_to_xterm(
            page, session_id,
            "kill \"$relay_test_pid\" 2>/dev/null; printf '%s%s\\n' 'INPUT_AFTER_' 'UPLINK_LOSS'\r",
        )
        if not wait_for_buffer_contains(page, session_id, "INPUT_AFTER_UPLINK_LOSS", 8):
            raise RuntimeError("the replacement relay did not restore the PTY uplink")
        print(f"silent uplink recovered in {time.monotonic() - started:.2f}s with PTY output flowing")
    finally:
        cdp.detach()


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    admin_password = os.getenv("OMT_ADMIN_PASSWORD")
    test_token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")

    with ExitStack() as stack:
        session = stack.enter_context(open_test_api_session(base, test_token))
        ssh_target, omtc_home, linux = registered_linux_device(env, session)
        name = "offline-attach-recovery"
        session_id = create_test_session(stack, session, base, linux, name)

        def autostart(action):
            run_on_test_device(ssh_target, "sh", "-c",
                               f"cd {shlex.quote(omtc_home)} && "
                               f"DANGER_ACCEPT_INVALID_CERTS=1 ./omtc autostart {action}")

        with sync_playwright() as playwright:
            relay_traffic = RelayTraffic()
            browser_a, context_a, page_a = new_authed_page(
                playwright, base, env["OMT_ENV_URL_PREFIX"], admin_password, test_token=test_token,
                before_navigation=relay_traffic.install,
            )
            authorize_browser(stack, page_a, ssh_target)
            page_a.evaluate("() => app.setP2pDisabled(true)")
            attach_with_device_trust(page_a, session_id, linux["device_id"], name, ssh_target, omtc_home)
            deadline = time.monotonic() + 20
            while (remaining := deadline - time.monotonic()) > 0:
                response = session.get(f"{base}/api/v1/terminal/sessions/{session_id}",
                                       allow_redirects=False, timeout=min(5, remaining))
                response.raise_for_status()
                if response.status_code != 200:
                    raise RuntimeError(f"unexpected session response before omtc pause: HTTP {response.status_code}")
                if response.json().get("status") == "running":
                    break
                page_a.wait_for_timeout(min(300, max(0, deadline - time.monotonic()) * 1000))
            else:
                raise RuntimeError("session did not become running before omtc pause")
            route = session.get(f"{base}/api/v1/terminal/sessions/{session_id}/node", timeout=8)
            route.raise_for_status()
            node_id = route.json()["node_id"]
            verify_adaptive_relay(page_a, session_id, relay_traffic)

            browser_b, _context_b, page_b = new_authed_page(
                playwright,
                base,
                env["OMT_ENV_URL_PREFIX"],
                admin_password,
                storage_state=context_a.storage_state(),
            )
            resume_on_failure = stack.enter_context(ExitStack())
            resume_on_failure.callback(autostart, "resume")
            autostart("pause")
            if not wait_until(
                lambda: page_a.evaluate(
                    f"""() => {{
                        const overlay = document.getElementById('disconnectedOverlay');
                        return window.app.terminals[{session_id!r}]?.ended !== true
                            && overlay?.dataset?.mode === 'disconnected';
                    }}"""
                ),
                12,
            ):
                raise RuntimeError("observer A did not enter recoverable disconnected state")

            if not refresh_session_until_visible(page_b, session_id):
                raise RuntimeError("running session disappeared while omtc was offline")
            # Observer B is a separate context (own localStorage) — register its
            # own intent too (harmless once the session is already running).
            page_b.evaluate(
                f"() => window.app._registerLocalCreate({session_id!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'offline-attach-recovery', "
                f"deviceId: {linux['device_id']!r} }})")
            pin_node = node_id if env.get("OMT_ENV_DEPLOY_TOPOLOGY") == "multi-node" else None
            page_b.evaluate("""({sid, node}) => {
                if (node) window.app._getOrCreateTerminal(sid).wsNodeId = node;
                window.app.connectTerminal(sid);
            }""", {"sid": session_id, "node": pin_node})
            if not wait_for_ws_open(page_b, session_id, 12):
                raise RuntimeError("offline observer WebSocket did not open")

            if not wait_until(
                lambda: page_b.evaluate(
                    """() => {
                        const overlay = document.getElementById('disconnectedOverlay');
                        return overlay?.dataset?.mode === 'disconnected';
                    }"""
                ),
                8,
            ):
                state = page_b.evaluate(
                    f"""() => {{
                        const entry = window.app.terminals[{session_id!r}];
                        const overlay = document.getElementById('disconnectedOverlay');
                        return {{
                            ended: entry?.ended === true,
                            deadKind: entry?.deadSessionKind || null,
                            mode: overlay?.dataset?.mode || null,
                            visible: getComputedStyle(overlay).display !== 'none',
                            title: overlay?.querySelector('.overlay-title')?.textContent || '',
                        }};
                    }}"""
                )
                raise RuntimeError(f"offline attach did not show disconnected overlay: {state}")
            state = page_b.evaluate(
                f"""() => {{
                    const entry = window.app.terminals[{session_id!r}];
                    const overlay = document.getElementById('disconnectedOverlay');
                    return {{
                        ended: entry?.ended === true,
                        deadKind: entry?.deadSessionKind || null,
                        mode: overlay?.dataset?.mode || null,
                        visible: getComputedStyle(overlay).display !== 'none',
                    }};
                }}"""
            )
            if state["ended"] or state["deadKind"] or not state["visible"]:
                raise RuntimeError(f"offline attach became terminal: {state}")
            page_b.evaluate("sid => { window.offlineRelay = app.terminals[sid].ws; }", session_id)
            page_b.wait_for_timeout(16500)
            if not page_b.evaluate("sid => app.terminals[sid].ws === window.offlineRelay", session_id):
                raise RuntimeError("offline observer replaced its WS after the old 15s timeout")
            print("offline attach kept the same WS beyond the old 15s timeout")

            autostart("resume")
            resume_on_failure.pop_all()
            if not wait_until(
                lambda: page_b.evaluate(
                    f"() => window.app.terminals[{session_id!r}]?.e2eReady === true"
                ),
                20,
            ):
                raise RuntimeError("observer B did not recover after omtc resumed")
            resumed_route = session.get(
                f"{base}/api/v1/terminal/sessions/{session_id}/node", timeout=8
            )
            resumed_route.raise_for_status()
            resumed_node = resumed_route.json()["node_id"]
            accepted = page_b.evaluate("""sid => {
                const entry = app.terminals[sid];
                return {node: entry.relayNodeId, reused: entry.ws === window.offlineRelay};
            }""", session_id)
            if accepted["node"] != resumed_node or accepted["reused"] != (resumed_node == node_id):
                raise RuntimeError(
                    f"offline relay recovery: node {node_id} -> {resumed_node}, browser {accepted}"
                )
            if accepted["reused"]:
                print("same-node recovery reused the parked WS")
            else:
                print(f"cross-node recovery replaced the parked WS ({node_id} -> {resumed_node})")
            marker = f"OFFLINE_RECOVERY_{int(time.time())}"
            paste_to_xterm(page_b, session_id, f"printf '%s%s\\n' '{marker[:12]}' '{marker[12:]}'\r")
            if not wait_for_buffer_contains(page_b, session_id, marker, 12):
                raise RuntimeError("recovered terminal did not execute input")
            print("offline session recovered and accepted PTY input")
            paste_to_xterm(page_b, session_id, "exit\r")
            browser_b.close()
            browser_a.close()

    print("e2e_offline_session_recovery: pass")


if __name__ == "__main__":
    main()
