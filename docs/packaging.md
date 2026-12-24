# Packaging from a single checkout

For local development, install the [build dependencies](build.md), then run `make check` and `cargo build --workspace --locked`. Debug builds do not require release credentials. `make test-packaging` exercises bundle contents, catalog validation, signing and publication planning with temporary data. It needs Python 3.11+, cryptography and OpenSSL 3.

## Create an independent update channel

Keep the signing key outside every checkout. Use the same public key when compiling clients and signing updates. A personal build will not trust updates signed by a different key. Configure an independent release host before distributing it.

```sh
key="$HOME/.config/oh-my-term/signing/personal"
bash scripts/release/gen-release-key.sh "$key"   # once
export OMT_ENV_NAME=personal OMT_ENV_ROLE=testing
export OMT_RELEASE_KEY_PATH="$key.key"
export OMT_RELEASE_PUBKEY_B64="$(cat "$key.pub.b64")"
make dist-omta validate-omta
```

The versioned archive, signed manifest and stable update manifest are written to `dist/`. A pre-release `WEB_ASSETS` version such as `X.Y.Z-rc.1` leaves the stable manifest unchanged. Keep that directory out of Git. Run `make build` to compile the host platform binaries and web UI. Release shells require an explicit OTA public key.

## Platform targets

| Target | Requirements and output |
| --- | --- |
| `make build-omtc build-omts` | Host Rust toolchain. The server is also copied to `bin/omts`. |
| `make dist-desktop` | Native desktop dependencies and an OTA public key. For portable Linux distributions use `dist-desktop-linux-amd64` with Docker. |
| `make dist-desktop-windows` | Windows GNU Rust target, MinGW and zip. |
| `make dist-desktop-macos-arm64` | Apple Silicon build host and local signing configuration. For the store see `scripts/release/build_macos_appstore.py --help`. |
| `make dist-ios-archive` | macOS, Xcode, XcodeGen and aarch64-apple-ios. Set `OMT_IOS_DEVELOPMENT_TEAM` for a signed build. |
| `make dist-mobile-dev` | Android SDK, NDK, JDK, Tauri CLI, aarch64-linux-android and a local Android debug keystore. Generates a separate dev package with timestamp version code. |
| `make dist-mobile` and `make dist-mobile-play` | Provide `OMT_ANDROID_KEYSTORE_PATH`, `OMT_ANDROID_KEY_ALIAS` and password files via `OMT_ANDROID_KEYSTORE_PASSWORD_FILE` and `OMT_ANDROID_KEY_PASSWORD_FILE`. Use a dedicated upload key for Play. |

## Maintainer release

Use a full clone with tags. Set the independent component versions in `crates/omt-common/src/version.rs`. Before the first project tag the initial commit anchors the web version check. Later releases use the latest `vX.Y.Z` tag. Bump WEB_ASSETS whenever the shipped web sources change.

`make dist-full` is a cross-platform release target. It needs all platform toolchains and local signing and build-host configuration. Review [core](../packaging/core.mk) and [native](../packaging/native.mk) for the exact inputs. Check the resulting catalog, signatures and deployment receipt with `make validate-deploy-prebuilt`. Review the upload plan with `python3 scripts/release/publish-github-release.py --dry-run`.

Only an authorized maintainer should run `make publish-github-release`. It requires a locally configured production registry, key-family validation and GitHub access to the four release repositories. Source pushes never publish binaries. Store credentials, production inventory, test devices and deployment automation remain local.
