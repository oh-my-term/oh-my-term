fn main() {
    // RUSTSEC-2026-0620: Dalek 4.1.3 builds its affected AVX-512 backend
    // only for x86_64 when the compiler's nightly cfg is enabled.
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") {
        let compiler = rustc_version::version_meta().expect("detect Rust compiler channel");
        assert!(
            compiler.channel != rustc_version::Channel::Nightly
                && std::env::var_os("CARGO_CFG_NIGHTLY").is_none(),
            "use stable Rust without --cfg nightly for x86_64 (RUSTSEC-2026-0620)"
        );
    }
    println!("cargo:rerun-if-env-changed=OMT_CLIENT_VERSION");
    println!("cargo:rerun-if-changed=../../proto/omt_v3.proto");
    prost_build::Config::new()
        .compile_protos(&["../../proto/omt_v3.proto"], &["../../proto/"])
        .expect("Failed to compile proto/omt_v3.proto");
}
