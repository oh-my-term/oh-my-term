#!/usr/bin/env bash
# Load a local environment registry. No registry is required for development builds.
set -euo pipefail

ENV_NAME="${1:-}"
if [[ -z "$ENV_NAME" ]]; then
    echo "usage: $0 <env-name>" >&2
    exit 2
fi

CFG_DIR="${OMT_CONFIG_DIR:-$HOME/.config/oh-my-term}"
REGISTRY="$CFG_DIR/registry.toml"
if [[ ! -f "$REGISTRY" ]]; then
    echo "ERROR: registry not found at $REGISTRY" >&2
    echo "       see docs/deploy/env-setup.md" >&2
    exit 3
fi

tq() {
    local file="$1"; shift
    local filter="$1"; shift
    if command -v tomlq >/dev/null 2>&1; then
        tomlq -r "$@" "$filter" "$file"
    else
        python3 -c 'import tomllib, json, sys
with open(sys.argv[1], "rb") as f:
    print(json.dumps(tomllib.load(f)))' "$file" | jq -r "$@" "$filter"
    fi
}

ENV_CFG=$(tq "$REGISTRY" \
    '.environments[] | select(.name == $n) | .config' \
    --arg n "$ENV_NAME")
ENV_SECRETS=$(tq "$REGISTRY" \
    '.environments[] | select(.name == $n) | .secrets' \
    --arg n "$ENV_NAME")
ENV_FAMILY=$(tq "$REGISTRY" \
    '.environments[] | select(.name == $n) | .family // ""' \
    --arg n "$ENV_NAME")

if [[ -z "$ENV_CFG" || "$ENV_CFG" == "null" ]]; then
    echo "ERROR: env '$ENV_NAME' not found in $REGISTRY" >&2
    echo "       environments are <family>/<host> two-level names, e.g.:" >&2
    tq "$REGISTRY" '.environments[].name' | sed 's/^/         /' >&2
    exit 4
fi

ENV_CFG="${ENV_CFG/#\~/$HOME}"
ENV_SECRETS="${ENV_SECRETS/#\~/$HOME}"

_secrets_root=$(dirname -- "${ENV_SECRETS%/*}")
if [[ -d "$_secrets_root" ]]; then
    _loose=$(find "$_secrets_root" -type f ! -name '*.pub.b64' ! -name '*.md' \
        ! -name '*.sh' ! -perm 600 2>/dev/null || true)
    if [[ -n "$_loose" ]]; then
        find "$_secrets_root" -mindepth 1 -type d -exec chmod 700 {} + 2>/dev/null || true
        find "$_secrets_root" -type f ! -name '*.pub.b64' ! -name '*.md' \
            ! -name '*.sh' -exec chmod 600 {} + 2>/dev/null || true
        printf 'load-env: tightened permissions under %s (git restored non-0600 modes): %s\n' \
            "$_secrets_root" "${_loose//$'\n'/ }" >&2
    fi
fi

if [[ ! -f "$ENV_CFG" ]]; then
    echo "ERROR: env config not found at $ENV_CFG" >&2
    exit 5
fi

url_prefix=$( tq "$ENV_CFG" '.nginx.url_prefix')
server_url=$( tq "$ENV_CFG" '.omts.server_url')
public_url=$( tq "$ENV_CFG" '.nginx.public_url')
host_root=$(  tq "$ENV_CFG" '.nginx.host_root // .nginx.root')
config_dropin=$(tq "$ENV_CFG" '.nginx.config_dropin // ""')
config_upstreams=$(tq "$ENV_CFG" '.nginx.config_upstreams // ""')
nginx_mode=$(tq "$ENV_CFG" '.nginx.mode // ""')
ssh_host=$(   tq "$ENV_CFG" '.deployment.ssh_host')
ssh_user=$(   tq "$ENV_CFG" '.deployment.ssh_user')
deploy_path=$(tq "$ENV_CFG" '.deployment.deploy_path')
role=$(       tq "$ENV_CFG" '.deployment.role')
deploy_topology=$(tq "$ENV_CFG" '.deployment.topology // ""')
deploy_roles=$(tq "$ENV_CFG" '.deployment.roles // [] | join(",")')
deploy_roles=$(printf '%s' "$deploy_roles" | tr -d ' "' | tr '[:upper:]' '[:lower:]')
if [[ -z "$deploy_roles" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml [deployment] roles is required (a list drawn from omts, omtd-mirror — it replaced the old kind knob)" >&2
    exit 6
fi
_dups=$(printf '%s' "$deploy_roles" | tr ',' '\n' | sort | uniq -d | tr '\n' ' ')
if [[ -n "$_dups" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml [deployment] roles has duplicate entries: $_dups" >&2
    exit 6
fi
for _r in $(printf '%s' "$deploy_roles" | tr ',' ' '); do
    case "$_r" in
        omts|omtd-mirror) ;;
        *) echo "ERROR: envs/$ENV_NAME.toml [deployment] roles entries must be omts, or omtd-mirror (got: $_r)" >&2; exit 6 ;;
    esac
done
role_has() { case ",$deploy_roles," in *",$1,"*) return 0 ;; *) return 1 ;; esac; }
_stale_kind=$(tq "$ENV_CFG" '.deployment.kind // ""')
if [[ -n "$_stale_kind" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml [deployment] still sets kind='$_stale_kind' — kind was replaced by roles; delete the field" >&2
    exit 6
fi
if role_has omtd-mirror; then _roles_serve_dist=true; else _roles_serve_dist=false; fi
serves_dist_channel=$(tq "$ENV_CFG" '.deployment.serves_dist_channel')
case "$serves_dist_channel" in
    true|false) ;;
    null|"") serves_dist_channel="" ;;
    *) echo "ERROR: envs/$ENV_NAME.toml [deployment] serves_dist_channel must be true or false (got: $serves_dist_channel)" >&2; exit 6 ;;
esac
if [[ -n "$serves_dist_channel" && "$serves_dist_channel" != "$_roles_serve_dist" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml serves_dist_channel=$serves_dist_channel contradicts roles='$deploy_roles' (derived: $_roles_serve_dist) — fix roles and drop the explicit field" >&2
    exit 6
fi
serves_dist_channel=$_roles_serve_dist
omtd_deploy=$(tq "$ENV_CFG" '.deployment.omtd_deploy // ["omtc","omta","omtn"] | join(",")')
omtd_deploy=$(printf '%s' "$omtd_deploy" | tr -d ' "' | tr '[:upper:]' '[:lower:]')
case "$omtd_deploy" in
    "") omtd_deploy="omtc,omta,omtn" ;;
esac
for c in $(printf '%s' "$omtd_deploy" | tr ',' ' '); do
    case "$c" in
        omtc|omta|omtn|omtn-desktop) ;;
        *) echo "ERROR: envs/$ENV_NAME.toml [deployment] omtd_deploy entries must be omtc, omta, omtn or omtn-desktop (got: $c)" >&2; exit 6 ;;
    esac
done
upgrade_source=$(tq "$ENV_CFG" '.deployment.upgrade_source // ""')
if [[ "$role" == "production" ]] && { role_has omts || role_has omtd-mirror; }; then
    case "$upgrade_source" in
        github|gitee) ;;
        *) echo "ERROR: envs/$ENV_NAME.toml [deployment] upgrade_source must be 'github' or 'gitee' — production envs with pull roles require it (got: '${upgrade_source:-<missing>}')" >&2; exit 6 ;;
    esac
fi
case "$deploy_topology" in
    single-node|multi-node) ;;
    "") ;;
    *) echo "ERROR: envs/$ENV_NAME.toml [deployment] topology must be 'single-node' or 'multi-node' (got: $deploy_topology)" >&2; exit 6 ;;
esac
trust_proxy=$(tq "$ENV_CFG" '.omts.trust_proxy // false')
case "$trust_proxy" in
    true|false) ;;
    *) trust_proxy=false ;;
esac
metrics_allow_cidrs=$(tq "$ENV_CFG" '.omts.metrics_allow_cidrs // [] | join(",")')
stun_listen=$(tq "$ENV_CFG" '.omts.stun_listen // ""')
stun_public_addr=$(tq "$ENV_CFG" '.omts.stun_public_addr // ""')
node1_port=$(tq "$ENV_CFG" '.omts.listen // ""' | sed -n 's/.*:\([0-9]*\)$/\1/p')
node2_port=$(tq "$ENV_CFG" '.omts.listen_2 // ""' | sed -n 's/.*:\([0-9]*\)$/\1/p')
if [[ -n "$stun_listen" && -z "$stun_public_addr" ]] || [[ -z "$stun_listen" && -n "$stun_public_addr" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml [omts] stun_listen and stun_public_addr must be set together (both or neither)" >&2
    exit 6
fi
stun_listen_2=$(tq "$ENV_CFG" '.omts.stun_listen_2 // ""')
stun_public_addr_2=$(tq "$ENV_CFG" '.omts.stun_public_addr_2 // ""')
if [[ -n "$stun_listen_2" && -z "$stun_public_addr_2" ]] || [[ -z "$stun_listen_2" && -n "$stun_public_addr_2" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml [omts] stun_listen_2 and stun_public_addr_2 must be set together (both or neither)" >&2
    exit 6
fi
if [[ -n "$stun_listen" && -n "$stun_listen_2" && "$stun_listen" == "$stun_listen_2" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml [omts] stun_listen and stun_listen_2 must bind different ports (same-host nodes share the network namespace)" >&2
    exit 6
fi
egress_proxy=$(tq "$ENV_CFG" '.omts.egress_proxy // ""')
egress_no_proxy=$(tq "$ENV_CFG" '.omts.egress_no_proxy // ""')

inactivity_enabled=$(tq "$ENV_CFG" '.omts.inactivity_enabled // false')
case "$inactivity_enabled" in
    true|false) ;;
    *) echo "ERROR: envs/$ENV_NAME.toml [omts] inactivity_enabled must be true or false (got: $inactivity_enabled)" >&2; exit 6 ;;
esac
inactivity_disable_days=$(tq "$ENV_CFG" '.omts.inactivity_disable_days // 180')
inactivity_delete_days=$(tq "$ENV_CFG" '.omts.inactivity_delete_days // 90')
inactivity_sweep_interval=$(tq "$ENV_CFG" '.omts.inactivity_sweep_interval_secs // 3600')
for pair in "inactivity_disable_days:$inactivity_disable_days" "inactivity_delete_days:$inactivity_delete_days" "inactivity_sweep_interval:$inactivity_sweep_interval"; do
    key=${pair%%:*}; val=${pair#*:}
    case "$val" in
        ''|*[!0-9]*) echo "ERROR: envs/$ENV_NAME.toml [omts] $key must be a non-negative integer (got: $val)" >&2; exit 6 ;;
    esac
done

derp_enable=$(tq "$ENV_CFG" '.omts.derp_enable // false')
case "$derp_enable" in
    true|false) ;;
    *) echo "ERROR: envs/$ENV_NAME.toml [omts] derp_enable must be true or false (got: $derp_enable)" >&2; exit 6 ;;
esac
derp_policy=$(tq "$ENV_CFG" '.omts.derp_policy // "account"')
derp_public_url=$(tq "$ENV_CFG" '.omts.derp_public_url // ""')
derp_public_url_2=$(tq "$ENV_CFG" '.omts.derp_public_url_2 // ""')
derp_listen=$(tq "$ENV_CFG" '.omts.derp_listen // ""')
derp_listen_2=$(tq "$ENV_CFG" '.omts.derp_listen_2 // ""')
if [[ -n "$derp_listen" && -n "$derp_listen_2" && "$derp_listen" == "$derp_listen_2" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml [omts] derp_listen and derp_listen_2 must bind different ports (same-host nodes share the network namespace)" >&2
    exit 6
fi
derp_ip_mode=$(tq "$ENV_CFG" '.omts.derp_ip_mode // false')
case "$derp_ip_mode" in
    true|false) ;;
    *) echo "ERROR: envs/$ENV_NAME.toml [omts] derp_ip_mode must be true or false (got: $derp_ip_mode)" >&2; exit 6 ;;
esac
derp_cert_dir=$(tq "$ENV_CFG" '.omts.derp_cert_dir // "/data"')
derp_only=$(tq "$ENV_CFG" '.omts.derp_only // false')
case "$derp_only" in
    true|false) ;;
    *) echo "ERROR: envs/$ENV_NAME.toml [omts] derp_only must be true or false (got: $derp_only)" >&2; exit 6 ;;
esac
derp_no_relay=$(tq "$ENV_CFG" '.omts.derp_no_relay // false')
case "$derp_no_relay" in
    true|false) ;;
    *) echo "ERROR: envs/$ENV_NAME.toml [omts] derp_no_relay must be true or false (got: $derp_no_relay)" >&2; exit 6 ;;
esac
if [[ "$derp_only" == "true" && "$derp_policy" == "account" ]]; then
    echo "ERROR: envs/$ENV_NAME.toml [omts] derp_only=true cannot use derp_policy='account' (no account database; set derp_policy='public' or 'token')" >&2
    exit 6
fi

release_host=$(tq "$ENV_CFG" '.release.host // ""')
release_key=$( tq "$ENV_CFG" '.release.key_path // ""')

win_host=$(    tq "$ENV_CFG" '.clients.windows.host // ""')
win_user=$(    tq "$ENV_CFG" '.clients.windows.user // ""')
win_pass=$(    tq "$ENV_CFG" '.clients.windows.password // ""')
win_cdp_port=$(tq "$ENV_CFG" '.clients.windows.cdp_port // ""')
linux_host=$(  tq "$ENV_CFG" '.clients.linux.host // ""')
linux_user=$(  tq "$ENV_CFG" '.clients.linux.user // ""')
linux_home=$(  tq "$ENV_CFG" '.clients.linux.home // ""')
linux_device_name=$(tq "$ENV_CFG" '.clients.linux.device_name // ""')
linux_device_id=$(  tq "$ENV_CFG" '.clients.linux.device_id // ""')
linux_vnc_pass=$(tq "$ENV_CFG" '.clients.linux.vnc_password // ""')
android_adb_connect=$(tq "$ENV_CFG" '.clients.android.adb_connect // ""')
android_adb_serial=$( tq "$ENV_CFG" '.clients.android.adb_serial // ""')
admin_user=$(  tq "$ENV_CFG" '.credentials.admin.username // ""')
admin_pass=$(  tq "$ENV_CFG" '.credentials.admin.password // ""')

linux_home_real=""
linux_home_is_current_user=""
if [[ -n "$linux_home" ]]; then
    linux_home_real=$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$linux_home")
    current_omt_real=$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$HOME/.omt")
    if [[ "$linux_home_real" == "$current_omt_real" ]]; then
        linux_home_is_current_user="true"
    else
        linux_home_is_current_user="false"
    fi
fi

cat <<EOF
export OMT_ENV_NAME=$(printf '%q' "$ENV_NAME")
export OMT_ENV_ROLE=$(printf '%q' "$role")
export OMT_ENV_ROLES=$(printf '%q' "$deploy_roles")
export OMT_ENV_KEY_FAMILY=$(printf '%q' "$ENV_FAMILY")
export OMT_ENV_SECRETS=$(printf '%q' "$ENV_SECRETS")
export OMT_ENV_URL_PREFIX=$(printf '%q' "$url_prefix")
export OMT_ENV_SERVER_URL=$(printf '%q' "$server_url")
export OMT_ENV_PUBLIC_URL=$(printf '%q' "$public_url")
export OMT_ENV_HOST_ROOT=$(printf '%q' "$host_root")
export OMT_ENV_SSH_HOST=$(printf '%q' "$ssh_host")
export OMT_ENV_SSH_USER=$(printf '%q' "$ssh_user")
export OMT_ENV_DEPLOY_PATH=$(printf '%q' "$deploy_path")
export OMT_ENV_DEPLOY_TOPOLOGY=$(printf '%q' "$deploy_topology")
export OMT_ENV_SERVES_DIST_CHANNEL=$serves_dist_channel
export OMT_ENV_OMTD_DEPLOY=$(printf '%q' "$omtd_deploy")
export OMT_TRUST_PROXY=$(printf '%q' "$trust_proxy")
export OMT_METRICS_ALLOW_CIDRS=$(printf '%q' "$metrics_allow_cidrs")
export OMT_STUN_LISTEN=$(printf '%q' "$stun_listen")
export OMT_STUN_PUBLIC_ADDR=$(printf '%q' "$stun_public_addr")
export OMT_STUN_LISTEN_2=$(printf '%q' "$stun_listen_2")
export OMT_STUN_PUBLIC_ADDR_2=$(printf '%q' "$stun_public_addr_2")
export OMT_INACTIVITY_ENABLED=$inactivity_enabled
export OMT_INACTIVITY_DISABLE_DAYS=$inactivity_disable_days
export OMT_INACTIVITY_DELETE_DAYS=$inactivity_delete_days
export OMT_INACTIVITY_SWEEP_INTERVAL_SECS=$inactivity_sweep_interval
export OMT_DERP_ENABLE=$derp_enable
export OMT_DERP_POLICY=$(printf '%q' "$derp_policy")
export OMT_DERP_PUBLIC_URL=$(printf '%q' "$derp_public_url")
export OMT_DERP_PUBLIC_URL_2=$(printf '%q' "$derp_public_url_2")
export OMT_DERP_LISTEN=$(printf '%q' "$derp_listen")
export OMT_DERP_LISTEN_2=$(printf '%q' "$derp_listen_2")
export OMT_DERP_IP_MODE=$derp_ip_mode
export OMT_DERP_CERT_DIR=$(printf '%q' "$derp_cert_dir")
export OMT_DERP_ONLY=$derp_only
export OMT_DERP_NO_RELAY=$derp_no_relay
EOF
if [[ -n "$config_dropin" ]]; then
    printf 'export OMT_ENV_NGINX_CONFIG_DROPIN=%q\n' "$config_dropin"
else
    printf 'unset OMT_ENV_NGINX_CONFIG_DROPIN\n'
fi
printf 'export OMT_ENV_NGINX_MODE=%q\n' "$nginx_mode"
if [[ -n "$config_upstreams" ]]; then
    printf 'export OMT_ENV_NGINX_CONFIG_UPSTREAMS=%q\n' "$config_upstreams"
else
    printf 'unset OMT_ENV_NGINX_CONFIG_UPSTREAMS\n'
fi
if [[ -n "$egress_proxy" ]]; then
    printf 'export OMT_ENV_EGRESS_PROXY=%q\n' "$egress_proxy"
else
    printf 'unset OMT_ENV_EGRESS_PROXY\n'
fi
if [[ -n "$egress_no_proxy" ]]; then
    printf 'export OMT_ENV_EGRESS_NO_PROXY=%q\n' "$egress_no_proxy"
else
    printf 'unset OMT_ENV_EGRESS_NO_PROXY\n'
fi
if [[ -n "$upgrade_source" ]]; then
    printf 'export OMT_ENV_UPGRADE_SOURCE=%q\n' "$upgrade_source"
else
    printf 'unset OMT_ENV_UPGRADE_SOURCE\n'
fi
if [[ -n "$node1_port" ]]; then
    printf 'export OMT_ENV_NODE1_PORT=%q\n' "$node1_port"
else
    printf 'unset OMT_ENV_NODE1_PORT\n'
fi
if [[ -n "$node2_port" ]]; then
    printf 'export OMT_ENV_NODE2_PORT=%q\n' "$node2_port"
else
    printf 'unset OMT_ENV_NODE2_PORT\n'
fi
[[ -n "$release_host" ]] && printf 'export OMT_RELEASE_HOST=%q\n'     "$release_host"
[[ -n "$release_key"  ]] && printf 'export OMT_RELEASE_KEY_PATH=%q\n' "$release_key"
[[ -n "$linux_host"   ]] && printf 'export OMT_E2E_LINUX_HOST=%q\n'   "$linux_host"
[[ -n "$linux_user"   ]] && printf 'export OMT_E2E_LINUX_USER=%q\n'   "$linux_user"
[[ -n "$linux_home"   ]] && printf 'export OMT_E2E_LINUX_HOME=%q\n'   "$linux_home"
[[ -n "$linux_device_name" ]] && printf 'export OMT_E2E_LINUX_DEVICE_NAME=%q\n' "$linux_device_name"
[[ -n "$linux_device_id" ]] && printf 'export OMT_E2E_LINUX_DEVICE_ID=%q\n' "$linux_device_id"
[[ -n "$linux_vnc_pass" ]] && printf 'export OMT_E2E_LINUX_VNC_PASS=%q\n' "$linux_vnc_pass"
[[ -n "$linux_home_real" ]] && printf 'export OMT_E2E_LINUX_HOME_REALPATH=%q\n' "$linux_home_real"
[[ -n "$linux_home_is_current_user" ]] && printf 'export OMT_E2E_LINUX_HOME_IS_CURRENT_USER=%q\n' "$linux_home_is_current_user"
[[ -n "$android_adb_connect" ]] && printf 'export OMT_E2E_ANDROID_ADB_CONNECT=%q\n' "$android_adb_connect"
[[ -n "$android_adb_serial" ]] && printf 'export OMT_E2E_ANDROID_ADB_SERIAL=%q\n' "$android_adb_serial"
[[ -n "$win_host"     ]] && printf 'export OMT_E2E_WIN_HOST=%q\n'     "$win_host"
[[ -n "$win_user"     ]] && printf 'export OMT_E2E_WIN_USER=%q\n'     "$win_user"
[[ -n "$win_pass"     ]] && printf 'export OMT_E2E_WIN_PASS=%q\n'     "$win_pass"
[[ -n "$win_cdp_port" ]] && printf 'export OMT_E2E_WIN_CDP_PORT=%q\n' "$win_cdp_port"
[[ -n "$admin_user"   ]] && printf 'export OMT_E2E_ADMIN_USER=%q\n'   "$admin_user"
[[ -n "$admin_pass"   ]] && printf 'export OMT_E2E_ADMIN_PASS=%q\n'   "$admin_pass"

if [[ -f "$ENV_SECRETS" ]]; then
    while IFS= read -r line || [[ -n "$line" ]]; do
        # Strip CR (dos line endings) and ignore blanks / comments.
        line="${line%$'\r'}"
        [[ -z "$line" || "$line" =~ ^[[:space:]]*# ]] && continue
        if [[ "$line" == *"="* ]]; then
            k="${line%%=*}"
            v="${line#*=}"
        else
            k="$line"
            v=""
        fi
        [[ -z "$k" || "$k" =~ ^[[:space:]]*# ]] && continue
        printf 'export %s=%q\n' "$k" "$v"
    done < "$ENV_SECRETS"
fi
