#!/usr/bin/env python3
"""Validate dist/metainfo.json before deploy.

Checks:
  1. File exists and is valid JSON
  2. Has a non-null 'signature' field (inline Ed25519)
  3. All referenced binary and manifest files exist in dist/
  4. All expected platforms are present
  5. If OMT_RELEASE_PUBKEY_B64 is set, verifies the signature

Usage: validate-metainfo.py [--dist-dir DIR]
Exit 0 on success, 1 on validation failure.
"""
import json
import os
import sys

EXPECTED_PLATFORMS = {
    'linux/amd64',
    'linux/arm64',
    'linux/armv7',
    'windows/amd64',
    'windows/arm64',
    'macos/arm64',
}

class ValidationError(Exception):
    pass


def validate(dist_dir, pubkey_b64='', allow_missing_omtn=False):
    metainfo_path = os.path.join(dist_dir, 'metainfo.json')
    if not os.path.isfile(metainfo_path):
        raise ValidationError(f'{metainfo_path} does not exist')

    with open(metainfo_path, 'r', encoding='utf-8') as f:
        try:
            meta = json.load(f)
        except json.JSONDecodeError as e:
            raise ValidationError(f'metainfo.json is not valid JSON: {e}')

    sig = meta.get('signature')
    if not sig:
        raise ValidationError('metainfo.json has no signature (or signature is null/empty)')

    binaries = meta.get('binaries', {})
    if not binaries:
        raise ValidationError('metainfo.json has no binaries')

    missing_files = []
    for name, entry in binaries.items():
        if not os.path.isfile(os.path.join(dist_dir, name)):
            missing_files.append(name)
        manifest = entry.get('manifest', '')
        if manifest and not os.path.isfile(os.path.join(dist_dir, manifest)):
            missing_files.append(manifest)

    if missing_files:
        raise ValidationError(f'referenced files missing from dist/: {", ".join(missing_files)}')

    bare_platforms = set()
    launcher_entries = set()
    gz_platforms = set()
    for name, entry in binaries.items():
        platform = entry.get('platform', '')
        if name.startswith('omtc-launcher-'):
            launcher_entries.add(name)
        elif name.startswith('omtc-'):
            # Bare and .gz names are tracked SEPARATELY: since drop-bare
            # (docs/plans/drop-bare-omtc.md) the runtime channel is .gz-only
            # — a bare omtc entry would mean a bare+gz relapse or a stale
            # dist/ tree, and old consumers that filter .gz out would pick
            # it and strand the gz channel.
            if name.endswith('.gz'):
                gz_platforms.add(platform)
            else:
                bare_platforms.add(platform)

    # The compressed upgrade channel + all installers consume the .gz
    # entries; runtime coverage is defined by them.
    missing_runtime_platforms = EXPECTED_PLATFORMS - gz_platforms
    if missing_runtime_platforms:
        raise ValidationError(
            'missing omtc .gz platforms in metainfo.json: '
            f'{", ".join(sorted(missing_runtime_platforms))}'
        )

    # No bare omtc entries may be published anymore (drop-bare): the fleet
    # is gz-capable and every consumer decompresses after verification.
    if bare_platforms:
        raise ValidationError(
            'bare omtc binaries are no longer published (drop-bare); '
            f'remove them from dist/ and metainfo.json for platforms: '
            f'{", ".join(sorted(bare_platforms))}'
        )

    # The standalone launcher binary was retired (gitea#29 — the slot
    # bootstrap lives inside omtc), so a launcher entry of ANY shape means
    # a stale dist/ tree or a stale catalog builder: refuse it.
    if launcher_entries:
        raise ValidationError(
            'omtc-launcher entries are retired (gitea#29); remove them '
            f'from dist/ and metainfo.json: {", ".join(sorted(launcher_entries))}'
        )

    missing_generated_at = [
        name for name, entry in binaries.items()
        if not isinstance(entry.get('generated_at'), str) or not entry.get('generated_at', '').strip()
    ]
    if missing_generated_at:
        raise ValidationError(
            'binary entries missing generated_at in metainfo.json: '
            f'{", ".join(sorted(missing_generated_at))}'
        )

    # omtn app binaries are all-or-none: `make dist-full` publishes all
    # three, `make dist-server` (server-only release) publishes none. A
    # partial set means a platform build died midway — always an error.
    # A server-only catalog is valid but must be validated explicitly with
    # --allow-missing-omtn so it is never confused with a broken full one.
    project_version = meta.get('project_version', '')
    omtn_entries = {
        f'omtn-desktop-windows-amd64-v{project_version}.zip',
        f'omtn-desktop-macos-arm64-v{project_version}.app.tar.gz',
        f'omtn-android-v{project_version}.apk',
        f'omtn-ios-v{project_version}.ipa',
    }
    present_omtn = sorted(omtn_entries & set(binaries))
    missing_omtn = sorted(omtn_entries - set(binaries))
    if present_omtn and missing_omtn:
        raise ValidationError(
            'omtn app binaries partially present in metainfo.json — '
            f'present: {", ".join(present_omtn)}; missing: {", ".join(missing_omtn)}. '
            'A release carries all omtn entries or none.'
        )
    if missing_omtn:
        if not allow_missing_omtn:
            raise ValidationError(
                'metainfo.json carries no omtn app binaries. For a server-only '
                'release built by `make dist-server` validate with '
                '--allow-missing-omtn; otherwise rebuild the full release '
                '(make dist-full).'
            )
        print(
            'validate-metainfo: server-only release: metainfo carries no omtn '
            'entries (downloads hidden on omtd landing)',
            file=sys.stderr,
        )

    if pubkey_b64:
        import base64
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
        pubkey_bytes = base64.b64decode(pubkey_b64, validate=True)
        if len(pubkey_bytes) != 32:
            raise ValidationError(f'OMT_RELEASE_PUBKEY_B64 decodes to {len(pubkey_bytes)} bytes, expected 32')
        pubkey = Ed25519PublicKey.from_public_bytes(pubkey_bytes)
        sig_bytes = base64.b64decode(sig, validate=True)
        body = dict(meta)
        body.pop('signature', None)
        canonical = json.dumps(body, separators=(',', ':'), sort_keys=True, ensure_ascii=False).encode('utf-8')
        pubkey.verify(sig_bytes, canonical)

    return meta, gz_platforms


def main():
    dist_dir = os.path.join(os.path.dirname(__file__), '..', '..', 'dist')
    args = sys.argv[1:]
    if '--dist-dir' in args:
        idx = args.index('--dist-dir')
        dist_dir = args[idx + 1]
    allow_missing_omtn = '--allow-missing-omtn' in args

    pubkey_b64 = os.environ.get('OMT_RELEASE_PUBKEY_B64', '')
    try:
        meta, _runtime_platforms = validate(dist_dir, pubkey_b64, allow_missing_omtn)
    except ValidationError as e:
        print(f'FAIL: {e}', file=sys.stderr)
        sys.exit(1)

    binaries = meta.get('binaries', {})
    server_only = not any(name.startswith('omtn-') for name in binaries)
    if pubkey_b64:
        print('validate-metainfo: signature verified against OMT_RELEASE_PUBKEY_B64')
    else:
        print('validate-metainfo: OMT_RELEASE_PUBKEY_B64 not set; skipping signature verification')
    app_clause = 'server-only (no omtn entries)' if server_only else 'app entries present'
    print(
        f'validate-metainfo: OK — {len(binaries)} binaries, '
        f'runtime platform coverage validated, {app_clause}, signature present'
    )


if __name__ == '__main__':
    main()
