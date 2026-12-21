#!/usr/bin/env bash
# Unit-level regression test for `render.sh <env-name> prod-multi-node[-upstreams]`
# — the dual-node PROD topology (multi-node Phase 2 §6): shared-nginx dropin +
# http-level companion for sites-enabled/.
#
# Pins:
#   - the dropin render swaps the four proxy families to omts_pool with
#     proxy_next_upstream and adds the merged node-segment location with the
#     real prefix;
#   - the upstreams render carries both node ports and the two maps;
#   - the default (no template arg) render of the SAME env stays single-node
#     even when [omts] listen_2 is present (design §0.1 promise 3);
#   - guards: non-production role / non-shared mode / missing listen_2 each
#     fail loudly instead of rendering a half-substituted config.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

mkdir -p "$TMP/envs" "$TMP/secrets"

cat > "$TMP/registry.toml" <<EOF
[[environments]]
name    = "rendertestprod"
config  = "$TMP/envs/rendertestprod.toml"
secrets = "$TMP/secrets/rendertestprod.env"

[[environments]]
name    = "rendertestprodsingle"
config  = "$TMP/envs/rendertestprodsingle.toml"
secrets = "$TMP/secrets/rendertestprodsingle.env"
EOF

# Dual-node prod-shaped env: shared nginx + listen + listen_2.
cat > "$TMP/envs/rendertestprod.toml" <<EOF
[deployment]
role           = "production"
ssh_host       = "ssh.render-test.example"
ssh_user       = "deploy"
deploy_path    = "/tmp/fake/deploy"

[nginx]
mode           = "shared"
root           = "/usr/share/nginx/html/omt4280"
config_dropin  = "/tmp/fake/nginx/sites-available/omt4280.location"
domain         = "render-test.example"
url_prefix     = "/omt4280"
public_url     = "https://render-test.example/omt4280"
tls            = "existing"

[omts]
container_name   = "omts-rendertestprod"
listen           = "127.0.0.1:6444"
listen_2         = "127.0.0.1:6445"
server_url       = "https://render-test.example"
url_prefix       = "/omt4280"
enable_test_auth = false
EOF

# Single-node env: no listen_2.
sed '/^listen_2 /d' "$TMP/envs/rendertestprod.toml" > "$TMP/envs/rendertestprodsingle.toml"

touch "$TMP/secrets/rendertestprod.env" "$TMP/secrets/rendertestprodsingle.env"
chmod 0700 "$TMP/secrets"

export OMT_CONFIG_DIR="$TMP"

echo "# 1. Dropin render: pool + failover + node-segment with the real prefix"
OUT=$(bash "$REPO_ROOT/deploy/nginx/render.sh" rendertestprod prod-multi-node)
grep -q 'proxy_pass http://omts_pool/api/;' <<<"$OUT" || { echo "FAIL: api family not on omts_pool"; exit 1; }
grep -q 'proxy_pass http://omts_pool/auth/;' <<<"$OUT" || { echo "FAIL: auth family not on omts_pool"; exit 1; }
grep -q 'proxy_pass http://omts_pool/ws/;' <<<"$OUT" || { echo "FAIL: ws family not on omts_pool"; exit 1; }
grep -q 'proxy_pass http://omts_pool/metrics;' <<<"$OUT" || { echo "FAIL: metrics family not on omts_pool"; exit 1; }
[ "$(grep -c 'proxy_next_upstream error timeout http_502 http_503;' <<<"$OUT")" -ge 4 ] \
    || { echo "FAIL: expected proxy_next_upstream on all four families"; exit 1; }
grep -qF 'location ~ ^/omt4280/n(\d+)/(api|auth|ws|metrics)(/.*)?$ {' <<<"$OUT" \
    || { echo "FAIL: node-segment location missing or prefix not substituted"; exit 1; }
grep -q 'proxy_pass http://$node_pool/$nseg_family$nseg_rest$is_args$args;' <<<"$OUT" \
    || { echo "FAIL: node-segment map dispatch missing"; exit 1; }
grep -q 'set $nseg_family $2;' <<<"$OUT" \
    || { echo "FAIL: captures not frozen into named variables (CORS ifs clobber $2/$3)"; exit 1; }

echo "# 1b. omtd landing is served: index + landing.js + bare-prefix 301"
# index.html must NOT sit in the retired-route 404 regex, the bare prefix must
# redirect to the landing, and both landing files must carry no-store + CSP.
if grep -B2 'return 404' <<<"$OUT" | grep -q 'index\.html'; then
    echo "FAIL: index.html still 404-ed by the retired-route regex"
    exit 1
fi
grep -qF 'location = /omt4280 { return 301 /omt4280/; }' <<<"$OUT" \
    || { echo "FAIL: bare prefix must 301 to the landing"; exit 1; }
LANDLINE='location ~ ^/omt4280/(index\.html|landing\.js)$ {'
grep -qF "$LANDLINE" <<<"$OUT" || { echo "FAIL: landing files location missing"; exit 1; }
LANDLOC=$(grep -A8 -F "$LANDLINE" <<<"$OUT")
grep -q 'Cache-Control "no-store"' <<<"$LANDLOC" \
    || { echo "FAIL: landing files must be no-store (stable filename, mutable content)"; exit 1; }
grep -q 'Content-Security-Policy $csp_ui' <<<"$LANDLOC" \
    || { echo "FAIL: landing files must carry the UI CSP"; exit 1; }
grep -q 'Strict-Transport-Security' <<<"$LANDLOC" \
    || { echo "FAIL: landing files must carry HSTS"; exit 1; }

# No surviving placeholders outside comments.
if sed -e 's/^\s*#.*//' <<<"$OUT" | grep -q '@@'; then
    echo "FAIL: unsubstituted placeholder left in dropin output"
    exit 1
fi

echo "# 2. Upstreams render: both ports + both maps, no CSP markers"
OUT=$(bash "$REPO_ROOT/deploy/nginx/render.sh" rendertestprod prod-multi-node-upstreams)
grep -q 'server 127.0.0.1:6444 max_fails=1 fail_timeout=10s;' <<<"$OUT" || { echo "FAIL: node-1 server line missing"; exit 1; }
grep -q 'server 127.0.0.1:6445 max_fails=1 fail_timeout=10s;' <<<"$OUT" || { echo "FAIL: node-2 server line missing (@@OMTS_PORT_2@@ not substituted)"; exit 1; }
grep -q 'map $nid $node_pool {' <<<"$OUT" || { echo "FAIL: node_pool map missing"; exit 1; }
grep -q 'map $http_upgrade $connection_upgrade {' <<<"$OUT" || { echo "FAIL: connection_upgrade map missing"; exit 1; }
# The companion carries no locations, so it must not leak CSP hash content.
grep -q 'csp_h' <<<"$OUT" && { echo "FAIL: CSP hash content leaked into the http-level companion"; exit 1; }
if sed -e 's/^\s*#.*//' <<<"$OUT" | grep -q '@@'; then
    echo "FAIL: unsubstituted placeholder left in upstreams output"
    exit 1
fi

echo "# 3. Default render of the SAME env stays single-node (§0.1 promise 3)"
OUT=$(bash "$REPO_ROOT/deploy/nginx/render.sh" rendertestprod)
! grep -q 'omts_pool' <<<"$OUT" || { echo "FAIL: default render picked up the pool"; exit 1; }
! grep -qF '/n(\d+)/' <<<"$OUT" || { echo "FAIL: default render carries node-segment routing"; exit 1; }
grep -q 'proxy_pass http://127.0.0.1:6444/api/;' <<<"$OUT" || { echo "FAIL: default render lost the direct api proxy_pass"; exit 1; }

echo "# 4. Missing listen_2 fails loudly"
if bash "$REPO_ROOT/deploy/nginx/render.sh" rendertestprodsingle prod-multi-node >/dev/null 2>&1; then
    echo "FAIL: prod-multi-node rendered without listen_2"
    exit 1
fi

echo "# 5. Guards: wrong role / wrong nginx mode fail loudly"
sed 's/^role           = "production"/role           = "testing"/' "$TMP/envs/rendertestprod.toml" > "$TMP/envs/rendertestprod.toml.new" && mv "$TMP/envs/rendertestprod.toml.new" "$TMP/envs/rendertestprod.toml"
if bash "$REPO_ROOT/deploy/nginx/render.sh" rendertestprod prod-multi-node >/dev/null 2>&1; then
    echo "FAIL: prod-multi-node rendered for a testing env"
    exit 1
fi
sed 's/^role           = "testing"/role           = "production"/; s/^mode           = "shared"/mode           = "dedicated"/' "$TMP/envs/rendertestprod.toml" > "$TMP/envs/rendertestprod.toml.new" && mv "$TMP/envs/rendertestprod.toml.new" "$TMP/envs/rendertestprod.toml"
if bash "$REPO_ROOT/deploy/nginx/render.sh" rendertestprod prod-multi-node >/dev/null 2>&1; then
    echo "FAIL: prod-multi-node rendered for a dedicated env"
    exit 1
fi

echo "render_test_nginx_prod_multi_node: PASS"
