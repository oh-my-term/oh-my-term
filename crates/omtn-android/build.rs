use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=OMT_OMTN_VERSION");
    println!("cargo:rerun-if-env-changed=OMT_BUNDLED_OMTA_VERSION");
    tauri_build::build();
    assert_release_pubkey_anchor();
    build_web_bundle_and_patch();
}

/// Issue #182: mirror of omtn-desktop/build.rs — a release build must not
/// ship an empty OTA trust anchor or one pinned to the public dev key.
/// OMT_ALLOW_DEV_RELEASE_KEY=1 is the explicit test-env escape hatch.
fn assert_release_pubkey_anchor() {
    println!("cargo:rerun-if-env-changed=OMTA_RELEASE_PUBKEY_B64");
    println!("cargo:rerun-if-env-changed=OMT_RELEASE_PUBKEY_B64");
    println!("cargo:rerun-if-env-changed=OMT_ALLOW_DEV_RELEASE_KEY");
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return;
    }
    if std::env::var("OMT_ALLOW_DEV_RELEASE_KEY").as_deref() == Ok("1") {
        return;
    }
    let pin = std::env::var("OMTA_RELEASE_PUBKEY_B64")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var("OMT_RELEASE_PUBKEY_B64")
                .ok()
                .filter(|v| !v.is_empty())
        });
    match pin.as_deref() {
        None => panic!(
            "release build without an OTA signing-key pin: export \
             OMTA_RELEASE_PUBKEY_B64 (44-char base64) for production builds, \
             or OMT_ALLOW_DEV_RELEASE_KEY=1 for a test-env build signing with \
             the dev keypair (issue #182)"
        ),
        Some("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=") => panic!(
            "release build pinned to the PUBLIC dev signing key \
             (the shared dev/test release key) — anyone can sign omta updates it \
             would accept. Use the production pubkey; OMT_ALLOW_DEV_RELEASE_KEY=1 \
             is only for test-env builds (issue #182)"
        ),
        _ => {
            // Shape check: 44-char canonical standard base64 decoding to
            // exactly 32 bytes (an Ed25519 public key) — the last char is the
            // mandatory '=' padding, the first 43 are base64 alphabet —
            // catches paste typos at build time instead of at first verify.
            if let Some(shape) = pin.as_deref().and_then(release_pin_shape_error) {
                panic!(
                    "OMTA_RELEASE_PUBKEY_B64 / OMT_RELEASE_PUBKEY_B64 has an invalid \
                     shape: {shape} — expected 44-char canonical base64 Ed25519 pubkey \
                     (issue #182)"
                );
            }
        }
    }
}

// Canonical standard base64 of 32 bytes is exactly 44 chars: 43 alphabet
// chars plus one '=' padding. Included from pin_shape.rs so the lib tests
// exercise the exact same implementation.
include!("pin_shape.rs");

// The external-app patch for the generated RustWebViewClient.kt (issue #16
// W5-10). Same pattern: the lib tests include this very file.
include!("webview_client_patch.rs");

/// Bundle the current omta and patch the Android WebView client. Unconditional
/// on purpose: debug builds and the OMT_ALLOW_DEV_RELEASE_KEY test-env path
/// still need the full web bundle (issue #182 review: the guard must never
/// swallow this).
fn build_web_bundle_and_patch() {
    // Resolve from the build-script runtime environment so shared target/
    // directories do not bake in another worktree's manifest path.
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR")
            .expect("CARGO_MANIFEST_DIR set by cargo for build scripts"),
    );
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let terminal_html = repo_root.join("web/static/terminal.html");
    let onboarding_html = repo_root.join("web/static/onboarding.html");

    // Rebuild when either source file changes.
    println!("cargo:rerun-if-changed={}", terminal_html.display());
    println!("cargo:rerun-if-changed={}", onboarding_html.display());
    // Also watch the whole web/src dir for new files.
    println!("cargo:rerun-if-changed=web/src");

    if !terminal_html.exists() {
        panic!(
            "web/static/terminal.html missing — run `make assemble` before building omtn-android \
             (expected at {})",
            terminal_html.display()
        );
    }
    if !onboarding_html.exists() {
        panic!(
            "web/static/onboarding.html missing — run `make assemble` before building omtn-android \
             (expected at {})",
            onboarding_html.display()
        );
    }

    let bundle = build_bundle(&terminal_html, &onboarding_html);
    println!("cargo:rerun-if-env-changed=OMT_ANDROID_DEV");
    if std::env::var("OMT_ANDROID_DEV").as_deref() == Ok("1") {
        use sha2::{Digest, Sha256};
        let dev_hash = hex_lower(&Sha256::digest(&bundle));
        println!("cargo:rustc-env=OMTN_DEV_BUNDLE_SHA256={dev_hash}");
    }

    // Always write to target/web-bundle/ (usable on all platforms).
    let out_dir_env = std::env::var("OUT_DIR").expect("OUT_DIR set by cargo");
    // Locate the target dir: CARGO_TARGET_DIR when cargo set it (a renamed
    // gate dir used to panic the walk below — its comment claimed this env
    // was consulted but it never was); otherwise walk up from OUT_DIR,
    // which is one of:
    //   target/debug/build/<pkg>-<hash>/out          (host build, 4 levels up)
    //   target/<target>/debug/build/<pkg>-<hash>/out (cross build, 5 levels up)
    let target_dir = match std::env::var("CARGO_TARGET_DIR") {
        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(&out_dir_env)
            .ancestors()
            .find(|p| p.file_name().map(|n| n == "target").unwrap_or(false))
            .expect("target dir not found walking up from OUT_DIR")
            .to_path_buf(),
    };
    let fallback_dir = target_dir.join("web-bundle");
    fs::create_dir_all(&fallback_dir).expect("create target/web-bundle");
    let fallback_path = fallback_dir.join("bundle.tar.gz");
    fs::write(&fallback_path, &bundle).expect("write target/web-bundle/bundle.tar.gz");

    // Conditionally copy to gen/android/ assets dir (created by Task 5 / tauri android init).
    // Use a `.bin` extension to prevent AGP from auto-decompressing `.gz` assets at
    // APK packaging time (AGP strips the `.gz` suffix + inflates the payload).
    let android_assets_dir = manifest_dir.join("gen/android/app/src/main/assets/web-bundle");
    if android_assets_dir.exists() {
        // Clean up any stale *.tar.gz from prior builds.
        let stale = android_assets_dir.join("bundle.tar.gz");
        let _ = fs::remove_file(&stale);
        let android_path = android_assets_dir.join("bundle.bin");
        fs::write(&android_path, &bundle).expect("write gen/android .../bundle.bin");
        println!(
            "cargo:warning=bundle.bin written to gen/android assets ({} bytes)",
            bundle.len()
        );
    }

    // Same for gen/apple/ (created by `cargo tauri ios init`): the project.yml
    // registers `assets` as a folder-type resource, so the tree lands inside
    // the .app bundle verbatim and storage::read_asset resolves it relative to
    // the executable's parent directory. No AGP-style gz decompression hazard
    // exists on iOS, but the `.bin` name is kept identical so both platform
    // readers share one convention. The web-bundle subdirectory is created
    // here because an empty directory is not tracked by git — a fresh clone
    // would otherwise silently skip the bundle (assets folder ships empty).
    let apple_project_dir = manifest_dir.join("gen/apple");
    if apple_project_dir.exists() {
        let apple_assets_dir = apple_project_dir.join("assets/web-bundle");
        fs::create_dir_all(&apple_assets_dir).expect("create gen/apple assets dir");
        let apple_path = apple_assets_dir.join("bundle.bin");
        fs::write(&apple_path, &bundle).expect("write gen/apple .../bundle.bin");
        println!(
            "cargo:warning=bundle.bin written to gen/apple assets ({} bytes)",
            bundle.len()
        );
    }

    patch_android_webview_client(&manifest_dir);
    sync_billing_variant_marker(&manifest_dir);

    println!("cargo:rustc-env=OMT_BUNDLE_BYTES={}", bundle.len());
}

/// Bridge the cargo `billing` feature (issue #229, Play store variant) into
/// the gradle build: gradle cannot see cargo features, so build.rs writes a
/// marker property and app/build.gradle.kts adds the Play Billing dependency
/// and the `src/play/java` sourceset only when it reads `play=true`. Kept
/// exactly in sync with the last cargo build that produced the APK/AAB (a
/// stale marker would ship billing classes without the Rust side, or the
/// reverse), so the file is rewritten/removed on every build.rs run.
fn sync_billing_variant_marker(manifest_dir: &Path) {
    let marker = manifest_dir.join("gen/android/app/omt-variant.properties");
    let billing_on = std::env::var_os("CARGO_FEATURE_BILLING").is_some();
    let current = fs::read_to_string(&marker).unwrap_or_default();
    let already_set = current.lines().any(|l| l.trim() == "play=true");
    if billing_on == already_set {
        return;
    }
    if billing_on {
        if let Some(parent) = marker.parent() {
            fs::create_dir_all(parent).expect("create gen/android/app dir");
        }
        fs::write(&marker, "play=true\n").expect("write omt-variant.properties");
    } else {
        let _ = fs::remove_file(&marker);
    }
}

fn build_bundle(terminal_html: &Path, onboarding_html: &Path) -> Vec<u8> {
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use sha2::{Digest, Sha256};
    use tar::{Builder, Header};

    let terminal_bytes = fs::read(terminal_html).expect("read terminal.html");

    // Build the file list dynamically based on which assets are present.
    let onboarding_bytes = fs::read(onboarding_html).expect("read onboarding.html");
    let mut entries: Vec<(&str, Vec<u8>)> = vec![
        ("terminal.html", terminal_bytes),
        ("onboarding.html", onboarding_bytes),
    ];

    // Build sha256 manifest.
    let mut manifest = String::new();
    for (name, bytes) in &entries {
        let hash = hex_lower(&Sha256::digest(bytes));
        manifest.push_str(&format!("{hash}  {name}\n"));
    }
    entries.push(("FILES.sha256", manifest.into_bytes()));

    let gz = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = Builder::new(gz);

    for (name, bytes) in &entries {
        let mut h = Header::new_gnu();
        h.set_size(bytes.len() as u64);
        h.set_mode(0o644);
        h.set_path(name).expect("set tar path");
        h.set_cksum();
        builder
            .append(&h, Cursor::new(bytes))
            .expect("append tar entry");
    }

    let gz = builder.into_inner().expect("finish tar builder");
    let mut buf = gz.finish().expect("finish gz encoder");
    buf.flush().expect("flush gz buffer");
    buf
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn patch_android_webview_client(manifest_dir: &Path) {
    let client_path = manifest_dir
        .join("gen/android/app/src/main/java/com/ohmyterm/mobile/generated/RustWebViewClient.kt");
    if !client_path.exists() {
        return;
    }

    let mut content = fs::read_to_string(&client_path).expect("read RustWebViewClient.kt");

    if !content.contains("override fun onReceivedSslError(") {
        if !content.contains("import android.graphics.Bitmap\n") {
            panic!(
                "unexpected RustWebViewClient.kt layout: missing android.graphics.Bitmap import"
            );
        }
        content = content.replace(
            "import android.graphics.Bitmap\n",
            "import android.graphics.Bitmap\nimport android.net.http.SslError\n",
        );
        content = content.replace(
            "import android.webkit.*\n",
            "import android.webkit.*\nimport android.webkit.SslErrorHandler\n",
        );

        let ssl_override = r#"
    override fun onReceivedSslError(
        view: WebView,
        handler: SslErrorHandler,
        error: SslError
    ) {
        if (BuildConfig.DEBUG) {
            handler.proceed()
        } else {
            super.onReceivedSslError(view, handler, error)
        }
    }

"#;

        // tauri 2.11 dropped the `companion object` block the patch used to
        // anchor on; the first override of the class body is the stable spot.
        let anchor = "    override fun shouldInterceptRequest(\n";
        if !content.contains(anchor) {
            panic!(
                "unexpected RustWebViewClient.kt layout: missing shouldInterceptRequest override"
            );
        }
        content = content.replacen(anchor, &(ssl_override.to_owned() + anchor), 1);
    }

    // Renderer-death survival (gpu diagnose omt-crash.md, 2026-09-24): with
    // no onRenderProcessGone override the WebView default kills the whole
    // app process — the "silent flash-exit" on renderer OOM kills. Return
    // true to keep the host alive and hand the dead view to MainActivity,
    // which attempts an in-place reload (a fresh renderer for the same
    // view — every restart-based alternative is emulator-tested dead, see
    // the onShellRendererGone doc).
    if !content.contains("override fun onRenderProcessGone(") {
        let render_override = r#"
    override fun onRenderProcessGone(
        view: WebView,
        detail: android.webkit.RenderProcessGoneDetail
    ): Boolean {
        android.util.Log.e(
            "RustWebViewClient",
            "renderer gone (didCrash=" + detail.didCrash() + ") — surviving, host attempts in-place reload"
        )
        (view.context as? MainActivity)?.onShellRendererGone(view)
        return true
    }

"#;
        let anchor = "    override fun shouldInterceptRequest(\n";
        if !content.contains(anchor) {
            panic!(
                "unexpected RustWebViewClient.kt layout: missing shouldInterceptRequest override"
            );
        }
        content = content.replacen(anchor, &(render_override.to_owned() + anchor), 1);
    }

    // Two layers composed into one replacement on the tauri 2.11 template
    // body (`Rust.onPageLoaded((view as RustWebView).id, url)`): refresh the
    // shell layout, and report load completion to MainActivity so the Back
    // handler can tell a finished terminal (success) from a stuck white-screen
    // load (failure). Idempotent on onShellPageFinished.
    let on_page_finished_old = r#"    override fun onPageFinished(view: WebView, url: String) {
        Rust.onPageLoaded((view as RustWebView).id, url)
    }
"#;
    let on_page_finished_new = r#"    override fun onPageFinished(view: WebView, url: String) {
        Rust.onPageLoaded((view as RustWebView).id, url)
        (view.context as? MainActivity)?.refreshAndroidShellLayout()
        (view.context as? MainActivity)?.onShellPageFinished(url)
    }
"#;
    if !content.contains("onShellPageFinished") {
        if content.contains(on_page_finished_old) {
            content = content.replace(on_page_finished_old, on_page_finished_new);
        } else if content.contains("override fun onPageFinished(") {
            panic!("unexpected RustWebViewClient.kt layout: missing expected onPageFinished body");
        } else {
            panic!("unexpected RustWebViewClient.kt layout: missing onPageFinished override");
        }
    }

    // Report page starts too, so a re-navigation clears the "loaded" flag
    // before the next onPageFinished fires. Idempotent on onShellPageStarted.
    let on_page_started_old = r#"    override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
        currentUrl = url
        if (interceptedState[url] == false) {
            val webView = view as RustWebView
            for (script in webView.initScripts) {
                view.evaluateJavascript(script, null)
            }
        }
        return Rust.onPageLoading((view as RustWebView).id, url)
    }
"#;
    let on_page_started_new = r#"    override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
        currentUrl = url
        if (interceptedState[url] == false) {
            val webView = view as RustWebView
            for (script in webView.initScripts) {
                view.evaluateJavascript(script, null)
            }
        }
        Rust.onPageLoading((view as RustWebView).id, url)
        (view.context as? MainActivity)?.onShellPageStarted(url)
    }
"#;
    if !content.contains("onShellPageStarted") {
        if content.contains(on_page_started_old) {
            content = content.replace(on_page_started_old, on_page_started_new);
        } else if content.contains("override fun onPageStarted(") {
            panic!("unexpected RustWebViewClient.kt layout: missing expected onPageStarted body");
        } else {
            panic!("unexpected RustWebViewClient.kt layout: missing onPageStarted override");
        }
    }

    patch_external_app_launch(&mut content);
    patch_media_range_stream(&mut content);

    fs::write(&client_path, content).expect("write RustWebViewClient.kt");
}
