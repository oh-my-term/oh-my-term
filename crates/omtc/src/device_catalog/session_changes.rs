use super::*;

pub(super) fn import_legacy_row(rows: &mut BTreeMap<String, Session>, item: LegacySessionMetadata) {
    let created_ms = item.created_at.timestamp_millis().max(0) as u64;
    let updated_ms = item.updated_at.timestamp_millis().max(0) as u64;
    let row = rows.entry(item.id.clone()).or_insert_with(|| Session {
        id: item.id,
        status: if item.status == "exited" {
            Status::Exited
        } else {
            Status::Lost
        },
        exit_code: Some(item.exit_code),
        created_ms,
        updated_ms,
        ..Session::default()
    });
    if row.status != Status::Deleted {
        row.name = item.name;
        row.group_name = item.group_name;
        row.created_ms = created_ms;
        row.pending = item.pending;
        row.activity_completed_unread = item.activity_completed_unread;
        row.named = true;
        row.imported = true;
        if item.status == "pending_close" {
            row.status = Status::Deleted;
            row.updated_ms = now_ms();
            row.kill_pending = true;
        }
    }
}

pub(super) fn apply(rows: &mut BTreeMap<String, Session>, op: Operation, now: u64) -> Result<(), String> {
    let valid_label =
        |text: &str| text.chars().count() <= 256 && !text.chars().any(char::is_control);
    match op {
        Operation::List { .. }
        | Operation::RenameDevice { .. }
        | Operation::SetDeviceColorScheme { .. }
        | Operation::SetAcpPolicy { .. }
        | Operation::ListDir { .. }
        | Operation::CreateDir { .. }
        | Operation::RepairAcpAdapter { .. }
        | Operation::ListAcpSessions { .. }
        | Operation::AcpHandoffInfo { .. } => unreachable!(),
        Operation::Reserve {
            id,
            name,
            group_name,
            session_kind,
            agent_id,
            agent_name,
            cwd,
        } => {
            if id.len() != 36
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
                || !valid_label(&name)
                || !valid_label(&group_name)
                || rows
                    .values()
                    .filter(|row| row.status == Status::Starting)
                    .count()
                    >= 32
            {
                return Err("invalid or excessive session reservations".into());
            }
            let is_acp = session_kind.as_deref() == Some("acp");
            rows.entry(id.clone()).or_insert(Session {
                id,
                name,
                group_name,
                created_ms: now,
                updated_ms: now,
                named: true,
                session_kind: if is_acp { Some("acp".into()) } else { None },
                agent_id: if is_acp { agent_id } else { None },
                agent_name: if is_acp { agent_name } else { None },
                cwd: if is_acp { cwd } else { None },
                agent_state: if is_acp { Some("starting".into()) } else { None },
                ..Session::default()
            });
        }
        Operation::Patch {
            id,
            name,
            group_name,
            pending,
            acknowledge_activity,
            color_scheme,
            keep_alive,
        } => {
            let row = rows
                .get_mut(&id)
                .filter(|row| row.status != Status::Deleted)
                .ok_or("unknown session")?;
            if name.as_ref().is_some_and(|text| !valid_label(text))
                || group_name.as_ref().is_some_and(|text| !valid_label(text))
            {
                return Err("invalid session name or group".into());
            }
            if let Some(cs_opt) = color_scheme {
                row.color_scheme = match cs_opt {
                    None => None,
                    Some(cs_val) => validate_color_scheme(&cs_val)?,
                };
                row.color_scheme_explicit = true;
            }
            if let Some(name) = name {
                row.name = name;
                row.named = true;
            }
            if let Some(group_name) = group_name {
                row.group_name = group_name;
            }
            if let Some(pending) = pending {
                row.pending = pending;
            }
            if acknowledge_activity == Some(true) {
                row.activity_completed_unread = false;
            }
            if let Some(ka) = keep_alive {
                row.keep_alive = ka;
            }
            row.updated_ms = now;
        }
        Operation::Delete { id } => {
            if let Some(row) = rows
                .get_mut(&id)
                .filter(|row| row.status != Status::Deleted)
            {
                row.status = Status::Deleted;
                row.updated_ms = now;
                row.kill_pending = true;
            }
        }
        Operation::UpgradeOmtc { .. }
        | Operation::AgentResources { .. }
        | Operation::ListLlmProvidersDetail
        | Operation::UpsertLlmProvider { .. }
        | Operation::DeleteLlmProvider { .. }
        | Operation::TestLlmProvider { .. }
        | Operation::ExportLlmProviders { .. }
        | Operation::ImportLlmProviders { .. } => unreachable!(),
    }
    Ok(())
}
