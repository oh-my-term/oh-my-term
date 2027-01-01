.PHONY: dist-desktop dist-mobile dist-mobile-dev dist-mobile-play dist-ios-archive dist-ios dist-macos-appstore dist-desktop-windows dist-desktop-windows-arm64 dist-desktop-macos-arm64 omt-deb12-desktop-build-image dist-desktop-linux-amd64 omt-deb12-desktop-build-image-arm64 dist-desktop-linux-arm64 dist-omts-linux-arm64
OMT_ALLOW_ANDROID_DEBUG_KEY ?= 0
OMT_ANDROID_DEV ?= $(if $(filter 1,$(OMT_ALLOW_DEV_RELEASE_KEY) $(OMT_ALLOW_ANDROID_DEBUG_KEY)),1,0)
ANDROID_PACKAGE_ID = com.ohmyterm.mobile$(if $(filter 1,$(OMT_ANDROID_DEV)),.dev)
ANDROID_APP_LABEL = Oh My Term$(if $(filter 1,$(OMT_ANDROID_DEV)), dev)
OMT_ANDROID_OUTPUT_PREFIX ?= omtn-android
OMT_ANDROID_GRADLE_WORKERS ?= 2
OMT_ANDROID_TARGETS ?= aarch64
OMTD_ANDROID_BUILD_TARGETS := $(OMT_ANDROID_TARGETS:%=--target %)
OMT_ANDROID_KEYSTORE_PATH ?=
OMT_ANDROID_KEYSTORE_PASSWORD ?=
OMT_ANDROID_KEYSTORE_PASSWORD_FILE ?=
OMT_ANDROID_KEY_ALIAS ?=
OMT_ANDROID_KEY_PASSWORD ?=
OMT_ANDROID_KEY_PASSWORD_FILE ?=
OMT_ANDROID_DEBUG_KEYSTORE_PATH ?= $(HOME)/.android/debug.keystore
OMT_ANDROID_DEBUG_KEYSTORE_PASSWORD ?= android
OMT_ANDROID_DEBUG_KEY_ALIAS ?= androiddebugkey
OMT_ANDROID_DEBUG_KEY_PASSWORD ?= android

MOBILE_ANDROID_OUTPUTS = crates/omtn-android/gen/android/app/build/outputs
MOBILE_RELEASE_APK = $(MOBILE_ANDROID_OUTPUTS)/apk/universal/release/app-universal-release.apk
MOBILE_RELEASE_AAB = $(MOBILE_ANDROID_OUTPUTS)/bundle/universalRelease/app-universal-release.aab
MOBILE_RELEASE_MAPPING = $(MOBILE_ANDROID_OUTPUTS)/mapping/universalRelease/mapping.txt

.PHONY: check-android-output-paths
dist-mobile test-packaging: check-android-output-paths
check-android-output-paths:
	@$(foreach v,MOBILE_RELEASE_APK MOBILE_RELEASE_AAB MOBILE_RELEASE_MAPPING,$(if $(strip $($(v))),,$(error Missing Android output path for $(v)))):

DESKTOP_OS := $(shell uname -s | tr A-Z a-z)
DESKTOP_ARCH := $(shell uname -m | sed -e 's/x86_64/amd64/' -e 's/aarch64/arm64/')
dist-desktop: assemble
	OMT_OMTN_VERSION="$(PROJECT_VERSION)" OMT_WEB_ASSETS_VERSION="$(WEB_ASSETS_VERSION)" $(CARGO) build --locked --release -p omtn-desktop
	mkdir -p dist
	cp $(TARGET_DIR)/release/omtn-desktop dist/omtn-desktop-$(DESKTOP_OS)-$(DESKTOP_ARCH)-v$(PROJECT_VERSION)
	@echo "dist-desktop: wrote dist/omtn-desktop-$(DESKTOP_OS)-$(DESKTOP_ARCH)-v$(PROJECT_VERSION)"

dist-mobile: assemble
	@set -e; \
	case "$(OMT_ANDROID_DEV)" in 0|1) ;; *) echo "ERROR: OMT_ANDROID_DEV must be 0 or 1"; exit 1;; esac; \
	if [ "$(OMT_ANDROID_DEV)" = "0" ] && { [ "$(OMT_ALLOW_DEV_RELEASE_KEY)" = "1" ] || [ "$(OMT_ALLOW_ANDROID_DEBUG_KEY)" = "1" ]; }; then \
		echo "ERROR: test signing requires OMT_ANDROID_DEV=1"; exit 1; \
	fi; \
	if [ "$(OMT_ANDROID_DEV)" = "1" ] && [ -n "$(OMT_PLAY_VARIANT)" ]; then \
		echo "ERROR: dev application must not enter the Play packaging lane"; exit 1; \
	fi; \
	SIGNING_MODE=; \
	KEYSTORE_PATH=; \
	KEYSTORE_PASSWORD=; \
	KEY_ALIAS=; \
	KEY_PASSWORD=; \
	if [ -n "$(OMT_ANDROID_KEYSTORE_PATH)" ]; then \
		test -f "$(OMT_ANDROID_KEYSTORE_PATH)" || { echo "ERROR: OMT_ANDROID_KEYSTORE_PATH=$(OMT_ANDROID_KEYSTORE_PATH) does not exist"; exit 1; }; \
		if [ -n "$(OMT_ANDROID_KEYSTORE_PASSWORD_FILE)" ]; then \
			test -f "$(OMT_ANDROID_KEYSTORE_PASSWORD_FILE)" || { echo "ERROR: OMT_ANDROID_KEYSTORE_PASSWORD_FILE=$(OMT_ANDROID_KEYSTORE_PASSWORD_FILE) does not exist"; exit 1; }; \
			KEYSTORE_PASSWORD="$$(cat "$(OMT_ANDROID_KEYSTORE_PASSWORD_FILE)")"; \
		else \
			KEYSTORE_PASSWORD="$${OMT_ANDROID_KEYSTORE_PASSWORD:-}"; \
		fi; \
		test -n "$$KEYSTORE_PASSWORD" || { echo "ERROR: OMT_ANDROID_KEYSTORE_PASSWORD or OMT_ANDROID_KEYSTORE_PASSWORD_FILE is required when OMT_ANDROID_KEYSTORE_PATH is set"; exit 1; }; \
		test -n "$(OMT_ANDROID_KEY_ALIAS)" || { echo "ERROR: OMT_ANDROID_KEY_ALIAS is required when OMT_ANDROID_KEYSTORE_PATH is set"; exit 1; }; \
		if [ -n "$(OMT_ANDROID_KEY_PASSWORD_FILE)" ]; then \
			test -f "$(OMT_ANDROID_KEY_PASSWORD_FILE)" || { echo "ERROR: OMT_ANDROID_KEY_PASSWORD_FILE=$(OMT_ANDROID_KEY_PASSWORD_FILE) does not exist"; exit 1; }; \
			KEY_PASSWORD="$$(cat "$(OMT_ANDROID_KEY_PASSWORD_FILE)")"; \
		else \
			KEY_PASSWORD="$${OMT_ANDROID_KEY_PASSWORD:-}"; \
		fi; \
		test -n "$$KEY_PASSWORD" || { echo "ERROR: OMT_ANDROID_KEY_PASSWORD or OMT_ANDROID_KEY_PASSWORD_FILE is required when OMT_ANDROID_KEYSTORE_PATH is set"; exit 1; }; \
		SIGNING_MODE=release; \
		KEYSTORE_PATH="$(OMT_ANDROID_KEYSTORE_PATH)"; \
		KEY_ALIAS="$(OMT_ANDROID_KEY_ALIAS)"; \
	elif [ "$(OMT_ALLOW_ANDROID_DEBUG_KEY)" = "1" ]; then \
		test -f "$(OMT_ANDROID_DEBUG_KEYSTORE_PATH)" || { echo "ERROR: OMT_ANDROID_DEBUG_KEYSTORE_PATH=$(OMT_ANDROID_DEBUG_KEYSTORE_PATH) does not exist"; exit 1; }; \
		SIGNING_MODE=debug; \
		KEYSTORE_PATH="$(OMT_ANDROID_DEBUG_KEYSTORE_PATH)"; \
		KEYSTORE_PASSWORD="$(OMT_ANDROID_DEBUG_KEYSTORE_PASSWORD)"; \
		KEY_ALIAS="$(OMT_ANDROID_DEBUG_KEY_ALIAS)"; \
		KEY_PASSWORD="$(OMT_ANDROID_DEBUG_KEY_PASSWORD)"; \
	else \
		echo "ERROR: Android release signing requires OMT_ANDROID_KEYSTORE_PATH/... or explicit local fallback OMT_ALLOW_ANDROID_DEBUG_KEY=1"; \
		exit 1; \
	fi; \
	echo "dist-mobile: VERSION=$(PROJECT_VERSION) signing_mode=$$SIGNING_MODE variant=$(if $(OMT_PLAY_VARIANT),play,omtd)"; \
	rm -f "$(MOBILE_RELEASE_APK)" "$(MOBILE_RELEASE_AAB)"; \
	ANDROID_JAVA_HOME="$$(bash scripts/release/android_java_env.sh home)" || exit 1; \
	ANDROID_JTOPTS="$$(bash scripts/release/android_java_env.sh jtopts)" || exit 1; \
	ANDROID_JTOPTS="$$ANDROID_JTOPTS -Dorg.gradle.workers.max=$(OMT_ANDROID_GRADLE_WORKERS)"; \
	echo "dist-mobile: JAVA_HOME=$$ANDROID_JAVA_HOME JAVA_TOOL_OPTIONS=$$ANDROID_JTOPTS"; \
	set --; \
	DEV_VERSION_CODE=; \
	EXPECT_ANDROID_VERSION="$(PROJECT_VERSION)"; \
	if [ "$(OMT_ANDROID_DEV)" = "1" ]; then \
		BUILD_EPOCH="$$(date +%s)"; \
		DEV_VERSION_CODE=$$((BUILD_EPOCH - 1600000000)); \
		test "$$DEV_VERSION_CODE" -gt 0 && test "$$DEV_VERSION_CODE" -le 2100000000 || { echo "ERROR: Android dev versionCode is out of range"; exit 1; }; \
		if [ -n "$(OMT_ANDROID_VERSION_NAME)" ]; then \
			EXPECT_ANDROID_VERSION="$(OMT_ANDROID_VERSION_NAME)"; \
		else \
			DEV_DATE="$$(date +%Y%m%d)"; \
			DEV_GIT_SHA="$$(git rev-parse --short=7 HEAD 2>/dev/null || echo nogit)"; \
			DEV_GIT_DIRTY=""; \
			if ! git diff --quiet 2>/dev/null || ! git diff --cached --quiet 2>/dev/null; then DEV_GIT_DIRTY=".dirty"; fi; \
			DEV_BASE="$$(python3 -c 'import re,sys; v=sys.argv[1]; m=re.match(r"^(\d+)\.(\d+)\.(\d+)(.*)$", v); assert m; maj,mn,pat,rest=int(m.group(1)),int(m.group(2)),int(m.group(3)),m.group(4); print(f"{maj}.{mn}.{pat if rest else pat+1}")' "$(PROJECT_VERSION)")"; \
			EXPECT_ANDROID_VERSION="$$DEV_BASE-dev.$$DEV_DATE.$$DEV_GIT_SHA$$DEV_GIT_DIRTY"; \
		fi; \
		python3 -c 'import re,sys; v=sys.argv[1]; assert re.fullmatch(r"\d+\.\d+\.\d+-0\.dev\.\d{8}\.g[0-9a-f]{7,}(\.dirty)?", v), f"invalid dev version: {v!r}"' "$$EXPECT_ANDROID_VERSION"; \
		echo "dist-mobile: dev versionName=$$EXPECT_ANDROID_VERSION versionCode=$$DEV_VERSION_CODE"; \
		set -- --config "{\"bundle\":{\"android\":{\"versionCode\":$$DEV_VERSION_CODE}}}"; \
	fi; \
	CARGO_BIN_DIR="$$(dirname "$$(command -v $(CARGO))")"; \
	(cd crates/omtn-android && \
		PATH="$$CARGO_BIN_DIR:$$PATH" \
		CARGO_TARGET_DIR="$(CURDIR)/target/android" \
		OMT_ANDROID_DEV="$(OMT_ANDROID_DEV)" \
		OMT_ANDROID_VERSION_NAME="$$EXPECT_ANDROID_VERSION" \
		OMT_OMTN_VERSION="$${OMT_OMTN_VERSION:-$$EXPECT_ANDROID_VERSION}" \
		OMT_BUNDLED_OMTA_VERSION="$${OMT_BUNDLED_OMTA_VERSION:-$$EXPECT_ANDROID_VERSION}" \
		JAVA_HOME="$$ANDROID_JAVA_HOME" \
		JAVA_TOOL_OPTIONS="$$ANDROID_JTOPTS" \
		OMT_ANDROID_KEYSTORE_PATH="$$KEYSTORE_PATH" \
		OMT_ANDROID_KEYSTORE_PASSWORD="$$KEYSTORE_PASSWORD" \
		OMT_ANDROID_KEY_ALIAS="$$KEY_ALIAS" \
		OMT_ANDROID_KEY_PASSWORD="$$KEY_PASSWORD" \
		$(CARGO) tauri android build $(if $(OMT_PLAY_VARIANT),--features billing,--features apk-installer $(OMTD_ANDROID_BUILD_TARGETS)) "$$@"); \
	test -f "$(MOBILE_RELEASE_APK)" || { echo "ERROR: $(MOBILE_RELEASE_APK) missing after Android release build"; exit 1; }; \
	test -f "$(MOBILE_RELEASE_AAB)" || { echo "ERROR: $(MOBILE_RELEASE_AAB) missing after Android release build"; exit 1; }; \
	test -s "$(MOBILE_RELEASE_MAPPING)" || { echo "ERROR: $(MOBILE_RELEASE_MAPPING) missing/empty after Android release build (R8 mapping)"; exit 1; }; \
	mkdir -p dist; \
	set --; \
	if [ -n "$$DEV_VERSION_CODE" ]; then set -- --expect-version-code "$$DEV_VERSION_CODE"; fi; \
	if [ "$(OMT_ANDROID_DEV)" = "1" ]; then set -- "$$@" --require-dev-version; fi; \
	if [ "$(OMT_ANDROID_DEV)" = "0" ]; then set -- "$$@" --forbid-debug-cert; fi; \
	python3 scripts/release/verify_android_release_artifact.py \
		--apk "$(MOBILE_RELEASE_APK)" \
		--aab "$(MOBILE_RELEASE_AAB)" \
		--expect-version "$$EXPECT_ANDROID_VERSION" \
		--expect-package "$(ANDROID_PACKAGE_ID)" \
		--expect-label "$(ANDROID_APP_LABEL)" "$$@"; \
	# The dist/ output names are per-variant (play- prefix vs not), so a
	# play build must NOT delete the omtd names — that rm silently dropped
	# the sideload APK from dist/ when play ran second and the 4.2.32
	# payload shipped without it (2026-09-28). (Recipe comments stay OUTSIDE
	# the backslash continuation block — a comment line breaks the chain.)
	@set -e; \
	if [ -n "$(OMT_PLAY_VARIANT)" ]; then \
		cp "$(MOBILE_RELEASE_AAB)" dist/omtn-android-play-v$(PROJECT_VERSION).aab; \
		cp "$(MOBILE_RELEASE_MAPPING)" dist/omtn-android-play-v$(PROJECT_VERSION)-mapping.txt; \
		echo "dist-mobile(play): wrote dist/omtn-android-play-v$(PROJECT_VERSION).aab (+mapping)"; \
	else \
		OUT_VER="$(if $(filter 1,$(OMT_ANDROID_DEV)),$(OMT_ANDROID_VERSION_NAME),$(PROJECT_VERSION))"; \
		if [ -z "$$OUT_VER" ]; then OUT_VER="$(PROJECT_VERSION)"; fi; \
		cp "$(MOBILE_RELEASE_APK)" dist/$(OMT_ANDROID_OUTPUT_PREFIX)-v$$OUT_VER.apk; \
		cp "$(MOBILE_RELEASE_AAB)" dist/$(OMT_ANDROID_OUTPUT_PREFIX)-v$$OUT_VER.aab; \
		cp "$(MOBILE_RELEASE_MAPPING)" dist/$(OMT_ANDROID_OUTPUT_PREFIX)-v$$OUT_VER-mapping.txt; \
		echo "dist-mobile: wrote dist/$(OMT_ANDROID_OUTPUT_PREFIX)-v$$OUT_VER.apk and .aab (+mapping)"; \
	fi

OMT_DEV_APK_ALLOW_DEV_RELEASE_KEY ?= 1
dist-mobile-dev:
	@set -e; \
	DEV_VER="$(OMT_ANDROID_VERSION_NAME)"; \
	if [ -z "$$DEV_VER" ]; then \
		DEV_DATE="$$(date +%Y%m%d)"; \
		DEV_GIT_SHA="$$(git rev-parse --short=7 HEAD 2>/dev/null || echo nogit)"; \
		DEV_GIT_DIRTY=""; \
		if ! git diff --quiet 2>/dev/null || ! git diff --cached --quiet 2>/dev/null; then DEV_GIT_DIRTY=".dirty"; fi; \
		DEV_BASE="$$(python3 -c 'import re,sys; v=sys.argv[1]; m=re.match(r"^(\d+)\.(\d+)\.(\d+)(.*)$", v); assert m; maj,mn,pat,rest=int(m.group(1)),int(m.group(2)),int(m.group(3)),m.group(4); print(f"{maj}.{mn}.{pat if rest else pat+1}")' "$(PROJECT_VERSION)")"; \
		DEV_VER="$$DEV_BASE-dev.$$DEV_DATE.$$DEV_GIT_SHA$$DEV_GIT_DIRTY"; \
	fi; \
	$(MAKE) dist-mobile \
		OMT_ANDROID_DEV=1 \
		OMT_ANDROID_OUTPUT_PREFIX=omtn-android-dev \
		OMT_ANDROID_KEYSTORE_PATH= \
		OMT_ALLOW_DEV_RELEASE_KEY=$(OMT_DEV_APK_ALLOW_DEV_RELEASE_KEY) \
		OMT_ALLOW_ANDROID_DEBUG_KEY=1 \
		WEB_ASSETS_VERSION="$$DEV_VER" \
		OMT_ANDROID_VERSION_NAME="$$DEV_VER" \
		OMT_OMTN_VERSION="$$DEV_VER" \
		OMT_BUNDLED_OMTA_VERSION="$$DEV_VER"

OMT_PLAY_KEYSTORE_PATH ?= $(HOME)/.config/oh-my-term/secrets/android-play-upload.keystore
OMT_PLAY_KEYSTORE_PASSWORD_FILE ?= $(HOME)/.config/oh-my-term/secrets/android-play-upload-keystore.password
OMT_PLAY_KEY_ALIAS ?= omt-play-upload
OMT_PLAY_KEY_PASSWORD_FILE ?= $(HOME)/.config/oh-my-term/secrets/android-play-upload-key.password
dist-mobile-play:
	@$(MAKE) dist-mobile OMT_PLAY_VARIANT=1 \
		$(if $(wildcard $(OMT_PLAY_KEYSTORE_PATH)),OMT_ANDROID_KEYSTORE_PATH="$(OMT_PLAY_KEYSTORE_PATH)" OMT_ANDROID_KEYSTORE_PASSWORD_FILE="$(OMT_PLAY_KEYSTORE_PASSWORD_FILE)" OMT_ANDROID_KEY_ALIAS="$(OMT_PLAY_KEY_ALIAS)" OMT_ANDROID_KEY_PASSWORD_FILE="$(OMT_PLAY_KEY_PASSWORD_FILE)",)

dist-ios-archive:
	bash scripts/release/build_ios_appstore.sh

dist-ios: assemble
	bash scripts/release/build_ios_ipa.sh dist/omtn-ios-v$(PROJECT_VERSION).ipa

dist-macos-appstore:
	python3 scripts/release/build_macos_appstore.py --source "$${OMT_MAC_STORE_SOURCE:?clean product worktree}" \
		--out "$${OMT_MAC_STORE_OUT:?new private output directory}" \
		--build "$${OMT_MAC_STORE_BUILD:?App Store build number}"

WIN_TARGET := x86_64-pc-windows-gnu
dist-desktop-windows: assemble
	OMT_OMTN_VERSION="$(PROJECT_VERSION)" OMT_WEB_ASSETS_VERSION="$(WEB_ASSETS_VERSION)" $(CARGO) build --locked --release -p omtn-desktop --target $(WIN_TARGET)
	mkdir -p dist
	cp $(TARGET_DIR)/$(WIN_TARGET)/release/omtn-desktop.exe dist/omtn-desktop.exe
	winwebview2dll=$$(find $(TARGET_DIR)/$(WIN_TARGET)/release/build/webview2-com-sys-*/out/x64 -name 'WebView2Loader.dll' 2>/dev/null | head -1); \
	test -n "$$winwebview2dll" || { echo "ERROR: WebView2Loader.dll not found under $(TARGET_DIR)/$(WIN_TARGET)/release/build/webview2-com-sys-*/out/x64 — webview2-com-sys build script did not run?"; exit 1; }; \
	cp "$$winwebview2dll" dist/WebView2Loader.dll
	cd dist && zip omtn-desktop-windows-amd64-v$(PROJECT_VERSION).zip omtn-desktop.exe WebView2Loader.dll
	rm dist/omtn-desktop.exe dist/WebView2Loader.dll
	@echo "dist-desktop-windows: wrote dist/omtn-desktop-windows-amd64-v$(PROJECT_VERSION).zip"

OMT_LLVM_MINGW_HOME ?= $(HOME)/toolchains/llvm-mingw
WIN_ARM64_TARGET := aarch64-pc-windows-gnullvm
dist-desktop-windows-arm64: assemble
	@test -x "$(OMT_LLVM_MINGW_HOME)/bin/aarch64-w64-mingw32-clang" \
		|| { echo "ERROR: llvm-mingw not found at $(OMT_LLVM_MINGW_HOME)/bin — unpack a release from github.com/mstorsjo/llvm-mingw there (see docs/guides/build-env-checklist.md)"; exit 1; }
	@rustup target list --installed $(WIN_ARM64_TARGET) >/dev/null 2>&1 \
		|| rustup target add $(WIN_ARM64_TARGET)
	PATH="$(OMT_LLVM_MINGW_HOME)/bin:$$PATH" \
		CC_$(subst -,_,$(WIN_ARM64_TARGET))=aarch64-w64-mingw32-clang \
		CARGO_TARGET_$(shell echo $(WIN_ARM64_TARGET) | tr 'a-z-' 'A-Z_')_LINKER=aarch64-w64-mingw32-clang \
		OMT_OMTN_VERSION="$(PROJECT_VERSION)" \
		OMT_WEB_ASSETS_VERSION="$(WEB_ASSETS_VERSION)" \
		$(CARGO) build --locked --release -p omtn-desktop --target $(WIN_ARM64_TARGET)
	mkdir -p dist
	cp $(TARGET_DIR)/$(WIN_ARM64_TARGET)/release/omtn-desktop.exe dist/omtn-desktop.exe
	winwebview2dll=$$(find $(TARGET_DIR)/$(WIN_ARM64_TARGET)/release/build/webview2-com-sys-*/out/arm64 -name 'WebView2Loader.dll' 2>/dev/null | head -1); \
		test -n "$$winwebview2dll" || { echo "ERROR: arm64 WebView2Loader.dll not found under $(TARGET_DIR)/$(WIN_ARM64_TARGET)/release/build/webview2-com-sys-*/out/arm64 — webview2-com-sys build script did not run?"; exit 1; }; \
		cp "$$winwebview2dll" dist/WebView2Loader.dll
	cd dist && zip omtn-desktop-windows-arm64-v$(PROJECT_VERSION).zip omtn-desktop.exe WebView2Loader.dll
	rm dist/omtn-desktop.exe dist/WebView2Loader.dll
	@echo "dist-desktop-windows-arm64: wrote dist/omtn-desktop-windows-arm64-v$(PROJECT_VERSION).zip"

dist-desktop-macos-arm64: assemble
	OMT_OMTN_VERSION="$(PROJECT_VERSION)" OMT_WEB_ASSETS_VERSION="$(WEB_ASSETS_VERSION)" bash scripts/release/build_macos_desktop_bin.sh "$(TARGET_DIR)/aarch64-apple-darwin/release/omtn-desktop"
	rm -rf "dist/Oh My Term.app"
	mkdir -p "dist/Oh My Term.app/Contents/MacOS" "dist/Oh My Term.app/Contents/Resources"
	cp $(TARGET_DIR)/aarch64-apple-darwin/release/omtn-desktop "dist/Oh My Term.app/Contents/MacOS/omtn-desktop"
	chmod +x "dist/Oh My Term.app/Contents/MacOS/omtn-desktop"
	cp crates/omtn-desktop/icons/icon.icns "dist/Oh My Term.app/Contents/Resources/icon.icns"
	python3 -c 'from pathlib import Path; Path("dist/Oh My Term.app/Contents/Info.plist").write_text("""<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>CFBundleDevelopmentRegion</key>\n  <string>en</string>\n  <key>CFBundleDisplayName</key>\n  <string>Oh My Term</string>\n  <key>CFBundleExecutable</key>\n  <string>omtn-desktop</string>\n  <key>CFBundleIconFile</key>\n  <string>icon.icns</string>\n  <key>CFBundleIdentifier</key>\n  <string>com.ohmyterm.desktop</string>\n  <key>CFBundleInfoDictionaryVersion</key>\n  <string>6.0</string>\n  <key>CFBundleName</key>\n  <string>Oh My Term</string>\n  <key>CFBundlePackageType</key>\n  <string>APPL</string>\n  <key>CFBundleShortVersionString</key>\n  <string>$(PROJECT_VERSION)</string>\n  <key>CFBundleVersion</key>\n  <string>$(PROJECT_VERSION)</string>\n  <key>LSMinimumSystemVersion</key>\n  <string>13.0</string>\n</dict>\n</plist>\n""", encoding="utf-8")'
	@if [ -f crates/omtn-desktop/Info.plist ]; then \
		python3 -c 'import plistlib; from pathlib import Path; bundle = Path("dist/Oh My Term.app/Contents/Info.plist"); extra = Path("crates/omtn-desktop/Info.plist"); bundle.write_bytes(plistlib.dumps(plistlib.loads(extra.read_bytes()) | plistlib.loads(bundle.read_bytes())))'; \
	fi
	bash scripts/release/sign_desktop_macos_bundle.sh "dist/Oh My Term.app" \
		--signing-record dist/omtn-desktop-macos.signing.json
	tar -C dist -czf dist/omtn-desktop-macos-arm64-v$(PROJECT_VERSION).app.tar.gz "Oh My Term.app"
	python3 scripts/release/record_desktop_build.py --dist dist --family macos \
		--project-version $(PROJECT_VERSION) \
		--artifact dist/omtn-desktop-macos-arm64-v$(PROJECT_VERSION).app.tar.gz \
		--signing-record dist/omtn-desktop-macos.signing.json
	@echo "dist-desktop-macos-arm64: wrote dist/omtn-desktop-macos-arm64-v$(PROJECT_VERSION).app.tar.gz (+ build record)"

OMT_LINUX_BUILD_IMAGE := omt-deb12-desktop-build
OMT_LINUX_TARGET_DIR := $(HOME)/.cache/omt/dist-desktop-linux-target
OMT_LINUX_APT_MIRROR ?=

.PHONY: omt-deb12-desktop-build-image
omt-deb12-desktop-build-image:
	docker build $(if $(OMT_LINUX_APT_MIRROR),--build-arg APT_MIRROR=$(OMT_LINUX_APT_MIRROR),) -t $(OMT_LINUX_BUILD_IMAGE) -f scripts/docker/debian12-desktop-build.Dockerfile scripts/docker

OMT_LINUX_WORKSPACE_MOUNT := -v $(CURDIR):/oh-my-term:ro
OMT_LINUX_DESKTOP_SCHEMA_MOUNT := --tmpfs /src/crates/omtn-desktop/gen/schemas:uid=$(shell id -u),gid=$(shell id -g),mode=0700

dist-desktop-linux-amd64: assemble omt-deb12-desktop-build-image
	mkdir -p $(OMT_LINUX_TARGET_DIR) dist
	# The view carries the PRODUCT's committed Cargo.lock (integrate-view
	# copies it), and /src is mounted ro, so the lock must already be valid.
	# Validate it WITHOUT resolving: `generate-lockfile` always moves to the
	# latest compatible versions (that drifted tauri 2.12.1 -> 2.12.7 /
	# wry 0.57.0 -> 0.57.3 mid-train on 2026-11-20, breaking the Android
	# build.rs patch), and even with --locked it fails as soon as the registry
	# publishes any newer patch of any dependency. `cargo metadata --locked`
	# asserts the committed lock is self-consistent without rewriting it.
	cargo metadata --locked --format-version 1 >/dev/null
	# --user: the cargo/rustup mounts are the USER's dirs; a root container
	# left 10k+ root-owned files in ~/.cargo (2026-11-20: tauri plugins then
	# could not create their .tauri dir and the Android build died).
	docker run --rm --network host --cpus="$(OMT_OMTN_CARGO_JOBS)" --user "$(shell id -u):$(shell id -g)" -e HOME=/tmp \
		-v $(CURDIR):/src:ro \
		$(OMT_LINUX_WORKSPACE_MOUNT) \
		$(OMT_LINUX_DESKTOP_SCHEMA_MOUNT) \
		-v $(HOME)/.cargo:/cargo \
		-v $(HOME)/.rustup:/rustup:ro \
		-v $(OMT_LINUX_TARGET_DIR):/target \
		-e PATH=/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
		-e RUSTUP_HOME=/rustup -e CARGO_HOME=/cargo \
		-e CARGO_TARGET_DIR=/target \
		-e CARGO_BUILD_JOBS="$(OMT_OMTN_CARGO_JOBS)" \
		-e OMTA_RELEASE_PUBKEY_B64=$(OMTA_RELEASE_PUBKEY_B64) \
		-e OMT_ALLOW_DEV_RELEASE_KEY=$(OMT_ALLOW_DEV_RELEASE_KEY) \
		-e OMT_OMTN_VERSION=$(PROJECT_VERSION) \
		-e OMT_WEB_ASSETS_VERSION=$(WEB_ASSETS_VERSION) \
		-e http_proxy=$(http_proxy) -e https_proxy=$(https_proxy) \
		-e no_proxy=$(no_proxy) -e HTTP_PROXY=$(HTTP_PROXY) -e HTTPS_PROXY=$(HTTPS_PROXY) \
		-w /src $(OMT_LINUX_BUILD_IMAGE) \
		cargo build --release -p omtn-desktop
	cp $(OMT_LINUX_TARGET_DIR)/release/omtn-desktop dist/omtn-desktop-linux-amd64-v$(PROJECT_VERSION)
	python3 scripts/release/record_desktop_build.py --dist dist --family linux \
		--project-version $(PROJECT_VERSION) \
		--artifact dist/omtn-desktop-linux-amd64-v$(PROJECT_VERSION)
	@echo "dist-desktop-linux-amd64: wrote dist/omtn-desktop-linux-amd64-v$(PROJECT_VERSION) (+ build record; requires GLIBC_2.34+ and webkit2gtk-4.1 on the target)"

OMT_LINUX_ARM64_IMAGE := omt-deb12-desktop-build:arm64
OMT_LINUX_ARM64_SYSROOT ?= $(HOME)/toolchains/deb12-arm64-sysroot

.PHONY: omt-deb12-desktop-build-image-arm64
omt-deb12-desktop-build-image-arm64:
	docker build \
		$(if $(OMT_LINUX_APT_MIRROR),--build-arg APT_MIRROR=$(OMT_LINUX_APT_MIRROR),) \
		-t $(OMT_LINUX_ARM64_IMAGE) -f scripts/docker/debian12-cross-linker.Dockerfile scripts/docker

dist-desktop-linux-arm64: assemble omt-deb12-desktop-build-image-arm64
	@test -f "$(OMT_LINUX_ARM64_SYSROOT)/usr/lib/aarch64-linux-gnu/pkgconfig/webkit2gtk-4.1.pc" \
		|| { echo "ERROR: arm64 sysroot missing at $(OMT_LINUX_ARM64_SYSROOT) — one-time setup: OMT_LINUX_APT_MIRROR=http://mirrors.aliyun.com bash scripts/docker/make-deb12-arm64-sysroot.sh '$(OMT_LINUX_ARM64_SYSROOT)' (see docs/guides/build-env-checklist.md)"; exit 1; }
	mkdir -p $(OMT_LINUX_TARGET_DIR) dist
	# Lockfile on the HOST (same reason as the amd64 target: /src is ro).
	cargo metadata --locked --format-version 1 >/dev/null
	rustup target add aarch64-unknown-linux-gnu
	# --user: the cargo/rustup mounts are the USER's dirs; a root container
	# left 10k+ root-owned files in ~/.cargo (2026-11-20: tauri plugins then
	# could not create their .tauri dir and the Android build died).
	docker run --rm --network host --cpus="$(OMT_OMTN_CARGO_JOBS)" --user "$(shell id -u):$(shell id -g)" -e HOME=/tmp \
		-v $(CURDIR):/src:ro \
		$(OMT_LINUX_WORKSPACE_MOUNT) \
		$(OMT_LINUX_DESKTOP_SCHEMA_MOUNT) \
		-v $(HOME)/.cargo:/cargo \
		-v $(HOME)/.rustup:/rustup:ro \
		-v $(OMT_LINUX_TARGET_DIR):/target \
		-v $(OMT_LINUX_ARM64_SYSROOT):/sysroot:ro \
		-e PATH=/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
		-e RUSTUP_HOME=/rustup -e CARGO_HOME=/cargo \
		-e CARGO_TARGET_DIR=/target \
		-e CARGO_BUILD_JOBS="$(OMT_OMTN_CARGO_JOBS)" \
		-e CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
		-e CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-Clink-arg=--sysroot=/sysroot" \
		-e CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
		-e AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
		-e PKG_CONFIG_ALLOW_CROSS=1 \
		-e PKG_CONFIG_SYSROOT_DIR=/sysroot \
		-e PKG_CONFIG_LIBDIR=/sysroot/usr/lib/aarch64-linux-gnu/pkgconfig:/sysroot/usr/share/pkgconfig \
		-e OMTA_RELEASE_PUBKEY_B64=$(OMTA_RELEASE_PUBKEY_B64) \
		-e OMT_ALLOW_DEV_RELEASE_KEY=$(OMT_ALLOW_DEV_RELEASE_KEY) \
		-e OMT_OMTN_VERSION=$(PROJECT_VERSION) \
		-e OMT_WEB_ASSETS_VERSION=$(WEB_ASSETS_VERSION) \
		-e http_proxy=$(http_proxy) -e https_proxy=$(https_proxy) \
		-e no_proxy=$(no_proxy) -e HTTP_PROXY=$(HTTP_PROXY) -e HTTPS_PROXY=$(HTTPS_PROXY) \
		-w /src $(OMT_LINUX_ARM64_IMAGE) \
		cargo build --release -p omtn-desktop --target aarch64-unknown-linux-gnu
	cp $(OMT_LINUX_TARGET_DIR)/aarch64-unknown-linux-gnu/release/omtn-desktop dist/omtn-desktop-linux-arm64-v$(PROJECT_VERSION)
	python3 scripts/release/record_desktop_build.py --dist dist --family linux \
		--project-version $(PROJECT_VERSION) \
		--artifact dist/omtn-desktop-linux-arm64-v$(PROJECT_VERSION)
	@echo "dist-desktop-linux-arm64: wrote dist/omtn-desktop-linux-arm64-v$(PROJECT_VERSION) (+ build record; requires GLIBC_2.34+ arm64 and webkit2gtk-4.1 on the target)"

.PHONY: dist-omts-linux-arm64
dist-omts-linux-arm64: assemble omt-deb12-desktop-build-image-arm64
	@test -f "$(OMT_LINUX_ARM64_SYSROOT)/usr/lib/aarch64-linux-gnu/pkgconfig/webkit2gtk-4.1.pc" \
		|| { echo "ERROR: arm64 sysroot missing at $(OMT_LINUX_ARM64_SYSROOT) — one-time setup: OMT_LINUX_APT_MIRROR=http://mirrors.aliyun.com bash scripts/docker/make-deb12-arm64-sysroot.sh '$(OMT_LINUX_ARM64_SYSROOT)' (see docs/guides/build-env-checklist.md)"; exit 1; }
	mkdir -p bin $(OMT_LINUX_TARGET_DIR)
	cargo metadata --locked --format-version 1 >/dev/null
	rustup target add aarch64-unknown-linux-gnu
	# --user: the cargo/rustup mounts are the USER's dirs; a root container
	# left 10k+ root-owned files in ~/.cargo (2026-11-20: tauri plugins then
	# could not create their .tauri dir and the Android build died).
	docker run --rm --network host --user "$(shell id -u):$(shell id -g)" -e HOME=/tmp \
		-v $(CURDIR):/src:ro \
		$(OMT_LINUX_WORKSPACE_MOUNT) \
		-v $(HOME)/.cargo:/cargo \
		-v $(HOME)/.rustup:/rustup:ro \
		-v $(OMT_LINUX_TARGET_DIR):/target \
		-v $(OMT_LINUX_ARM64_SYSROOT):/sysroot:ro \
		-e PATH=/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
		-e RUSTUP_HOME=/rustup -e CARGO_HOME=/cargo \
		-e CARGO_TARGET_DIR=/target \
		-e CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
		-e CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-Clink-arg=--sysroot=/sysroot" \
		-e CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
		-e AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
		-e PKG_CONFIG_ALLOW_CROSS=1 \
		-e PKG_CONFIG_SYSROOT_DIR=/sysroot \
		-e PKG_CONFIG_LIBDIR=/sysroot/usr/lib/aarch64-linux-gnu/pkgconfig:/sysroot/usr/share/pkgconfig \
		-e OMTA_RELEASE_PUBKEY_B64=$(OMTA_RELEASE_PUBKEY_B64) \
		-e OMT_ALLOW_DEV_RELEASE_KEY=$(OMT_ALLOW_DEV_RELEASE_KEY) \
		-e http_proxy=$(http_proxy) -e https_proxy=$(https_proxy) \
		-e no_proxy=$(no_proxy) -e HTTP_PROXY=$(HTTP_PROXY) -e HTTPS_PROXY=$(HTTPS_PROXY) \
		-w /src $(OMT_LINUX_ARM64_IMAGE) \
		cargo build --release -p omts --target aarch64-unknown-linux-gnu
	cp $(OMT_LINUX_TARGET_DIR)/aarch64-unknown-linux-gnu/release/omts bin/omts-linux-arm64-v$(PROJECT_VERSION)
	@echo "dist-omts-linux-arm64: wrote bin/omts-linux-arm64-v$(PROJECT_VERSION) (publish-channel asset)"
