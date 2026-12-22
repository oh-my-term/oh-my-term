use omtc_lib::config::{ClientConfig, WsProxyMode};
use std::{collections::HashMap, process::Command};

type Vars = HashMap<String, String>;
const KEYS: &[&str] = &[
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "npm_config_proxy",
    "npm_config_https_proxy",
    "omtc_ws_proxy",
];

pub(crate) fn is_proxy_key(key: &str) -> bool {
    KEYS.iter().any(|k| k.eq_ignore_ascii_case(key))
}

#[cfg(unix)]
fn shell_env() -> Vars {
    static ENV: std::sync::OnceLock<Vars> = std::sync::OnceLock::new();
    ENV.get_or_init(|| {
        let script = r#"
            printf '__OMT_ENV_BEGIN__'
            for k in HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY OMTC_WS_PROXY http_proxy https_proxy all_proxy no_proxy; do
                if v=$(/usr/bin/printenv "$k"); then printf '%s=%s\n' "$k" "$v"; fi
            done
            printf '__OMT_ENV_END__'
        "#;
        crate::acp_registry::probe_shell("-ic", script)
            .unwrap_or_default()
            .lines()
            .filter_map(|s| s.split_once('='))
            .map(|(k,v)| (k.to_owned(),v.to_owned()))
            .collect()
    }).clone()
}
#[cfg(not(unix))]
fn shell_env() -> Vars {
    Vars::new()
}

#[derive(Default)]
struct Route {
    http: Option<String>,
    https: Option<String>,
    all: Option<String>,
    bypass: String,
}

fn value(vars: &Vars, key: &str) -> Option<String> {
    vars.get(key)
        .or_else(|| vars.get(&key.to_ascii_uppercase()))
        .filter(|v| !v.trim().is_empty())
        .cloned()
}

impl Route {
    fn resolve(
        config: &ClientConfig,
        enabled: bool,
        sources: &[Vars],
        fallback: impl FnOnce() -> Vars,
    ) -> Self {
        if !enabled || matches!(config.ws_proxy_mode, Some(WsProxyMode::None)) {
            return Self::default();
        }
        let fixed = match config.ws_proxy_mode {
            Some(WsProxyMode::Custom) | None => {
                config.ws_proxy_url.clone().filter(|s| !s.trim().is_empty())
            }
            _ => None,
        };
        let get = |key: &str| sources.iter().find_map(|v| value(v, key));
        let has_proxy = |v: &&Vars| {
            KEYS.iter()
                .any(|k| *k != "no_proxy" && value(v, k).is_some())
        };
        let vars = sources.iter().find(has_proxy).cloned().unwrap_or_else(|| {
            if fixed.is_none() {
                fallback()
            } else {
                Vars::new()
            }
        });
        let fixed = fixed.or_else(|| value(&vars, "omtc_ws_proxy"));
        let all = fixed.clone().or_else(|| value(&vars, "all_proxy"));
        let http = fixed
            .clone()
            .or_else(|| value(&vars, "http_proxy"))
            .or_else(|| value(&vars, "npm_config_proxy"));
        let https = fixed
            .or_else(|| value(&vars, "https_proxy"))
            .or_else(|| value(&vars, "npm_config_https_proxy"));
        let bypass = get("no_proxy")
            .or_else(|| value(&vars, "no_proxy"))
            .unwrap_or_default();
        Self {
            http: http
                .clone()
                .or_else(|| all.clone())
                .or_else(|| https.clone()),
            https: https.or_else(|| all.clone()).or(http),
            all,
            bypass: format!("localhost,127.0.0.1,::1,{bypass}")
                .trim_end_matches(',')
                .to_owned(),
        }
    }

    fn load(agent: &str, cmd: Option<&Command>) -> Self {
        let agent = if agent == "claude-code" {
            "claude"
        } else {
            agent
        };
        let path = ClientConfig::default_config_path();
        let policy = crate::acp_policy::read_acp_policy_at(&path.with_file_name("acp-policy.json"));
        let enabled = policy.agent_proxy.get(agent).copied().unwrap_or(true);
        let config = ClientConfig::load_or_absent(&path).unwrap_or_default();
        let mut process = Vars::new();
        for key in KEYS {
            for k in [key.to_string(), key.to_ascii_uppercase()] {
                if let Ok(v) = std::env::var(&k) {
                    process.insert(k, v);
                }
            }
        }
        let explicit = cmd
            .into_iter()
            .flat_map(|c| c.get_envs())
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned())))
            .filter(|(k, _)| is_proxy_key(k))
            .collect();
        Self::resolve(
            &config,
            enabled,
            &[explicit, crate::acp_registry::builtin_env(agent), process],
            shell_env,
        )
    }

    fn apply(&self, cmd: &mut Command) {
        for key in KEYS {
            let route = match *key {
                "http_proxy" | "npm_config_proxy" => self.http.as_ref(),
                "https_proxy" | "npm_config_https_proxy" => self.https.as_ref(),
                "all_proxy" => self.all.as_ref(),
                "no_proxy" if !self.bypass.is_empty() => Some(&self.bypass),
                _ => None,
            };
            for k in [key.to_string(), key.to_ascii_uppercase()] {
                if let Some(v) = route {
                    cmd.env(k, v);
                } else {
                    cmd.env_remove(k);
                }
            }
        }
    }
}

pub(crate) fn apply(cmd: &mut Command, agent: &str) {
    Route::load(agent, Some(cmd)).apply(cmd);
}

pub(crate) fn client(
    agent: &str,
    builder: reqwest::ClientBuilder,
) -> Result<reqwest::Client, String> {
    let route = Route::load(agent, None);
    route.client(builder)
}

impl Route {
    fn client(&self, builder: reqwest::ClientBuilder) -> Result<reqwest::Client, String> {
        let mut builder = builder.no_proxy();
        for proxy in [
            self.http.as_deref().map(reqwest::Proxy::http),
            self.https.as_deref().map(reqwest::Proxy::https),
        ]
        .into_iter()
        .flatten()
        {
            let proxy = proxy.map_err(|_| "Invalid agent proxy URL")?;
            builder = builder.proxy(proxy.no_proxy(reqwest::NoProxy::from_string(&self.bypass)));
        }
        builder
            .build()
            .map_err(|_| "Cannot initialize agent HTTP client".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn precedence_and_direct() {
        let mut cfg = ClientConfig::default();
        let vars = Vars::from([
            ("http_proxy".into(), "http://env.test".into()),
            ("NO_PROXY".into(), "example.org".into()),
        ]);
        let shell = || Vars::from([("HTTPS_PROXY".into(), "http://shell.test".into())]);
        assert_eq!(
            Route::resolve(&cfg, true, &[], shell).https.as_deref(),
            Some("http://shell.test")
        );
        assert_eq!(
            Route::resolve(&cfg, true, std::slice::from_ref(&vars), shell)
                .https
                .as_deref(),
            Some("http://env.test")
        );
        cfg.ws_proxy_mode = Some(WsProxyMode::Custom);
        cfg.ws_proxy_url = Some("http://fixed.test".into());
        let route = Route::resolve(&cfg, true, &[vars], shell);
        assert_eq!(route.https, cfg.ws_proxy_url);
        assert!(route.bypass.contains("127.0.0.1") && route.bypass.contains("example.org"));
        let mut cmd = Command::new("test");
        route.apply(&mut cmd);
        Route::resolve(&cfg, false, &[], shell).apply(&mut cmd);
        assert!(cmd.get_envs().all(|(_, v)| v.is_none()));
        cfg.ws_proxy_mode = Some(WsProxyMode::None);
        assert!(Route::resolve(&cfg, true, &[], shell).https.is_none());
    }

    #[tokio::test]
    async fn forwards_only_external_requests_to_configured_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let vars = Vars::from([(
            "http_proxy".into(),
            format!("http://{}", proxy.local_addr().unwrap()),
        )]);
        let client = Route::resolve(&ClientConfig::default(), true, &[vars], Vars::new)
            .client(reqwest::Client::builder().timeout(std::time::Duration::from_secs(3)))
            .unwrap();
        let local_url = format!("http://{}/", local.local_addr().unwrap());
        let serve = |listener: TcpListener| async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 1024];
            let size = conn.read(&mut bytes).await.unwrap();
            conn.write_all(
                b"HTTP/1.1 204 No Content
Connection: close

",
            )
            .await
            .unwrap();
            String::from_utf8_lossy(&bytes[..size]).to_string()
        };
        let proxy = tokio::spawn(serve(proxy));
        let local = tokio::spawn(serve(local));
        client.get("http://provider.invalid/").send().await.unwrap();
        client.get(local_url).send().await.unwrap();
        assert!(
            proxy
                .await
                .unwrap()
                .starts_with("GET http://provider.invalid/ ")
        );
        assert!(local.await.unwrap().starts_with("GET / "));
    }
}
