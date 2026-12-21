#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$REPO_ROOT/tests/e2e-takeover.sh"

need_pattern() {
    local pattern="$1"
    local description="$2"
    if ! rg -q "$pattern" "$SCRIPT"; then
        echo "FAIL: missing $description"
        exit 1
    fi
}

forbid_pattern() {
    local pattern="$1"
    local description="$2"
    if rg -q "$pattern" "$SCRIPT"; then
        echo "FAIL: found stale $description"
        exit 1
    fi
}

need_pattern 'e2e_lease\.sh' "E2E lease helper usage"
need_pattern 'autostart pause' "autostart pause coverage"
need_pattern 'autostart resume' "autostart resume coverage"
need_pattern 'tests/e2e_browser_pty\.py' "browser-driven takeover coverage"
need_pattern 'OMT_E2E_LINUX_HOME' "env-driven Linux E2E target"

forbid_pattern 'holder kill is permanent' "holder kill permanence assertion"
forbid_pattern '~/test-server' "legacy ad-hoc server startup path"
forbid_pattern 'status before takeover' "curl-only running-session assumption"

echo "scripts/test-e2e-takeover-contract.sh: all tests passed"
