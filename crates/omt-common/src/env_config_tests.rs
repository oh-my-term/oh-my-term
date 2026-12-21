use super::env_config::{EnvConfig, Registry, load_env, load_registry};
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn registry_parses_two_environments() {
    let r: Registry = load_registry(&fixture("registry.toml")).unwrap();
    assert_eq!(r.version, 2);
    assert_eq!(r.environments.len(), 2);
    let names: Vec<_> = r.environments.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["prod/prod-host", "test/test-host"]);
    let families: Vec<_> = r.environments.iter().map(|e| e.family.as_str()).collect();
    assert_eq!(families, vec!["prod", "test"]);
}

#[test]
fn env_config_prod_parses() {
    let c: EnvConfig = load_env(&fixture("prod.toml")).unwrap();
    assert_eq!(c.deployment.role, "production");
    assert_eq!(c.nginx.url_prefix, "/omt-prod");
    assert_eq!(c.omts.server_url, "https://example.com");
    assert!(!c.omts.enable_test_auth);
    // Deviation from plan's literal fixture values: per user-global rule we avoid
    // real hostnames in committed artifacts. Behaviour asserted is identical.
    assert_eq!(
        c.oauth
            .as_ref()
            .unwrap()
            .feishu
            .as_ref()
            .unwrap()
            .redirect_uri,
        "https://example.com/omt-prod/auth/callback"
    );
    assert_eq!(c.base_url(), "https://example.com/omt-prod");
}

#[test]
fn env_config_test_parses_with_clients() {
    let c: EnvConfig = load_env(&fixture("test.toml")).unwrap();
    assert_eq!(c.deployment.role, "testing");
    assert!(c.deployment.reboot_allowed);
    assert_eq!(c.nginx.url_prefix, "/omt");
    assert!(c.omts.enable_test_auth);
    let linux = c.clients.as_ref().unwrap().linux.as_ref().unwrap();
    assert_eq!(linux.user, "omt");
    assert_eq!(linux.host, "test-host.example.com");
    assert_eq!(linux.device_name.as_deref(), Some("test-host"));
    assert_eq!(linux.device_id.as_deref(), Some("device-test-1"));
}

#[test]
fn url_prefix_must_start_with_slash() {
    let bad = r#"
[deployment]
role = "production"
ssh_host = "x"
ssh_user = "x"
deploy_path = "/x"
reboot_allowed = false
[nginx]
mode = "shared"
root = "/x"
domain = "x"
url_prefix = "omt-prod"
public_url = "https://x"
tls = "existing"
[omts]
container_name = "x"
listen = "127.0.0.1:1"
db_path = "/x"
server_url = "https://x"
url_prefix = "omt-prod"
enable_test_auth = false
    "#;
    // Structure parses fine; validation catches the missing leading slash.
    let c: EnvConfig = toml::from_str(bad).unwrap();
    let err = c.validate().unwrap_err();
    assert!(
        err.to_string().contains("url_prefix must start with '/'"),
        "unexpected error: {err}"
    );
}

#[test]
fn url_prefix_must_not_end_with_slash() {
    let bad = r#"
[deployment]
role = "production"
ssh_host = "x"
ssh_user = "x"
deploy_path = "/x"
reboot_allowed = false
[nginx]
mode = "shared"
root = "/x"
domain = "x"
url_prefix = "/omt-prod/"
public_url = "https://x"
tls = "existing"
[omts]
container_name = "x"
listen = "127.0.0.1:1"
db_path = "/x"
server_url = "https://x"
url_prefix = "/omt-prod/"
enable_test_auth = false
    "#;
    let c: EnvConfig = toml::from_str(bad).unwrap();
    let err = c.validate().unwrap_err();
    assert!(
        err.to_string().contains("url_prefix must not end with '/'"),
        "unexpected error: {err}"
    );
}

#[test]
fn omts_trust_proxy_defaults_false() {
    // Minimal valid config that omits `trust_proxy` entirely — the
    // `#[serde(default)]` must make it false (safe default).
    let toml = r#"
[deployment]
role = "production"
ssh_host = "x"
ssh_user = "x"
deploy_path = "/x"
reboot_allowed = false
[nginx]
mode = "shared"
root = "/x"
domain = "x"
url_prefix = "/omt"
public_url = "https://x"
tls = "existing"
[omts]
container_name = "x"
listen = "127.0.0.1:1"
db_path = "/x"
server_url = "https://x"
url_prefix = "/omt"
enable_test_auth = false
    "#;
    let c: EnvConfig = toml::from_str(toml).unwrap();
    assert!(!c.omts.trust_proxy);
}

#[test]
fn omts_trust_proxy_reads_true_from_prod_fixture() {
    let c: EnvConfig = load_env(&fixture("prod.toml")).unwrap();
    assert!(c.omts.trust_proxy, "prod fixture must enable trust_proxy");
}

#[test]
fn omts_metrics_allow_cidrs_reads_string_list() {
    let toml = r#"
[deployment]
role = "production"
ssh_host = "x"
ssh_user = "x"
deploy_path = "/x"
reboot_allowed = false
[nginx]
mode = "shared"
root = "/x"
domain = "x"
url_prefix = "/omt"
public_url = "https://x"
tls = "existing"
[omts]
container_name = "x"
listen = "127.0.0.1:1"
db_path = "/x"
server_url = "https://x"
url_prefix = "/omt"
enable_test_auth = false
metrics_allow_cidrs = ["127.0.0.1/32", "10.0.0.0/8"]
    "#;
    let c: EnvConfig = toml::from_str(toml).unwrap();
    assert_eq!(
        c.omts.metrics_allow_cidrs.as_deref(),
        Some(&["127.0.0.1/32".to_string(), "10.0.0.0/8".to_string()][..])
    );
}

#[test]
fn nginx_and_omts_url_prefix_must_match() {
    let bad = r#"
[deployment]
role = "production"
ssh_host = "x"
ssh_user = "x"
deploy_path = "/x"
reboot_allowed = false
[nginx]
mode = "shared"
root = "/x"
domain = "x"
url_prefix = "/a"
public_url = "https://x"
tls = "existing"
[omts]
container_name = "x"
listen = "127.0.0.1:1"
db_path = "/x"
server_url = "https://x"
url_prefix = "/b"
enable_test_auth = false
    "#;
    let c: EnvConfig = toml::from_str(bad).unwrap();
    let err = c.validate().unwrap_err();
    assert!(
        err.to_string().contains("must equal omts.url_prefix"),
        "unexpected error: {err}"
    );
}
