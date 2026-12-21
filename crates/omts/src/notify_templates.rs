//! Signed Feishu notification templates.
//!
//! ## On-disk format
//!
//! Each template ships as two files in `crates/omts/templates/feishu/`:
//!
//! * `<id>.json` — the template document (UTF-8 JSON, NFC-normalized)
//! * `<id>.json.sig` — 64-byte raw Ed25519 signature over the *exact* bytes
//!   of `<id>.json` (not over a canonical re-serialization).
//!
//! Both files are embedded into the binary at build time via `include_bytes!`
//! (see `TemplateRegistry::load_builtin`). Runtime mutation is forbidden.
//!
//! ## JSON schema
//!
//! ```json
//! {
//!   "id": "rate_limit",
//!   "allow_hyperlinks": false,
//!   "params": [
//!     {"name": "device_name", "kind": "free_text"},
//!     {"name": "source_ip",   "kind": "domain_like"},
//!     {"name": "action",      "kind": "free_text"},
//!     {"name": "current_rate","kind": "free_text"}
//!   ],
//!   "body": "[Oh My Term] Rate limit hit\nDevice: {device_name}\nIP: {source_ip}\nAction: {action}\nRate: {current_rate} req/min"
//! }
//! ```
//!
//! ## Signing key
//!
//! The trust root is `TEMPLATE_SIGNING_PUBKEY` in this module — a 32-byte
//! Ed25519 public key baked into the `omts` binary at build time. Rotation
//! requires a new server release; a compromised `omts` process cannot swap
//! the key because it is a `const`, not read from disk.
//!
//! ## Rendering rules
//!
//! 1. For every placeholder `{name}` in `body`, look up the matching param.
//! 2. If `kind == DomainLike`: assert `regex ^[A-Za-z0-9._\-]+$`. Reject on
//!    mismatch — this kills Unicode homoglyphs (Greek omicron U+03BF, Cyrillic
//!    a U+0430, etc.) because they are not in the ASCII class.
//! 3. If `kind == FreeText`: run `scrub_urls` which replaces any
//!    `https?://\S+` with `[link removed]` before substitution.
//! 4. If the template has `allow_hyperlinks == false` (the default), reject
//!    any param whose rendered value still contains `http://` / `https://`.
//! 5. Append the constant footer (see `FOOTER`).
//!
//! Any rejection returns `RenderError` without calling the webhook — fail-loud.

pub const TEMPLATE_SIGNING_PUBKEY: [u8; 32] = [
    0xe9, 0x57, 0xfc, 0x25, 0x2d, 0x8a, 0x68, 0x7c, 0x3c, 0x3c, 0x70, 0x34, 0x7b, 0x85, 0x8e, 0x98,
    0x53, 0x48, 0x54, 0xfa, 0x7b, 0xad, 0x8a, 0x42, 0x3d, 0x92, 0x91, 0x7e, 0xe7, 0xe8, 0xa9, 0xf0,
];

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Spec §6.5 — verbatim footer appended to every rendered message.
pub const FOOTER: &str = "\n\nOMT notifications never ask you to click external links. If you see one, your server may be compromised.";

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("unknown template: {0}")]
    UnknownTemplate(String),
    #[error("missing required param: {0}")]
    MissingParam(String),
    #[error("param {name} (domain-like) contains non-ASCII or forbidden characters: {value:?}")]
    NonAsciiDomain { name: String, value: String },
    #[error("param {name} still contained a hyperlink after scrub (template does not opt in)")]
    UnexpectedHyperlink { name: String },
}

fn domain_regex() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9._\-]+$").expect("static regex"))
}

fn url_scrub_regex() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    // Match http:// or https:// followed by any non-whitespace.
    R.get_or_init(|| Regex::new(r"https?://\S+").expect("static regex"))
}

pub fn scrub_urls(input: &str) -> String {
    url_scrub_regex()
        .replace_all(input, "[link removed]")
        .into_owned()
}

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("invalid signature on template")]
    BadSignature,
    #[error("malformed JSON: {0}")]
    BadJson(#[from] serde_json::Error),
    #[error("duplicate template id: {0}")]
    Duplicate(String),
    #[error("malformed signature file (expected 64 bytes, got {0})")]
    BadSignatureLen(usize),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    FreeText,
    DomainLike,
}

#[derive(Debug, Deserialize)]
pub struct ParamSpec {
    pub name: String,
    pub kind: ParamKind,
}

#[derive(Debug, Deserialize)]
pub struct Template {
    pub id: String,
    pub allow_hyperlinks: bool,
    pub params: Vec<ParamSpec>,
    pub body: String,
}

impl Template {
    pub fn from_bytes(json: &[u8], sig: &[u8]) -> Result<Self, TemplateError> {
        if sig.len() != 64 {
            return Err(TemplateError::BadSignatureLen(sig.len()));
        }
        let vk = VerifyingKey::from_bytes(&TEMPLATE_SIGNING_PUBKEY)
            .expect("compile-time-pinned pubkey must be valid");
        let signature = Signature::from_slice(sig).map_err(|_| TemplateError::BadSignature)?;
        vk.verify(json, &signature)
            .map_err(|_| TemplateError::BadSignature)?;
        let t: Template = serde_json::from_slice(json)?;
        Ok(t)
    }
}

pub struct TemplateRegistry {
    templates: HashMap<String, Template>,
}

impl TemplateRegistry {
    pub fn load_builtin() -> Result<Self, TemplateError> {
        let mut templates = HashMap::new();
        // One entry per template. Add new (json, sig) pairs here at build time.
        // Every template is signed by the offline operator key whose public
        // half is pinned in `TEMPLATE_SIGNING_PUBKEY`. Signatures are verified
        // at load time by `Template::from_bytes` — startup aborts on mismatch.
        let entries: &[(&[u8], &[u8])] = &[
            (
                include_bytes!("../templates/feishu/rate_limit.json"),
                include_bytes!("../templates/feishu/rate_limit.json.sig"),
            ),
            (
                include_bytes!("../templates/feishu/device_registered.json"),
                include_bytes!("../templates/feishu/device_registered.json.sig"),
            ),
            (
                include_bytes!("../templates/feishu/auth_failure.json"),
                include_bytes!("../templates/feishu/auth_failure.json.sig"),
            ),
            (
                include_bytes!("../templates/feishu/oauth_linked.json"),
                include_bytes!("../templates/feishu/oauth_linked.json.sig"),
            ),
        ];
        for (json, sig) in entries {
            let t = Template::from_bytes(json, sig)?;
            let id = t.id.clone();
            if templates.insert(id.clone(), t).is_some() {
                return Err(TemplateError::Duplicate(id));
            }
        }
        Ok(Self { templates })
    }

    pub fn get(&self, id: &str) -> Option<&Template> {
        self.templates.get(id)
    }

    /// Render a signed template by id with the supplied params.
    ///
    /// - domain-like params must match `^[A-Za-z0-9._\-]+$` (rejects homoglyphs)
    /// - free-text params are scrubbed of `http(s)://` URLs
    /// - if the template does not set `allow_hyperlinks: true`, any remaining
    ///   hyperlink after scrub is an error
    /// - spec §6.5 footer is appended verbatim
    pub fn render(
        &self,
        id: &str,
        params: &HashMap<String, String>,
    ) -> Result<String, RenderError> {
        let t = self
            .get(id)
            .ok_or_else(|| RenderError::UnknownTemplate(id.into()))?;
        let mut body = t.body.clone();
        for spec in &t.params {
            let raw = params
                .get(&spec.name)
                .ok_or_else(|| RenderError::MissingParam(spec.name.clone()))?;
            let rendered = match spec.kind {
                ParamKind::DomainLike => {
                    if !domain_regex().is_match(raw) {
                        return Err(RenderError::NonAsciiDomain {
                            name: spec.name.clone(),
                            value: raw.clone(),
                        });
                    }
                    raw.clone()
                }
                ParamKind::FreeText => {
                    let scrubbed = scrub_urls(raw);
                    if !t.allow_hyperlinks
                        && (scrubbed.contains("http://") || scrubbed.contains("https://"))
                    {
                        return Err(RenderError::UnexpectedHyperlink {
                            name: spec.name.clone(),
                        });
                    }
                    scrubbed
                }
            };
            let placeholder = format!("{{{}}}", spec.name);
            body = body.replace(&placeholder, &rendered);
        }
        body.push_str(FOOTER);
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap as TestMap;

    fn render(
        reg: &TemplateRegistry,
        id: &str,
        params: &[(&str, &str)],
    ) -> Result<String, RenderError> {
        let mut map: TestMap<String, String> = TestMap::new();
        for (k, v) in params {
            map.insert((*k).into(), (*v).into());
        }
        reg.render(id, &map)
    }

    #[test]
    fn render_unknown_template_rejected() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let err = render(&reg, "no_such_template", &[]).unwrap_err();
        assert!(
            matches!(err, RenderError::UnknownTemplate(_)),
            "got {:?}",
            err
        );
    }

    #[test]
    fn render_rate_limit_happy_path_appends_footer() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let out = render(
            &reg,
            "rate_limit",
            &[
                ("device_name", "laptop-robin"),
                ("source_ip", "10.0.0.5"),
                ("action", "login"),
                ("current_rate", "42"),
            ],
        )
        .unwrap();
        assert!(out.contains("Device: laptop-robin"));
        assert!(out.contains("IP: 10.0.0.5"));
        assert!(out.contains("Rate: 42 req/min"));
        assert!(
            out.ends_with(FOOTER),
            "body must end with footer, got:\n{out}"
        );
    }

    #[test]
    fn render_domain_like_rejects_greek_omicron_homoglyph() {
        // Real Unicode: 'prοd-server.example.com' where the 3rd char is U+03BF
        // GREEK SMALL LETTER OMICRON, visually indistinguishable from ASCII 'o' U+006F.
        let reg = TemplateRegistry::load_builtin().unwrap();
        let latin_ok = render(
            &reg,
            "rate_limit",
            &[
                ("device_name", "dev"),
                ("source_ip", "prod-server.example.com"),
                ("action", "login"),
                ("current_rate", "1"),
            ],
        );
        assert!(latin_ok.is_ok(), "pure ASCII must render");

        let homoglyph = "pr\u{03BF}d-server.example.com"; // Greek omicron U+03BF
        assert_ne!(
            homoglyph, "prod-server.example.com",
            "sanity: Unicode != ASCII"
        );
        let err = render(
            &reg,
            "rate_limit",
            &[
                ("device_name", "dev"),
                ("source_ip", homoglyph),
                ("action", "login"),
                ("current_rate", "1"),
            ],
        )
        .unwrap_err();
        assert!(
            matches!(err, RenderError::NonAsciiDomain { .. }),
            "got {:?}",
            err
        );
    }

    #[test]
    fn render_domain_like_rejects_cyrillic_a_homoglyph() {
        // Cyrillic small letter 'а' (U+0430) vs ASCII 'a' (U+0061) — same glyph.
        let reg = TemplateRegistry::load_builtin().unwrap();
        let spoof = "ex\u{0430}mple.com"; // 'exаmple.com' with Cyrillic а
        assert_ne!(spoof, "example.com");
        let err = render(
            &reg,
            "rate_limit",
            &[
                ("device_name", "dev"),
                ("source_ip", spoof),
                ("action", "login"),
                ("current_rate", "1"),
            ],
        )
        .unwrap_err();
        assert!(
            matches!(err, RenderError::NonAsciiDomain { .. }),
            "got {:?}",
            err
        );
    }

    #[test]
    fn render_free_text_scrubs_http_and_https_urls() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let out = render(
            &reg,
            "rate_limit",
            &[
                ("device_name", "see http://evil.example/login now"),
                ("source_ip", "10.0.0.5"),
                ("action", "see https://also-bad.example"),
                ("current_rate", "1"),
            ],
        )
        .unwrap();
        assert!(
            !out.contains("http://"),
            "http:// must be scrubbed, body was:\n{out}"
        );
        assert!(
            !out.contains("https://"),
            "https:// must be scrubbed, body was:\n{out}"
        );
        assert!(
            out.contains("[link removed]"),
            "expected scrubbed placeholder, body was:\n{out}"
        );
    }

    #[test]
    fn render_missing_param_rejected() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let err = render(
            &reg,
            "rate_limit",
            &[
                ("device_name", "dev"),
                ("action", "login"),
                ("current_rate", "1"),
            ],
        )
        .unwrap_err();
        assert!(
            matches!(err, RenderError::MissingParam(ref s) if s == "source_ip"),
            "got {:?}",
            err
        );
    }

    #[test]
    fn render_domain_like_rejects_embedded_url_chars() {
        // Even pure-ASCII, the domain-like class forbids `/`, `:`, `?` etc.
        let reg = TemplateRegistry::load_builtin().unwrap();
        let err = render(
            &reg,
            "rate_limit",
            &[
                ("device_name", "dev"),
                ("source_ip", "https://evil/"),
                ("action", "login"),
                ("current_rate", "1"),
            ],
        )
        .unwrap_err();
        assert!(
            matches!(err, RenderError::NonAsciiDomain { .. }),
            "got {:?}",
            err
        );
    }

    #[test]
    fn load_builtin_accepts_signed_rate_limit() {
        let reg = TemplateRegistry::load_builtin().expect("builtin templates must load");
        let t = reg.get("rate_limit").expect("rate_limit template present");
        assert_eq!(t.id, "rate_limit");
        assert!(!t.allow_hyperlinks);
        assert_eq!(t.params.len(), 4);
    }

    #[test]
    fn load_builtin_rejects_tampered_template() {
        // Simulate a tampered template via the `from_bytes` helper.
        let good = include_bytes!("../templates/feishu/rate_limit.json");
        let good_sig = include_bytes!("../templates/feishu/rate_limit.json.sig");
        let mut tampered = good.to_vec();
        // Flip one byte in the body
        let idx = tampered.iter().position(|&b| b == b'[').unwrap();
        tampered[idx] = b'('; // was '[Oh My Term]' — now '(Oh My Term]'
        let err = Template::from_bytes(&tampered, good_sig).unwrap_err();
        assert!(matches!(err, TemplateError::BadSignature), "got {:?}", err);
    }

    #[test]
    fn get_unknown_template_returns_none() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        assert!(reg.get("does_not_exist").is_none());
    }

    // --- Coverage for the extended template set. All homoglyph vectors use
    //     Unicode escapes — raw confusable glyphs are never committed.

    #[test]
    fn load_builtin_accepts_all_four_templates() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        for id in [
            "rate_limit",
            "device_registered",
            "auth_failure",
            "oauth_linked",
        ] {
            let t = reg.get(id).unwrap_or_else(|| panic!("missing: {id}"));
            assert_eq!(t.id, id);
            assert!(
                !t.allow_hyperlinks,
                "{id} must default to allow_hyperlinks=false"
            );
        }
    }

    #[test]
    fn render_device_registered_happy_path_appends_footer() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let out = render(
            &reg,
            "device_registered",
            &[
                ("device_name", "laptop-robin"),
                ("source_ip", "10.0.0.5"),
                ("user_name", "admin"),
            ],
        )
        .unwrap();
        assert!(out.contains("Device: laptop-robin"));
        assert!(out.contains("Registered by: admin"));
        assert!(out.contains("From: 10.0.0.5"));
        assert!(out.ends_with(FOOTER));
    }

    #[test]
    fn render_device_registered_rejects_homoglyph_source_ip() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let spoof = "pr\u{043E}d.example.com"; // Cyrillic 'о' U+043E
        assert_ne!(spoof, "prod.example.com");
        let err = render(
            &reg,
            "device_registered",
            &[
                ("device_name", "dev"),
                ("source_ip", spoof),
                ("user_name", "admin"),
            ],
        )
        .unwrap_err();
        assert!(
            matches!(err, RenderError::NonAsciiDomain { .. }),
            "got {:?}",
            err
        );
    }

    #[test]
    fn render_auth_failure_scrubs_http_urls_in_free_text() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let out = render(
            &reg,
            "auth_failure",
            &[
                ("username", "visit http://evil.example/pwn"),
                ("source_ip", "10.0.0.5"),
                ("reason", "bad password see https://also-bad.example"),
                ("attempt_count", "3"),
            ],
        )
        .unwrap();
        assert!(!out.contains("http://"));
        assert!(!out.contains("https://"));
        assert!(out.contains("[link removed]"));
        assert!(out.ends_with(FOOTER));
    }

    #[test]
    fn render_auth_failure_rejects_non_ascii_source_ip() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let spoof = "g\u{03BF}ogle.com"; // Greek omicron U+03BF
        let err = render(
            &reg,
            "auth_failure",
            &[
                ("username", "root"),
                ("source_ip", spoof),
                ("reason", "wrong password"),
                ("attempt_count", "3"),
            ],
        )
        .unwrap_err();
        assert!(
            matches!(err, RenderError::NonAsciiDomain { .. }),
            "got {:?}",
            err
        );
    }

    #[test]
    fn render_oauth_linked_rejects_provider_homoglyph() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let spoof_provider = "feish\u{0430}"; // Cyrillic 'а' U+0430
        assert_ne!(spoof_provider, "feisha");
        let err = render(
            &reg,
            "oauth_linked",
            &[
                ("provider", spoof_provider),
                ("user_name", "admin"),
                ("external_user_id", "ou_abc123"),
                ("source_ip", "10.0.0.5"),
            ],
        )
        .unwrap_err();
        assert!(
            matches!(err, RenderError::NonAsciiDomain { .. }),
            "got {:?}",
            err
        );
    }

    #[test]
    fn render_oauth_linked_happy_path_with_underscores_in_external_id() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let out = render(
            &reg,
            "oauth_linked",
            &[
                ("provider", "feishu"),
                ("user_name", "admin"),
                ("external_user_id", "ou_abc_123"),
                ("source_ip", "10.0.0.5"),
            ],
        )
        .unwrap();
        assert!(out.contains("Provider: feishu"));
        assert!(out.contains("External ID: ou_abc_123"));
        assert!(out.ends_with(FOOTER));
    }

    #[test]
    fn render_oauth_linked_free_text_scrubs_url_in_user_name() {
        let reg = TemplateRegistry::load_builtin().unwrap();
        let out = render(
            &reg,
            "oauth_linked",
            &[
                ("provider", "feishu"),
                ("user_name", "click https://evil.example/here"),
                ("external_user_id", "ou_abc"),
                ("source_ip", "10.0.0.5"),
            ],
        )
        .unwrap();
        assert!(!out.contains("https://"));
        assert!(out.contains("[link removed]"));
    }

    // --- Dynamic signing tests: synthesize (json, sig) with a throwaway key
    //     and prove `Template::from_bytes` rejects — the trust root really is
    //     `TEMPLATE_SIGNING_PUBKEY`, not any random key supplied at runtime.

    #[test]
    fn from_bytes_rejects_signature_made_with_wrong_key() {
        use ed25519_dalek::{Signer, SigningKey};

        // Deterministic test key (NOT the pinned `TEMPLATE_SIGNING_PUBKEY`).
        // Bytes are arbitrary — chosen to be obviously-test material.
        let seed: [u8; 32] = *b"omt-template-sig-unit-test-seed!";
        let sk = SigningKey::from_bytes(&seed);
        // Sanity: the test key really is *not* the production pubkey.
        assert_ne!(sk.verifying_key().to_bytes(), TEMPLATE_SIGNING_PUBKEY);

        let json = br#"{"id":"evil","allow_hyperlinks":false,"params":[],"body":"pwn"}"#;
        let sig = sk.sign(json).to_bytes();
        let err = Template::from_bytes(json, &sig).unwrap_err();
        assert!(matches!(err, TemplateError::BadSignature), "got {:?}", err);
    }

    #[test]
    fn from_bytes_rejects_short_signature() {
        let err = Template::from_bytes(b"{}", &[0u8; 32]).unwrap_err();
        assert!(
            matches!(err, TemplateError::BadSignatureLen(32)),
            "got {:?}",
            err
        );
    }
}
