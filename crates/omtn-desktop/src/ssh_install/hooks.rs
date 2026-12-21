use super::*;

pub(super) struct DesktopHooks {
    pub(super) app: tauri::AppHandle,
    pub(super) channel: Channel<serde_json::Value>,
    pub(super) cancel: Arc<AtomicBool>,
    /// v2 wizard session id — credentials accepted during this
    /// probe/run become reusable inside the session. `None` = legacy
    /// caller: every hop asks the window afresh (the v1 behaviour).
    pub(super) session: Option<String>,
    /// Connection-params fingerprint of the session (see
    /// [`probe_params_key`]); a pending credential may only be cached
    /// into a session whose params still match.
    pub(super) params_key: String,
    /// Window-collected credentials awaiting the server's verdict —
    /// moved into the session on accept, dropped on reject.
    pub(super) pending: Mutex<HashMap<CredKey, client::HopCredentials>>,
    /// Hops whose last submitted credential was REJECTED by the server —
    /// the reopened window says so instead of silently reappearing
    /// (gitea #9). Cleared on accept.
    pub(super) rejected: Mutex<std::collections::HashSet<CredKey>>,
    /// `~/.ssh/id_*` silent auth (legacy default profile only, issue #18).
    pub(super) allow_default_keys: bool,
}

fn event_payload(event: &EngineEvent) -> serde_json::Value {
    match event {
        EngineEvent::Connecting { hop } => json_event("connecting", json!({ "hop": hop })),
        EngineEvent::AutoAuthenticated { which, source } => {
            json_event("auto-authenticated", json!({ "which": which, "source": source }))
        }
        EngineEvent::Authenticated => json_event("authenticated", json!({})),
        EngineEvent::Preflight(r) => {
            json_event("preflight", serde_json::to_value(&**r).unwrap_or_default())
        }
        EngineEvent::Authorized => json_event("authorized", json!({})),
        EngineEvent::ReadingPackage { bytes } => {
            json_event("reading-package", json!({ "bytes": bytes }))
        }
        EngineEvent::Pushing { bytes_total } => {
            json_event("pushing", json!({ "bytesTotal": bytes_total }))
        }
        EngineEvent::Pushed => json_event("pushed", json!({})),
        EngineEvent::RemoteHashVerified => json_event("remote-hash-verified", json!({})),
        EngineEvent::RegisterExchanged => json_event("register-exchanged", json!({})),
        EngineEvent::ChannelOutput { channel, line } => json_event(
            "channel-output",
            json!({ "channel": channel, "line": line }),
        ),
        EngineEvent::Stage {
            channel,
            name,
            result,
        } => json_event(
            "stage",
            json!({ "channel": channel, "name": name, "result": serde_json::to_value(result).unwrap_or_default() }),
        ),
        EngineEvent::DeviceFingerprint(fp) => {
            json_event("device-fingerprint", json!({ "fingerprint": fp }))
        }
        EngineEvent::Done(outcome) => {
            json_event("done", serde_json::to_value(&**outcome).unwrap_or_default())
        }
        EngineEvent::Failed(msg) => json_event("failed", json!({ "error": msg })),
    }
}

fn json_event(kind: &str, data: serde_json::Value) -> serde_json::Value {
    json!({ "kind": kind, "data": data })
}

impl DesktopHooks {
    fn notify(&self, kind: &str, data: serde_json::Value) {
        let _ = self.channel.send(json_event(kind, data));
    }

    /// Run one sensitive-confirm round with the given kind/payload; parks
    /// until the user decides (or the confirm times out / window closes).
    pub(super) async fn confirm(
        &self,
        kind: &str,
        title_key: &str,
        message_key: &str,
        fields: Vec<omtn_confirm::ConfirmField>,
        payload: serde_json::Value,
    ) -> Result<(), String> {
        let store = crate::confirm_store();
        let token = store.prepare_forced(
            omtn_confirm::ConfirmRequest {
                kind: kind.to_string(),
                title: title_key.to_string(),
                message: message_key.to_string(),
                fields,
            },
            payload,
        )?;
        let rx = store.attach_waiter(&token)?;
        crate::set_active_confirm_token(Some(token.clone()));
        crate::open_sensitive_confirm_window(&self.app, &token)?;
        match tokio::time::timeout(
            std::time::Duration::from_secs(omtn_confirm::CONFIRM_TIMEOUT_SECS + 30),
            rx,
        )
        .await
        {
            Ok(Ok(Ok(true))) => Ok(()),
            Ok(Ok(Ok(false))) => Err("declined in the confirmation window".to_string()),
            Ok(Ok(Err(apply_err))) => Err(apply_err),
            Ok(Err(_)) => Err("confirmation channel closed".to_string()),
            Err(_) => {
                crate::set_active_confirm_token(None);
                Err("confirmation timed out".to_string())
            }
        }
    }
}

impl Hooks for DesktopHooks {
    fn allow_default_ssh_keys(&self) -> bool {
        self.allow_default_keys
    }

    async fn confirm_hostkey_trust(
        &self,
        endpoint: &client::Endpoint,
        fingerprint_b64: &str,
        key_type: &str,
    ) -> Result<(), String> {
        self.notify("awaiting-input", json!({ "what": "hostkey-trust", "hop": format!("{}:{}", endpoint.host, endpoint.port) }));
        let result = self
            .confirm(
                "ssh-hostkey-trust",
                "ssh_confirm_hostkey_title",
                "ssh_confirm_hostkey_message",
                vec![
                    field("ssh_field_host", format!("{}:{}", endpoint.host, endpoint.port)),
                    field("ssh_field_key_type", key_type.to_string()),
                    field("ssh_field_hostkey", format!("SHA256:{fingerprint_b64}")),
                ],
                json!({ "host": endpoint.host, "port": endpoint.port, "fingerprint": fingerprint_b64 }),
            )
            .await;
        self.notify("input-resolved", json!({ "what": "hostkey-trust" }));
        result
    }

    async fn authorize_install(&self, ctx: &InstallContext) -> Result<(), String> {
        self.notify("awaiting-input", json!({ "what": "install-authorize" }));
        // issue #16 W5-02: the page supplies the pubkey line that lands in
        // the target's authorized_keys. Decide natively whether it is the
        // app's GLOBAL identity key — the one the wizard fetched with
        // `keyRef: {global: true}` — so a compromised page cannot pass any
        // other key (third-party, or merely another local one) off as the
        // normal case. File and config reads stay off the async worker.
        let (app, line) = (self.app.clone(), ctx.authorized_pubkey.clone());
        let own_key = tokio::task::spawn_blocking(move || {
            let state = app.state::<crate::identity::IdentityState>();
            crate::identity::is_own_identity_pubkey(&state, &line)
        })
        .await
        // A panicked / cancelled lookup knows nothing about the key: keep
        // the stricter wording rather than failing the install.
        .unwrap_or(false);
        let request = install_authorize_request(ctx, own_key);
        let result = self
            .confirm(
                request.kind,
                request.title_key,
                request.message_key,
                request.fields,
                request.payload,
            )
            .await;
        self.notify("input-resolved", json!({ "what": "install-authorize" }));
        result
    }

    async fn collect_credentials(
        &self,
        request: &engine::CredentialRequest,
    ) -> Result<client::HopCredentials, String> {
        // v2 session hit: this exact hop was already accepted inside this
        // wizard session — skip the window. (Cache entries only exist for
        // credentials the SERVER accepted; params mismatches never reach
        // here because the run re-validates the session params first.)
        let key = CredKey::of(request);
        if let Some(sid) = &self.session {
            let state = self.app.state::<SshInstallState>();
            let sessions = state.sessions.lock().unwrap();
            if let Some(session) = sessions.get(sid) {
                if session.params_key == self.params_key {
                    if let Some(creds) = session.creds.get(&key) {
                        self.notify(
                            "credentials-reused",
                            json!({ "hop": format!("{}:{}", request.hop.host, request.hop.port), "isJump": request.is_jump }),
                        );
                        return Ok(creds.clone());
                    }
                }
            }
        }
        self.notify(
            "awaiting-input",
            json!({ "what": "credentials", "hop": format!("{}:{}", request.hop.host, request.hop.port), "username": request.username, "isJump": request.is_jump }),
        );
        let state = self.app.state::<SshInstallState>();
        let pending_note = self.session.as_ref().map(|sid| (&*state, sid.as_str()));
        let retry = self.rejected.lock().unwrap().contains(&key);
        let result =
            collect_credentials_via_window(&self.app, request, pending_note, retry).await;
        self.notify("input-resolved", json!({ "what": "credentials" }));
        let creds = result?;
        self.pending.lock().unwrap().insert(key, creds.clone());
        Ok(creds)
    }

    fn credentials_accepted(&self, request: &engine::CredentialRequest) {
        let Some(sid) = &self.session else { return };
        let key = CredKey::of(request);
        self.rejected.lock().unwrap().remove(&key);
        let Some(creds) = self.pending.lock().unwrap().remove(&key) else { return };
        let state = self.app.state::<SshInstallState>();
        let mut sessions = state.sessions.lock().unwrap();
        if let Some(session) = sessions.get_mut(sid) {
            if session.params_key == self.params_key {
                session.last_used = std::time::Instant::now();
                session.creds.insert(key, creds);
            }
        }
    }

    fn cached_credentials(&self, request: &engine::CredentialRequest) -> bool {
        let Some(sid) = &self.session else { return false };
        let key = CredKey::of(request);
        let state = self.app.state::<SshInstallState>();
        let sessions = state.sessions.lock().unwrap();
        match sessions.get(sid) {
            Some(session) if session.params_key == self.params_key => {
                session.creds.contains_key(&key)
            }
            _ => false,
        }
    }

    fn credentials_rejected(&self, request: &engine::CredentialRequest) {
        let key = CredKey::of(request);
        self.pending.lock().unwrap().remove(&key);
        self.rejected.lock().unwrap().insert(key.clone());
        let Some(sid) = &self.session else { return };
        let state = self.app.state::<SshInstallState>();
        let mut sessions = state.sessions.lock().unwrap();
        if let Some(session) = sessions.get_mut(sid) {
            session.creds.remove(&key);
        }
    }

    fn emit(&self, event: EngineEvent) {
        let _ = self.channel.send(event_payload(&event));
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}
