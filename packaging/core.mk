.PHONY: dist-assets dist dist-darwin-arm64 dist-omtc-gz dist-omta dist-darwin-arm64-unsigned sign-release sign-omta sign-release-darwin-arm64 sign-metainfo validate-metainfo validate-omta
TARGET_DIR = $(shell $(CARGO) metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')

OMT_ALLOW_DEV_RELEASE_KEY ?= 0
OMT_DEV_RELEASE_KEY_PATH := $(HOME)/.config/oh-my-term/secrets/dev-release.key
OMT_RELEASE_KEY_PATH   ?=
OMT_RELEASE_PUBKEY_B64 ?=
export OMTA_RELEASE_PUBKEY_B64 ?= $(OMT_RELEASE_PUBKEY_B64)

override OMT_PUBLIC_OMTC_HOST = https://github.com/oh-my-term/release-omtc/releases/latest/download
OMT_RELEASE_HOST ?= $(OMT_PUBLIC_OMTC_HOST)
override OMTA_RELEASE_HOST = https://github.com/oh-my-term/release-omta/releases/latest/download
OMTA_NEXT_PUBKEY_B64 ?= $(OMT_RELEASE_PUBKEY_B64)

VERSION := $(shell sed -n 's/^pub const CLIENT: &str = "\([^"]*\)".*/\1/p' crates/omt-common/src/version.rs)
PROJECT_VERSION := $(shell sed -n 's/^pub const PROJECT: &str = "\([^"]*\)".*/\1/p' crates/omt-common/src/version.rs)
_RAW_WEB_ASSETS_VERSION := $(shell sed -n 's/^pub const WEB_ASSETS: &str = "\([^"]*\)".*/\1/p' crates/omt-common/src/version.rs)
# When building a prerelease omtn binary via `make PROJECT_VERSION=X.Y.Z-beta.N ...`
# without an explicit `WEB_ASSETS_VERSION`, inherit the prerelease version so
# both the assembled HTML (`__OMT_WEB_ASSETS_VERSION__`) and Rust
# `OMT_WEB_ASSETS_VERSION` report the beta instead of falling back to the old
# release baseline constant. Normal dev/release builds keep `version.rs` intact.
WEB_ASSETS_VERSION := $(if $(findstring -,$(PROJECT_VERSION)),$(PROJECT_VERSION),$(_RAW_WEB_ASSETS_VERSION))
OMTN_CONTRACT := $(shell sed -n 's/^pub const OMTN_CONTRACT: u32 = \([0-9][0-9]*\);.*/\1/p' crates/omt-common/src/version.rs)

dist-assets: assemble
	@mkdir -p dist
	@cp web/static/oauth-callback.html dist/oauth-callback.html
	@cp crates/omtn-android/gen/android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png dist/omt-mobile-icon.png
dist: build-omts dist-assets
	@echo "dist: building release artifacts for VERSION=$(VERSION)"
	mkdir -p dist
	# Build and inline-sign the independent omta update channel (assemble already ran in build).
	$(MAKE) -o assemble dist-omta
	# Build client for x86_64 (static musl — portable across glibc versions)
	@eval "$$(bash scripts/release/musl_toolchain_env.sh x86_64)" && \
		$(CARGO) build --locked --release -p omtc --target x86_64-unknown-linux-musl
	cp $(TARGET_DIR)/x86_64-unknown-linux-musl/release/omtc dist/omtc-linux-amd64-v$(VERSION)
	# Cross-compile client for aarch64 (static musl — works on glibc, Termux/Android, Alpine).
	# omtc pulls omt-p2p → str0m rust-crypto → aws-lc-sys (#208): its C code must
	# build against MUSL headers. A gnu cross-gcc drags glibc headers in
	# (_FORTIFY_SOURCE → __fprintf_chk, C23 redirects → __isoc23_*), which musl's
	# libc.a cannot satisfy at link time. musl_toolchain_env.sh resolves the
	# Bootlin toolchain (unique glob or explicit AARCH64_MUSL_TC).
	@eval "$$(bash scripts/release/musl_toolchain_env.sh aarch64)" && \
		$(CARGO) build --locked --release -p omtc --target aarch64-unknown-linux-musl
	cp $(TARGET_DIR)/aarch64-unknown-linux-musl/release/omtc dist/omtc-linux-arm64-v$(VERSION)
	# Cross-compile client for armv7 (32-bit ARM, hard-float — old routers /
	# boards / 32-bit Termux). Real musl toolchain required for the same
	# glibc-headers reason as aarch64 (aws-lc-sys C code must link musl).
	@eval "$$(bash scripts/release/musl_toolchain_env.sh armv7)" && \
		$(CARGO) build --locked --release -p omtc --target armv7-unknown-linux-musleabihf
	cp $(TARGET_DIR)/armv7-unknown-linux-musleabihf/release/omtc dist/omtc-linux-armv7-v$(VERSION)
	# Cross-compile client for Windows x86_64
	$(CARGO) build --locked --release -p omtc --target x86_64-pc-windows-gnu
	cp $(TARGET_DIR)/x86_64-pc-windows-gnu/release/omtc.exe dist/omtc-windows-amd64-v$(VERSION).exe
	# Cross-compile client for Windows arm64 (llvm-mingw gnullvm — rust has
	# no aarch64-pc-windows-gnu and the msvc target needs the Windows SDK).
	# Toolchain: OMT_LLVM_MINGW_HOME (default ~/toolchains/llvm-mingw, see
	# docs/guides/build-env-checklist.md § 交叉工具链包).
	@test -x "$(OMT_LLVM_MINGW_HOME)/bin/aarch64-w64-mingw32-clang" \
		|| { echo "ERROR: llvm-mingw not found at $(OMT_LLVM_MINGW_HOME)/bin — required for omtc-windows-arm64 (see docs/guides/build-env-checklist.md)"; exit 1; }
	@rustup target list --installed aarch64-pc-windows-gnullvm >/dev/null 2>&1 \
		|| rustup target add aarch64-pc-windows-gnullvm
	PATH="$(OMT_LLVM_MINGW_HOME)/bin:$$PATH" \
		CC_aarch64_pc_windows_gnullvm=aarch64-w64-mingw32-clang \
		CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER=aarch64-w64-mingw32-clang \
		$(CARGO) build --locked --release -p omtc --target aarch64-pc-windows-gnullvm
	cp $(TARGET_DIR)/aarch64-pc-windows-gnullvm/release/omtc.exe dist/omtc-windows-arm64-v$(VERSION).exe
	# Gzip twins for the compressed upgrade channel (must exist before
	# sign-release signs them and sign-metainfo hashes them).
	$(MAKE) dist-omtc-gz
	# Sign per-binary release manifests + render versioned install.sh.
	$(MAKE) sign-release
	# Generate + sign dist/metainfo.json (operator-controlled upgrade channel).
	# Must run AFTER sign-release so the per-binary manifests it references
	# exist on disk and `build-metainfo.py` can hash the versioned binaries.
	$(MAKE) sign-metainfo

dist-darwin-arm64: dist-darwin-arm64-unsigned
	$(MAKE) sign-release-darwin-arm64

dist-omtc-gz:
	@for BIN in omtc-linux-amd64-v$(VERSION) \
	            omtc-linux-arm64-v$(VERSION) \
	            omtc-linux-armv7-v$(VERSION) \
	            omtc-windows-amd64-v$(VERSION).exe \
	            omtc-windows-arm64-v$(VERSION).exe \
	            omtc-darwin-arm64-v$(VERSION); do \
		if [ ! -f "dist/$$BIN" ]; then \
			if [ -f "dist/$$BIN.gz" ]; then \
				rm -f "dist/$$BIN.manifest.json" \
					|| { echo "dist-omtc-gz: failed to remove stale bare manifest dist/$$BIN.manifest.json"; exit 1; }; \
			else \
				echo "dist-omtc-gz: skip dist/$$BIN (not built in this run)"; \
			fi; \
			continue; \
		fi; \
		gzip -9 -n -c "dist/$$BIN" > "dist/$$BIN.gz.tmp" \
			|| { rm -f "dist/$$BIN.gz.tmp"; echo "dist-omtc-gz: gzip failed for dist/$$BIN — bare input kept"; exit 1; }; \
		mv -f "dist/$$BIN.gz.tmp" "dist/$$BIN.gz" \
			|| { rm -f "dist/$$BIN.gz.tmp"; echo "dist-omtc-gz: rename failed for dist/$$BIN — bare input kept"; exit 1; }; \
		rm -f "dist/$$BIN" "dist/$$BIN.manifest.json" \
			|| { echo "dist-omtc-gz: failed to clean bare artifacts for dist/$$BIN"; exit 1; }; \
	done

dist-omta: assemble
	mkdir -p dist
	python3 scripts/release/build-omta-bundle.py \
		--source web/static \
		--output dist/omta-v$(WEB_ASSETS_VERSION).tar.gz
	$(MAKE) sign-omta

dist-darwin-arm64-unsigned:
	@echo "dist-darwin-arm64-unsigned: building macOS arm64 release artifacts for VERSION=$(VERSION)"
	mkdir -p dist
	$(CARGO) build --locked --release -p omtc --target aarch64-apple-darwin
	cp $(TARGET_DIR)/aarch64-apple-darwin/release/omtc dist/omtc-darwin-arm64-v$(VERSION)

define check_release_signing_key
@test -n "$(OMT_ENV_NAME)" \
	|| { echo "ERROR: OMT_ENV_NAME is unset — release signing requires an explicit env load. Run: eval \"\$$(scripts/load-env.sh <env>)\""; exit 1; }
@test -n "$(OMT_RELEASE_KEY_PATH)" \
	|| { echo "ERROR: OMT_RELEASE_KEY_PATH is required (env '$(OMT_ENV_NAME)' did not export it; check secrets file)"; exit 1; }
@test -f "$(OMT_RELEASE_KEY_PATH)" \
	|| { echo "ERROR: OMT_RELEASE_KEY_PATH=$(OMT_RELEASE_KEY_PATH) does not exist"; exit 1; }
@KEY_REAL=$$(cd "$$(dirname "$(OMT_RELEASE_KEY_PATH)")" && pwd)/$$(basename "$(OMT_RELEASE_KEY_PATH)"); \
	DEV_REAL=$$(cd "$$(dirname "$(OMT_DEV_RELEASE_KEY_PATH)")" && pwd)/$$(basename "$(OMT_DEV_RELEASE_KEY_PATH)"); \
	if [ "$$KEY_REAL" = "$$DEV_REAL" ]; then \
		if [ "$(OMT_ENV_ROLE)" = "production" ]; then \
			echo "ERROR: env '$(OMT_ENV_NAME)' has role=production but OMT_RELEASE_KEY_PATH points at the shared dev release key — refusing to sign a production release with the dev key"; \
			exit 1; \
		fi; \
		if [ "$(OMT_ALLOW_DEV_RELEASE_KEY)" != "1" ]; then \
			echo "ERROR: refused dev release key without OMT_ALLOW_DEV_RELEASE_KEY=1"; \
			exit 1; \
		fi; \
	fi
endef

sign-release:
	$(check_release_signing_key)
	@PUBKEY_LEN=$$(printf '%s' '$(OMT_RELEASE_PUBKEY_B64)' | wc -c | awk '{print $$1}'); \
		if [ "$$PUBKEY_LEN" != "44" ]; then \
			KEY_REAL=$$(cd "$$(dirname "$(OMT_RELEASE_KEY_PATH)")" && pwd)/$$(basename "$(OMT_RELEASE_KEY_PATH)"); \
			DEV_REAL=$$(cd "$$(dirname "$(OMT_DEV_RELEASE_KEY_PATH)")" && pwd)/$$(basename "$(OMT_DEV_RELEASE_KEY_PATH)"); \
			echo "ERROR: OMT_RELEASE_PUBKEY_B64 must be 44-char base64 (got $$PUBKEY_LEN chars)"; \
			if [ "$(OMT_ENV_ROLE)" = "testing" ] && [ "$$KEY_REAL" = "$$DEV_REAL" ]; then \
				echo "Hint: testing envs that sign with the shared dev key (~/.config/oh-my-term/secrets/dev-release.key) must also export OMT_RELEASE_PUBKEY_B64 from dev-release.pub.b64 and set OMT_ALLOW_DEV_RELEASE_KEY=1."; \
			fi; \
			exit 1; \
		fi
	@echo "sign-release: VERSION=$(VERSION) RELEASE_HOST=$(OMT_PUBLIC_OMTC_HOST)"
	@python3 -c 'import base64,sys; sys.stdout.buffer.write(base64.b64decode(sys.argv[1], validate=True))' '$(OMT_RELEASE_PUBKEY_B64)' > dist/.next-pubkey-raw.bin
	@PUBKEY_RAW_LEN=$$(wc -c < dist/.next-pubkey-raw.bin | awk '{print $$1}'); \
		test "$$PUBKEY_RAW_LEN" = "32" \
		|| { echo "ERROR: decoded pubkey is not 32 bytes"; rm -f dist/.next-pubkey-raw.bin; exit 1; }
	@for BIN in omtc-linux-amd64-v$(VERSION).gz \
	            omtc-linux-arm64-v$(VERSION).gz \
	            omtc-linux-armv7-v$(VERSION).gz \
	            omtc-windows-amd64-v$(VERSION).exe.gz \
	            omtc-windows-arm64-v$(VERSION).exe.gz; do \
		test -f "dist/$$BIN" || { echo "ERROR: dist/$$BIN missing"; exit 1; }; \
		python3 scripts/release/build-manifest.py \
			--binary dist/$$BIN \
			--version $(VERSION) \
			--next-pubkey-path dist/.next-pubkey-raw.bin \
			--output dist/$$BIN.manifest.json; \
		scripts/release/sign-manifest.sh \
			"$(OMT_RELEASE_KEY_PATH)" \
			dist/$$BIN.manifest.json; \
	done
	@rm -f dist/.next-pubkey-raw.bin
	# Render versioned install.sh from the template.
	@sed -e 's|@@RELEASE_PUBKEY_B64@@|$(OMT_RELEASE_PUBKEY_B64)|g' \
	     -e 's|@@RELEASE_HOST@@|$(OMT_PUBLIC_OMTC_HOST)|g' \
	     -e 's|@@VERSION@@|$(VERSION)|g' \
	     scripts/release/install.sh.tmpl > dist/install-v$(VERSION).sh
	@chmod +x dist/install-v$(VERSION).sh
	@cd dist && sha256sum install-v$(VERSION).sh > install-v$(VERSION).sh.sha256
	@echo "sign-release: dist/install-v$(VERSION).sh rendered + hashed"
	# Render the setup-token installer into dist/
	# so the Add-Client dialog's `curl -fsSL '<base>/dist/install-v3.sh' | bash`
	# copy-paste actually resolves. Separate from install-v$(VERSION).sh (which
	# is the signed-binary installer). Both are needed in dist/ under the new
	# nginx topology where omts no longer serves /i/v3/sh.
	@sed -e 's|@@RELEASE_PUBKEY_B64@@|$(OMT_RELEASE_PUBKEY_B64)|g' \
	     scripts/release/install-v3.sh > dist/install-v3.sh
	@chmod +x dist/install-v3.sh
	@echo "sign-release: dist/install-v3.sh (setup-token installer) rendered"
	@sed -e 's|@@RELEASE_PUBKEY_B64@@|$(OMT_RELEASE_PUBKEY_B64)|g' \
	     scripts/release/install-v3.ps1 > dist/install-v3.ps1
	@echo "sign-release: dist/install-v3.ps1 (Windows setup-token installer) rendered"
	# omts server binary: inline-signed manifests beside the channel asset.
	# The channel SHA256SUMS is transport integrity only (unsigned); the
	# manifest + pinned pubkey is the trust root self-hosted omts-update.sh
	# verifies against (same chain as omtc upgrade). amd64 (bin/omts) is
	# mandatory; the arm64 cross build signs when present (optional leg).
	@test -f bin/omts || { echo "ERROR: bin/omts missing — run make build first"; exit 1; }
	@python3 -c 'import base64,sys; sys.stdout.buffer.write(base64.b64decode(sys.argv[1], validate=True))' '$(OMT_RELEASE_PUBKEY_B64)' > dist/.next-pubkey-raw.bin
	@python3 scripts/release/build-manifest.py \
		--binary bin/omts \
		--version $(PROJECT_VERSION) \
		--next-pubkey-path dist/.next-pubkey-raw.bin \
		--output bin/omts-linux-amd64-v$(PROJECT_VERSION).manifest.json
	@scripts/release/sign-manifest.sh \
		"$(OMT_RELEASE_KEY_PATH)" \
		bin/omts-linux-amd64-v$(PROJECT_VERSION).manifest.json
	@if [ -f bin/omts-linux-arm64-v$(PROJECT_VERSION) ]; then \
		python3 scripts/release/build-manifest.py \
			--binary bin/omts-linux-arm64-v$(PROJECT_VERSION) \
			--version $(PROJECT_VERSION) \
			--next-pubkey-path dist/.next-pubkey-raw.bin \
			--output bin/omts-linux-arm64-v$(PROJECT_VERSION).manifest.json; \
		scripts/release/sign-manifest.sh \
			"$(OMT_RELEASE_KEY_PATH)" \
			bin/omts-linux-arm64-v$(PROJECT_VERSION).manifest.json; \
	else \
		echo "sign-release: no arm64 omts build — skipping its manifest (optional leg)"; \
	fi
	@rm -f dist/.next-pubkey-raw.bin
	@echo "sign-release: bin/omts-linux-*-v$(PROJECT_VERSION).manifest.json signed"

sign-omta:
	$(check_release_signing_key)
	@PUBKEY_LEN=$$(printf '%s' '$(OMT_RELEASE_PUBKEY_B64)' | wc -c | awk '{print $$1}'); \
		test "$$PUBKEY_LEN" = "44" \
		|| { echo "ERROR: OMT_RELEASE_PUBKEY_B64 must be 44-char base64 (got $$PUBKEY_LEN chars)"; exit 1; }
	@NEXT_PUBKEY_LEN=$$(printf '%s' '$(OMTA_NEXT_PUBKEY_B64)' | wc -c | awk '{print $$1}'); \
		test "$$NEXT_PUBKEY_LEN" = "44" \
		|| { echo "ERROR: OMTA_NEXT_PUBKEY_B64 must be 44-char base64 (got $$NEXT_PUBKEY_LEN chars)"; exit 1; }
	@test -f dist/omta-v$(WEB_ASSETS_VERSION).tar.gz \
		|| { echo "ERROR: dist/omta-v$(WEB_ASSETS_VERSION).tar.gz missing"; exit 1; }
	@python3 -c 'import base64,sys; sys.stdout.buffer.write(base64.b64decode(sys.argv[1], validate=True))' '$(OMTA_NEXT_PUBKEY_B64)' > dist/.omta-next-pubkey-raw.bin
	@PUBKEY_RAW_LEN=$$(wc -c < dist/.omta-next-pubkey-raw.bin | awk '{print $$1}'); \
		test "$$PUBKEY_RAW_LEN" = "32" \
		|| { echo "ERROR: decoded pubkey is not 32 bytes"; rm -f dist/.omta-next-pubkey-raw.bin; exit 1; }
	@set -e; trap 'rm -f dist/.omta-next-pubkey-raw.bin' EXIT; \
		python3 scripts/release/build-omta-manifest.py \
			--bundle dist/omta-v$(WEB_ASSETS_VERSION).tar.gz \
			--version $(WEB_ASSETS_VERSION) \
			--min-omtn-contract $(OMTN_CONTRACT) \
			--next-pubkey-path dist/.omta-next-pubkey-raw.bin \
			--output dist/omta-v$(WEB_ASSETS_VERSION).manifest.json; \
		scripts/release/sign-manifest.sh \
			"$(OMT_RELEASE_KEY_PATH)" \
			dist/omta-v$(WEB_ASSETS_VERSION).manifest.json; \
		case "$(WEB_ASSETS_VERSION)" in \
			*-*) echo "sign-omta: pre-release v$(WEB_ASSETS_VERSION) — keeping dist/omta-update.json (latest) untouched" ;; \
			*) cp dist/omta-v$(WEB_ASSETS_VERSION).manifest.json dist/omta-update.json; \
			   chmod 0644 dist/omta-update.json ;; \
		esac; \
		python3 scripts/release/release_changelog.py \
			--version $(WEB_ASSETS_VERSION) \
			--notes dist/notes/omta.md \
			--version-rs crates/omt-common/src/version.rs \
			--version-key WEB_ASSETS \
			--output dist/omta-v$(WEB_ASSETS_VERSION).changelog.json; \
		if [ -f dist/omta-v$(WEB_ASSETS_VERSION).changelog.json ]; then \
			scripts/release/sign-manifest.sh "$(OMT_RELEASE_KEY_PATH)" dist/omta-v$(WEB_ASSETS_VERSION).changelog.json; \
			case "$(WEB_ASSETS_VERSION)" in \
				*-*) ;; \
				*) cp dist/omta-v$(WEB_ASSETS_VERSION).changelog.json dist/omta-changelog.json; \
				   chmod 0644 dist/omta-changelog.json ;; \
			esac; \
		fi
	@echo "sign-omta: omta v$(WEB_ASSETS_VERSION) version + host-relative stable manifest signed"

sign-release-darwin-arm64:
	$(check_release_signing_key)
	@PUBKEY_LEN=$$(printf '%s' '$(OMT_RELEASE_PUBKEY_B64)' | wc -c | awk '{print $$1}'); \
		if [ "$$PUBKEY_LEN" != "44" ]; then \
			KEY_REAL=$$(cd "$$(dirname "$(OMT_RELEASE_KEY_PATH)")" && pwd)/$$(basename "$(OMT_RELEASE_KEY_PATH)"); \
			DEV_REAL=$$(cd "$$(dirname "$(OMT_DEV_RELEASE_KEY_PATH)")" && pwd)/$$(basename "$(OMT_DEV_RELEASE_KEY_PATH)"); \
			echo "ERROR: OMT_RELEASE_PUBKEY_B64 must be 44-char base64 (got $$PUBKEY_LEN chars)"; \
			if [ "$(OMT_ENV_ROLE)" = "testing" ] && [ "$$KEY_REAL" = "$$DEV_REAL" ]; then \
				echo "Hint: testing envs that sign with the shared dev key (~/.config/oh-my-term/secrets/dev-release.key) must also export OMT_RELEASE_PUBKEY_B64 from dev-release.pub.b64 and set OMT_ALLOW_DEV_RELEASE_KEY=1."; \
			fi; \
			exit 1; \
		fi
	@echo "sign-release-darwin-arm64: VERSION=$(VERSION)"
	@python3 -c 'import base64,sys; sys.stdout.buffer.write(base64.b64decode(sys.argv[1], validate=True))' '$(OMT_RELEASE_PUBKEY_B64)' > dist/.next-pubkey-raw.bin
	@PUBKEY_RAW_LEN=$$(wc -c < dist/.next-pubkey-raw.bin | awk '{print $$1}'); \
		test "$$PUBKEY_RAW_LEN" = "32" \
		|| { echo "ERROR: decoded pubkey is not 32 bytes"; rm -f dist/.next-pubkey-raw.bin; exit 1; }
	@$(MAKE) dist-omtc-gz
	@for BIN in omtc-darwin-arm64-v$(VERSION).gz; do \
		test -f "dist/$$BIN" || { echo "ERROR: dist/$$BIN missing"; exit 1; }; \
		python3 scripts/release/build-manifest.py \
			--binary dist/$$BIN \
			--version $(VERSION) \
			--next-pubkey-path dist/.next-pubkey-raw.bin \
			--output dist/$$BIN.manifest.json; \
		scripts/release/sign-manifest.sh \
			"$(OMT_RELEASE_KEY_PATH)" \
			dist/$$BIN.manifest.json; \
	done
	@rm -f dist/.next-pubkey-raw.bin

sign-metainfo:
	$(check_release_signing_key)
	python3 scripts/release/build-metainfo.py
	scripts/release/sign-manifest.sh "$(OMT_RELEASE_KEY_PATH)" dist/metainfo.json
	@echo "sign-metainfo: dist/metainfo.json generated + signed (inline Ed25519)"

OMT_METAINFO_FLAGS ?=
validate-metainfo:
	python3 scripts/release/validate-metainfo.py $(OMT_METAINFO_FLAGS)

validate-omta:
	@case "$(WEB_ASSETS_VERSION)" in \
		*-*) python3 scripts/release/validate-omta-release.py --version "$(WEB_ASSETS_VERSION)" ;; \
		*) python3 scripts/release/validate-omta-release.py ;; \
	esac

# Distribution gates
.PHONY: dist-full dist-notes sign-changelogs check-web-assets-drift validate-deploy-prebuilt publish-github-release test-packaging
DEPLOY_SERVER_INPUT := bin/omts
DEPLOY_OAUTH_INPUT := dist/oauth-callback.html
DEPLOY_META_INPUT := dist/metainfo.json
DEPLOY_RECEIPT_INPUTS = $(DEPLOY_SERVER_INPUT) $(DEPLOY_OAUTH_INPUT) $(DEPLOY_META_INPUT) payload:dist
check-web-assets-drift:
	python3 scripts/check_web_assets_drift.py pre-build $(CHECK_DRIFT_EXTRA_ARGS)
WITH_LINUX_DESKTOP ?= 0
OMT_OMTN_PLATFORM_JOBS ?= 2
OMT_OMTN_CARGO_JOBS ?= $(or $(strip $(CARGO_BUILD_JOBS)),4)

dist-full: check-web-assets-drift dist
	bash scripts/release/acquire-darwin-artifacts.sh
	$(MAKE) sign-release-darwin-arm64
	# Keep one platform batch; assemble already ran once in `dist`.
	$(MAKE) -o assemble --output-sync=target --jobs="$(OMT_OMTN_PLATFORM_JOBS)" \
		CARGO_BUILD_JOBS="$(OMT_OMTN_CARGO_JOBS)" \
		dist-mobile $(if $(filter 1,$(WITH_LINUX_DESKTOP)),dist-desktop-linux-amd64) \
		dist-desktop-windows $(if $(filter 1,$(WITH_LINUX_DESKTOP)),dist-desktop-linux-arm64) \
		dist-desktop-macos-arm64 dist-ios
	# Refresh metainfo with the freshly built omtn artifacts.
	$(MAKE) sign-metainfo
	$(MAKE) validate-metainfo
	$(MAKE) validate-omta
	python3 scripts/check_web_assets_drift.py post-bundle --bundle dist/omta-v$(WEB_ASSETS_VERSION).tar.gz
	$(MAKE) dist-notes
	python3 scripts/release/deploy-receipt.py create $(DEPLOY_RECEIPT_INPUTS)
dist-notes:
	python3 scripts/release/gen_release_notes.py --dist dist
# Re-sign dist/metainfo.json + dist/omta-v<VER>.changelog.json (+ stable alias)
# + deploy receipt after bilingual dist/notes/*.md have been finalized.
sign-changelogs:
	$(check_release_signing_key)
	python3 scripts/release/release_changelog.py \
		--version $(WEB_ASSETS_VERSION) \
		--notes dist/notes/omta.md \
		--version-rs crates/omt-common/src/version.rs \
		--version-key WEB_ASSETS \
		--output dist/omta-v$(WEB_ASSETS_VERSION).changelog.json \
		--require-bilingual
	scripts/release/sign-manifest.sh "$(OMT_RELEASE_KEY_PATH)" dist/omta-v$(WEB_ASSETS_VERSION).changelog.json
	@case "$(WEB_ASSETS_VERSION)" in \
		*-*) ;; \
		*) cp dist/omta-v$(WEB_ASSETS_VERSION).changelog.json dist/omta-changelog.json; \
		   chmod 0644 dist/omta-changelog.json ;; \
	esac
	$(MAKE) sign-metainfo
	python3 scripts/release/deploy-receipt.py create $(DEPLOY_RECEIPT_INPUTS)
	@echo "sign-changelogs: bilingual changelogs embedded and signed for omta + metainfo"
validate-deploy-prebuilt:
	@SEED_OMTN_FLAG=""; \
	if [ -f dist/.deploy-ready.json ] && ! python3 -c 'import json,sys; sys.exit(0 if any("omtn-" in k for k in json.load(open("dist/.deploy-ready.json"))["files"]) else 1)'; then \
		SEED_OMTN_FLAG="--allow-missing-omtn"; \
	fi; \
	$(MAKE) validate-metainfo OMT_METAINFO_FLAGS="$$SEED_OMTN_FLAG" && \
	$(MAKE) validate-omta && \
	python3 scripts/release/deploy-receipt.py verify $(DEPLOY_RECEIPT_INPUTS)

publish-github-release: validate-deploy-prebuilt
	@test "$$OMT_ENV_ROLE" = production || { echo "Production environment required" >&2; exit 1; }
	bash scripts/deploy_key_family_gate.sh
	python3 scripts/release/publish-github-release.py

test-packaging: assemble
	@set -e; for test in scripts/release/test_*.py; do python3 "$$test"; done
	bash scripts/release/test_sign_manifest.sh
