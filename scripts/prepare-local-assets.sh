#!/usr/bin/env bash
# Rebuild the gitignored local omta artifacts that omtn-desktop embeds at
# compile time (build.rs checks them and points here):
#   - crates/omta-loader/  — the 7 loader shells, regenerated from the
#     TRACKED crates/omtn-loader.html template (the filename is the runtime
#     key), plus 2 icons — always fresh, also overwrites placeholder stubs
#   - web/static/          — the 7 assembled pages, copied from the source
#
#   scripts/prepare-local-assets.sh [--from <dir>]
#
# <dir> must contain web/static/ with the assembled pages and icons: the
# workspace _work works AFTER `integrate-view.py` AND `make assemble` in the
# _work (integrate alone copies sources, it does not assemble), and so does
# any assemble bundle. Default: first _work found walking up from the repo
# root. Idempotent — rerun after a fresh assemble to refresh this checkout.
set -euo pipefail

root=$(git rev-parse --show-toplevel)
from=""
if [[ ${1:-} == "--from" ]]; then
    [[ -n ${2:-} ]] || { echo "usage: $0 [--from <dir with web/static>]" >&2; exit 2; }
    from=$2
elif [[ -n ${1:-} ]]; then
    echo "usage: $0 [--from <dir with web/static>]" >&2
    exit 2
fi
if [[ -z $from ]]; then
    d=$root
    while [[ $d != / ]]; do
        if [[ -d $d/_work/web/static ]]; then
            from=$d/_work
            break
        fi
        d=$(dirname "$d")
    done
fi
if [[ -z $from || ! -d $from/web/static ]]; then
    echo "no source with web/static/ found; pass --from <dir> (a workspace _work post-assemble, or any assemble bundle)" >&2
    exit 1
fi

entries="admin.html index.html native-confirm.html native-ssh-creds.html oauth-callback.html onboarding.html profile-switcher.html terminal.html trusted-devices.html"
for e in $entries; do
    [[ -f $from/web/static/$e ]] || { echo "source missing web/static/$e" >&2; exit 1; }
done
[[ -f $from/web/static/omt-mobile-icon.png && -f $from/web/static/ui/omt-mobile-icon.png ]] \
    || { echo "source missing web/static/omt-mobile-icon.png (+ui/)" >&2; exit 1; }
[[ -f $root/crates/omtn-loader.html ]] || { echo "crates/omtn-loader.html template missing" >&2; exit 1; }

# Loader shells: regenerated from the tracked template, so placeholders and
# stale copies cannot survive; icons come from the source bundle.
rm -rf "$root/crates/omta-loader"
mkdir -p "$root/crates/omta-loader/ui"
for e in $entries; do
    cp "$root/crates/omtn-loader.html" "$root/crates/omta-loader/$e"
done
cp "$from/web/static/omt-mobile-icon.png" "$root/crates/omta-loader/omt-mobile-icon.png"
cp "$from/web/static/ui/omt-mobile-icon.png" "$root/crates/omta-loader/ui/omt-mobile-icon.png"

# Assembled pages: copy over (never delete) so unrelated local files in an
# existing web/static survive. A symlinked web/ (the integrate-view layout,
# web -> ../_work/web) is never written through: copying from the same _work
# would be cp onto itself, and copying from any other --from would land in
# the shared link target — detect and refuse that case.
link_target_static=""
if [[ -L $root/web ]]; then
    link_target_static="$(readlink -f "$root/web")/static"
elif [[ -L $root/web/static ]]; then
    link_target_static="$(readlink -f "$root/web/static")"
fi
from_static="$(readlink -f "$from/web/static")"
if [[ -n $link_target_static && $link_target_static != "$from_static" ]]; then
    echo "web is a symlink (target static: $link_target_static) — refusing to copy pages from $from through it." >&2
    echo "Rerun with --from <that directory>, or replace the symlink with a real directory first." >&2
    exit 1
fi
mkdir -p "$root/web/static/ui"
for e in $entries; do
    src="$from/web/static/$e"
    dst="$root/web/static/$e"
    if [[ -e $dst && $src -ef $dst ]]; then
        continue
    fi
    cp "$src" "$dst"
done

echo "prepared: crates/omta-loader (7 shells from template + 2 icons), web/static ($entries) from $from"
