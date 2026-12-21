#!/usr/bin/env python3
"""Tests for validate-metainfo.py."""
import json
import os
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(__file__))
import importlib
_mod = importlib.import_module('validate-metainfo')
validate = _mod.validate
ValidationError = _mod.ValidationError

GOOD_META = {
    'schema_version': 2,
    'project_version': '1.0.0',
    'client_version': '1.0.0',
    'generated_at': '2026-01-01T00:00:00Z',
    'git_commit': '0123456789abcdef0123456789abcdef01234567',
    'signature': 'dGVzdHNpZ25hdHVyZQ==',
    'ui': {'entry': {'terminal': 'terminal.html'}},
    'binaries': {
        # gz-only since drop-bare: omtc publishes .gz entries only. The
        # standalone launcher binary is retired (gitea#29) — the catalog
        # never carries launcher entries anymore.
        'omtc-linux-amd64-v1.0.0.gz': {'platform': 'linux/amd64', 'sha256': 'abc', 'size': 60, 'manifest': 'omtc-linux-amd64-v1.0.0.gz.manifest.json', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtc-linux-arm64-v1.0.0.gz': {'platform': 'linux/arm64', 'sha256': 'abc', 'size': 60, 'manifest': 'omtc-linux-arm64-v1.0.0.gz.manifest.json', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtc-linux-armv7-v1.0.0.gz': {'platform': 'linux/armv7', 'sha256': 'abc', 'size': 60, 'manifest': 'omtc-linux-armv7-v1.0.0.gz.manifest.json', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtc-windows-amd64-v1.0.0.exe.gz': {'platform': 'windows/amd64', 'sha256': 'abc', 'size': 60, 'manifest': 'omtc-windows-amd64-v1.0.0.exe.gz.manifest.json', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtc-windows-arm64-v1.0.0.exe.gz': {'platform': 'windows/arm64', 'sha256': 'abc', 'size': 60, 'manifest': 'omtc-windows-arm64-v1.0.0.exe.gz.manifest.json', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtc-darwin-arm64-v1.0.0.gz': {'platform': 'macos/arm64', 'sha256': 'abc', 'size': 60, 'manifest': 'omtc-darwin-arm64-v1.0.0.gz.manifest.json', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtn-desktop-windows-amd64-v1.0.0.zip': {'platform': 'windows/amd64', 'sha256': 'abc', 'size': 80, 'manifest': '', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtn-desktop-macos-arm64-v1.0.0.app.tar.gz': {'platform': 'macos/arm64', 'sha256': 'abc', 'size': 81, 'manifest': '', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtn-android-v1.0.0.apk': {'platform': 'android/arm64', 'sha256': 'abc', 'size': 82, 'manifest': '', 'generated_at': '2026-01-01T00:00:00Z'},
        'omtn-ios-v1.0.0.ipa': {'platform': 'ios/arm64', 'sha256': 'abc', 'size': 83, 'manifest': '', 'generated_at': '2026-01-01T00:00:00Z'},
    },
}


def write_metainfo(dist_dir, meta):
    with open(os.path.join(dist_dir, 'metainfo.json'), 'w') as f:
        json.dump(meta, f, separators=(',', ':'), sort_keys=True)


def create_files(dist_dir, meta):
    for name, entry in meta.get('binaries', {}).items():
        open(os.path.join(dist_dir, name), 'w').close()
        manifest = entry.get('manifest', '')
        if manifest:
            open(os.path.join(dist_dir, manifest), 'w').close()


def test_valid_metainfo_passes():
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, GOOD_META)
        create_files(tmp, GOOD_META)
        meta, platforms = validate(tmp)
        assert len(platforms) == 6, f'expected 6 platforms, got {len(platforms)}'
    print('  PASS: test_valid_metainfo_passes')


def test_cli_success_message_mentions_runtime_coverage():
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, GOOD_META)
        create_files(tmp, GOOD_META)
        out = subprocess.run(
            [sys.executable, os.path.join(os.path.dirname(__file__), 'validate-metainfo.py'), '--dist-dir', tmp],
            check=True,
            capture_output=True,
            text=True,
        )
        stdout = out.stdout
        assert 'runtime platform coverage validated' in stdout, stdout
        # launcher retired (gitea#29): the success message must not claim
        # launcher coverage anymore.
        assert 'launcher' not in stdout, stdout
        assert 'app entries present' in stdout, stdout
        assert '4 platforms' not in stdout, stdout  # stale count text
    print('  PASS: test_cli_success_message_mentions_runtime_coverage')


def test_missing_file_fails():
    with tempfile.TemporaryDirectory() as tmp:
        # Don't create the metainfo file
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'does not exist' in str(e)
    print('  PASS: test_missing_file_fails')


def test_no_signature_fails():
    meta = dict(GOOD_META)
    del meta['signature']
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, GOOD_META)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'no signature' in str(e)
    print('  PASS: test_no_signature_fails')


def test_null_signature_fails():
    meta = dict(GOOD_META)
    meta['signature'] = None
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, GOOD_META)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'no signature' in str(e)
    print('  PASS: test_null_signature_fails')


def test_missing_binary_fails():
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, GOOD_META)
        # Create only some files, skip one binary
        for name, entry in list(GOOD_META['binaries'].items())[1:]:
            open(os.path.join(tmp, name), 'w').close()
            manifest = entry.get('manifest', '')
            if manifest:
                open(os.path.join(tmp, manifest), 'w').close()
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'missing from dist' in str(e)
    print('  PASS: test_missing_binary_fails')


def test_missing_platform_fails():
    meta = dict(GOOD_META)
    meta['binaries'] = {k: v for k, v in meta['binaries'].items()
                        if v.get('platform') != 'macos/arm64'}
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'macos/arm64' in str(e)
    print('  PASS: test_missing_platform_fails')


def test_missing_gz_artifact_fails():
    meta = dict(GOOD_META)
    # Drop the linux/amd64 .gz entry: the runtime channel (upgrade +
    # installers, all gz-only since drop-bare) loses that platform.
    meta['binaries'] = {
        k: v for k, v in meta['binaries'].items()
        if not k.endswith('.gz') or v.get('platform') != 'linux/amd64'
    }
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert '.gz platforms' in str(e)
            assert 'linux/amd64' in str(e)
    print('  PASS: test_missing_gz_artifact_fails')


def test_bare_omtc_entry_fails():
    meta = dict(GOOD_META)
    meta['binaries'] = dict(meta['binaries'])  # dict(GOOD_META) shares the inner dict
    # drop-bare relapse guard: a bare omtc entry in the catalog means a
    # bare+gz regression or a stale dist/ tree; nothing consumes it anymore.
    meta['binaries']['omtc-linux-amd64-v1.0.0'] = {
        'platform': 'linux/amd64', 'sha256': 'abc', 'size': 100,
        'manifest': 'omtc-linux-amd64-v1.0.0.manifest.json',
        'generated_at': '2026-01-01T00:00:00Z',
    }
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'bare omtc binaries are no longer published' in str(e)
            assert 'linux/amd64' in str(e)
    print('  PASS: test_bare_omtc_entry_fails')


def test_launcher_entries_are_refused():
    # gitea#29 retired the standalone launcher binary: an omtc-launcher-*
    # entry of ANY shape means a stale dist/ tree or a stale catalog
    # builder — validation must refuse it instead of blessing the platform
    # coverage it used to provide.
    meta = dict(GOOD_META)
    meta['binaries'] = dict(meta['binaries'])
    meta['binaries']['omtc-launcher-linux-amd64-v1.0.0.gz'] = {
        'platform': 'linux/amd64', 'sha256': 'abc', 'size': 50,
        'manifest': 'omtc-launcher-linux-amd64-v1.0.0.gz.manifest.json',
        'generated_at': '2026-01-01T00:00:00Z',
    }
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'retired' in str(e)
            assert 'omtc-launcher-linux-amd64-v1.0.0.gz' in str(e)
    print('  PASS: test_launcher_entries_are_refused')


def test_missing_app_binary_fails():
    meta = dict(GOOD_META)
    meta['binaries'] = {
        k: v for k, v in meta['binaries'].items()
        if k != 'omtn-desktop-macos-arm64-v1.0.0.app.tar.gz'
    }
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'partially present' in str(e)
            assert 'omtn-desktop-macos-arm64-v1.0.0.app.tar.gz' in str(e)
    print('  PASS: test_missing_app_binary_fails')


def test_missing_android_app_binary_fails():
    meta = dict(GOOD_META)
    meta['binaries'] = {
        k: v for k, v in meta['binaries'].items()
        if k != 'omtn-android-v1.0.0.apk'
    }
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'partially present' in str(e)
            assert 'omtn-android-v1.0.0.apk' in str(e)
    print('  PASS: test_missing_android_app_binary_fails')


def test_no_binaries_fails():
    meta = dict(GOOD_META)
    meta['binaries'] = {}
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'no binaries' in str(e)
    print('  PASS: test_no_binaries_fails')


SERVER_ONLY_BINARIES = {
    k: v for k, v in GOOD_META['binaries'].items() if not k.startswith('omtn-')
}


def test_server_only_passes_with_flag():
    meta = dict(GOOD_META)
    meta['binaries'] = dict(SERVER_ONLY_BINARIES)
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        meta_out, platforms = validate(tmp, allow_missing_omtn=True)
        assert not any(k.startswith('omtn-') for k in meta_out['binaries'])
        assert len(platforms) == 6
    print('  PASS: test_server_only_passes_with_flag')


def test_server_only_fails_without_flag():
    meta = dict(GOOD_META)
    meta['binaries'] = dict(SERVER_ONLY_BINARIES)
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        try:
            validate(tmp)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'no omtn app binaries' in str(e)
            assert 'dist-server' in str(e)
            assert '--allow-missing-omtn' in str(e)
    print('  PASS: test_server_only_fails_without_flag')


def test_partial_omtn_fails_even_with_flag():
    # All-or-none: a lone omtn entry means a platform build died midway.
    # --allow-missing-omtn must NOT rescue this state.
    meta = dict(GOOD_META)
    meta['binaries'] = dict(SERVER_ONLY_BINARIES)
    meta['binaries']['omtn-android-v1.0.0.apk'] = GOOD_META['binaries']['omtn-android-v1.0.0.apk']
    with tempfile.TemporaryDirectory() as tmp:
        write_metainfo(tmp, meta)
        create_files(tmp, meta)
        try:
            validate(tmp, allow_missing_omtn=True)
            assert False, 'should have raised'
        except ValidationError as e:
            assert 'partially present' in str(e)
    print('  PASS: test_partial_omtn_fails_even_with_flag')


if __name__ == '__main__':
    print('test_validate_metainfo:')
    test_valid_metainfo_passes()
    test_cli_success_message_mentions_runtime_coverage()
    test_missing_file_fails()
    test_no_signature_fails()
    test_null_signature_fails()
    test_missing_binary_fails()
    test_missing_platform_fails()
    test_missing_gz_artifact_fails()
    test_bare_omtc_entry_fails()
    test_launcher_entries_are_refused()
    test_missing_app_binary_fails()
    test_missing_android_app_binary_fails()
    test_no_binaries_fails()
    test_server_only_passes_with_flag()
    test_server_only_fails_without_flag()
    test_partial_omtn_fails_even_with_flag()
    print('test_validate_metainfo: all tests passed')
