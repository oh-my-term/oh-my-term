#!/usr/bin/env python3
"""Build and verify an Apple Silicon Mac App Store package on the signing Mac."""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import secrets
import shlex
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory

SECURITY = '/usr/bin/security'
TARGET = 'aarch64-apple-darwin'
G3_SHA256 = 'dcf21878c77f4198e4b4614f03d696d89c66c66008d4244e1b99161aac91601f'
BUNDLE_ID = 'com.ohmyterm.mobile'
DEFAULT_KEYS = Path.home() / '.config/oh-my-term/secrets/macos-app-store'
ASSEMBLED = tuple(f'web/static/{name}.html' for name in (
    'admin', 'index', 'native-confirm', 'native-ssh-creds', 'oauth-callback',
    'onboarding', 'profile-switcher', 'terminal', 'trusted-devices',
)) + ('web/static/omt-mobile-icon.png', 'web/static/ui/omt-mobile-icon.png')


def read(*command, **options):
    return subprocess.check_output([str(value) for value in command], **options)


def sha256(path):
    with path.open('rb') as stream:
        digest = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
        return digest.hexdigest()


def project_version(source, expected=None):
    version_source = source / 'crates/omt-common/src/version.rs'
    versions = re.findall(r'^pub const PROJECT: &str = "([0-9]+\.[0-9]+\.[0-9]+)";',
                          version_source.read_text(), re.MULTILINE)
    if len(versions) != 1:
        raise ValueError(f'Expected one three-part omtn PROJECT version in {version_source}')
    version = versions[0]
    if expected is not None and expected != version:
        raise ValueError(f'Mac App Store version {expected} must match omtn {version}')
    return version


def verify_assets(source, manifest):
    entries = {}
    for line in manifest.read_text().splitlines():
        digest, path = line.split(maxsplit=1)
        if path in entries or not re.fullmatch('[0-9a-f]{64}', digest):
            raise ValueError(f'Invalid entry in {manifest}')
        entries[path] = digest
    if set(entries) != set(ASSEMBLED):
        raise ValueError('The omta checksums must cover all nine pages and both icons')
    for filename, expected in entries.items():
        if sha256(source / filename) != expected:
            raise ValueError(f'Assembled asset changed: {filename}')


def payload_mode(path):
    mode = path.lstat().st_mode
    if stat.S_ISLNK(mode):
        return None
    if stat.S_ISDIR(mode):
        return 0o755
    if stat.S_ISREG(mode):
        return 0o755 if mode & 0o111 else 0o644
    raise ValueError(f'Unexpected file type in the app bundle: {path}')


def check_bundle_modes(app, *, normalize=False):
    # The enclosing build directory is private. productbuild assigns root
    # ownership, so everything copied into its payload must be user-readable.
    for path in (app, *app.rglob('*')):
        mode = payload_mode(path)
        if mode is None:
            continue
        if normalize:
            path.chmod(mode)
        elif stat.S_IMODE(path.lstat().st_mode) != mode:
            raise ValueError(f'The packaged file has unexpected Unix permissions: {path}')


def keychain_command(*arguments):
    # security -i reads the passphrase on stdin, rather than publishing it
    # in the process argument list. Never emit its raw output on failure.
    command = shlex.join(str(arg) for arg in arguments) + '\n'
    result = subprocess.run([SECURITY, '-q', '-i'], input=command.encode(),
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=30)
    if result.returncode or re.search(rb'(?:returned [1-9]|error|failed)', result.stdout, re.I):
        raise ValueError(f'security {arguments[0]} failed')


@contextmanager
def signing_identity(keys, output):
    # Tauri's codesign invocation searches the user keychains. Serialize
    # temporarily adding our keychain and remove it after signing.
    with (keys / '.signing.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        with TemporaryDirectory(prefix='signing-', dir=output) as folder:
            scratch = Path(folder)
            keychain = scratch / 'release.keychain-db'
            password = secrets.token_hex(24)
            try:
                keychain_command('create-keychain', '-p', password, keychain)
                subprocess.run([SECURITY, 'set-keychain-settings', '-lut', '7200', keychain], check=True)
                keychain_command('unlock-keychain', '-p', password, keychain)
                intermediate = scratch / 'G3.cer'
                subprocess.run([
                    '/usr/bin/curl', '--proto', '=https', '--fail', '--silent', '--show-error',
                    '--max-time', '20', '--output', intermediate,
                    'https://www.apple.com/certificateauthority/AppleWWDRCAG3.cer',
                ], check=True)
                if sha256(intermediate) != G3_SHA256:
                    raise ValueError('Apple WWDR G3 certificate has an unexpected fingerprint')
                subprocess.run([SECURITY, 'add-certificates', '-k', keychain, intermediate], check=True)
                for purpose, tool in (('application', 'codesign'), ('installer', 'productbuild')):
                    pem = scratch / f'{purpose}.pem'
                    pem.write_bytes(read('/usr/bin/openssl', 'x509', '-inform', 'DER',
                                         '-in', keys / f'{purpose}.cer', '-outform', 'PEM'))
                    pkcs12 = scratch / f'{purpose}.p12'
                    phrase_file = scratch / f'{purpose}.pass'
                    phrase = secrets.token_hex(24)
                    phrase_file.write_text(phrase + '\n')
                    subprocess.run([
                        '/usr/bin/openssl', 'pkcs12', '-export', '-inkey', keys / f'{purpose}.key',
                        '-in', pem, '-out', pkcs12, '-passout', 'file:' + str(phrase_file),
                        '-keypbe', 'PBE-SHA1-3DES', '-certpbe', 'PBE-SHA1-3DES', '-macalg', 'sha1',
                    ], check=True)
                    keychain_command('import', pkcs12, '-k', keychain, '-f', 'pkcs12',
                                     '-P', phrase, '-T', f'/usr/bin/{tool}')
                    pkcs12.unlink()
                    phrase_file.unlink()
                keychain_command('set-key-partition-list', '-S', 'apple-tool:,apple:', '-s',
                                 '-t', 'private', '-k', password, keychain)
                app_hash, installer_hash = [
                    hashlib.sha1((keys / f'{name}.cer').read_bytes(), usedforsecurity=False).hexdigest().upper()
                    for name in ('application', 'installer')
                ]
                search_list = shlex.split(read(SECURITY, 'list-keychains', '-d', 'user').decode())
                if str(keychain) not in search_list:
                    subprocess.run([SECURITY, 'list-keychains', '-d', 'user', '-s',
                                    keychain, *search_list], check=True)
                codesigning = read(SECURITY, 'find-identity', '-v', '-p', 'codesigning').decode()
                identity = re.search(rf'\b{app_hash}\b[ \t]+"([^"]+)"', codesigning)
                if not identity or installer_hash not in read(
                    SECURITY, 'find-identity', '-v', '-p', 'basic', keychain
                ).decode():
                    raise ValueError('Apple signing identities are unavailable')
                yield keychain, identity[1], installer_hash
            finally:
                if keychain.exists():
                    subprocess.run([SECURITY, 'delete-keychain', keychain], check=True, timeout=20)


def build(args):
    if platform.system() != 'Darwin' or platform.machine() != 'arm64':
        raise ValueError('Run this target on the Apple Silicon signing Mac')
    if not re.fullmatch(r'[0-9]+(?:\.[0-9]+){0,2}', args.build):
        raise ValueError('Provide a numeric App Store build number')
    source, output, keys = (path.resolve() for path in (args.source, args.out, args.keys))
    if read('git', 'status', '--porcelain', cwd=source).strip():
        raise ValueError('The product checkout has uncommitted changes')
    revision = read('git', 'rev-parse', 'HEAD', cwd=source).decode().strip()
    version = project_version(source, args.version)
    prep = source / 'scripts/prepare-macos-app-store.py'
    if not prep.is_file():
        raise ValueError('The product commit must contain Mac App Store support')
    if args.assets_sha256:
        if (args.assets_sha256.parent / 'revision.txt').read_text().strip() != revision:
            raise ValueError('The migrated omta checkout revision does not match the product source')
        verify_assets(source, args.assets_sha256)
    else:
        subprocess.run(['npm', '--prefix', 'web', 'ci'], cwd=source, check=True)
        subprocess.run(['make', 'assemble'], cwd=source, check=True)
    if read('git', 'status', '--porcelain', cwd=source).strip():
        raise ValueError('Assembly changed tracked product files')
    subprocess.run(['bash', 'scripts/prepare-local-assets.sh', '--from', source], cwd=source, check=True)
    output.mkdir(mode=0o700)
    (output / 'omta.sha256').write_text(''.join(f'{sha256(source / path)}  {path}\n' for path in ASSEMBLED))
    version_args = ('--store-version', version, '--build-number', args.build)
    app = output / 'target' / TARGET / 'release/bundle/macos/Oh My Term.app'
    pkg = output / f'Oh-My-Term-Mac-App-Store-{version}-{args.build}.pkg'
    with signing_identity(keys, output) as (keychain, application_identity, installer_identity):
        config = read(sys.executable, prep, keys / 'oh-my-term.provisionprofile',
                      output / 'config', *version_args, '--signing-identity',
                      application_identity, cwd=source).decode().strip()
        env = {key: value for key, value in os.environ.items()
               if key not in ('APPLE_CERTIFICATE', 'APPLE_CERTIFICATE_PASSWORD', 'APPLE_ID',
                              'APPLE_PASSWORD', 'APPLE_TEAM_ID', 'APPLE_API_ISSUER',
                              'APPLE_API_KEY', 'APPLE_API_KEY_PATH', 'TAURI_CONFIG')}
        env.update(APPLE_SIGNING_IDENTITY=application_identity, CARGO_TARGET_DIR=str(output / 'target'))
        # macOS 27/Xcode 27 rejects stripped host proc-macro dylibs with
        # older Rust. Leave host build artifacts intact; the target is still stripped.
        env.setdefault('CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_STRIP', 'none')
        subprocess.run([
            'cargo', 'tauri', 'build', '--ci', '--config', config,
            '--target', TARGET, '--features', 'app-store', '--bundles', 'app',
            '--', '--no-default-features', '--locked',
        ], cwd=source / 'crates/omtn-desktop', env=env, check=True)
        check_bundle_modes(app, normalize=True)
        subprocess.run([sys.executable, prep, '--verify-app', app, *version_args], cwd=source, check=True)
        subprocess.run([
            '/usr/bin/productbuild', '--sign', installer_identity, '--keychain', keychain,
            '--component', app, '/Applications', pkg,
        ], check=True)
        signature = read('/usr/sbin/pkgutil', '--check-signature', pkg).decode()
        leaf = re.search(r'SHA256 Fingerprint:\s+((?:[0-9A-F]{2}\s*){32})', signature)
        if not leaf or ''.join(leaf[1].split()).lower() != sha256(keys / 'installer.cer'):
            raise ValueError('The installer certificate does not match the signed package')
        (output / 'pkg-signature.txt').write_text(signature)
        with TemporaryDirectory(prefix='expanded-', dir=output) as folder:
            expanded = Path(folder) / 'payload'
            subprocess.run(['/usr/sbin/pkgutil', '--expand-full', pkg, expanded], check=True)
            payloads = list(expanded.glob('*/Payload/Oh My Term.app'))
            if len(payloads) != 1:
                raise ValueError('Expected exactly one Oh My Term.app in the installer payload')
            check_bundle_modes(payloads[0])
            subprocess.run([sys.executable, prep, '--verify-expanded-pkg', expanded, *version_args],
                           cwd=source, check=True)
    receipt = {
        'sourceRevision': revision, 'marketingVersion': version, 'buildNumber': args.build,
        'bundleId': BUNDLE_ID, 'arch': TARGET, 'sha256': sha256(pkg), 'package': pkg.name,
    }
    with (output / 'build-receipt.json').open('x') as stream:
        json.dump(receipt, stream, indent=2)
        stream.write('\n')
    print(pkg)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', type=Path, required=True, help='Clean product Git worktree')
    parser.add_argument('--out', type=Path, required=True, help='New directory for the signed build and receipt')
    parser.add_argument('--version', default=os.environ.get('OMT_MAC_STORE_VERSION'),
                        help='Optional assertion of the omtn PROJECT version')
    parser.add_argument('--build', required=True)
    parser.add_argument('--keys', type=Path, default=DEFAULT_KEYS)
    parser.add_argument('--assets-sha256', type=Path, default=os.environ.get('OMT_MAC_STORE_ASSETS_SHA256') or None,
                        help='Verified omta manifest plus sibling revision.txt from the same source commit')
    try:
        os.umask(0o077)
        build(parser.parse_args())
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        parser.exit(1, f'{error}\n')


if __name__ == '__main__':
    main()
