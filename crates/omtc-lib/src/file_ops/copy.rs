use super::*;

fn copy_entry_recursive(src: &Path, dest: &Path, depth: usize) -> std::io::Result<()> {
    const MAX_COPY_DEPTH: usize = 64;
    if depth > MAX_COPY_DEPTH {
        return Err(std::io::Error::other("copy nesting depth limit exceeded"));
    }
    let meta = std::fs::symlink_metadata(src)?;
    if std::fs::symlink_metadata(dest).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("destination already exists: {}", dest.display()),
        ));
    }
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(src)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, dest)?;
            return Ok(());
        }
        #[cfg(windows)]
        {
            let target_meta = std::fs::metadata(src);
            if target_meta.is_ok_and(|m| m.is_dir()) {
                std::os::windows::fs::symlink_dir(&target, dest)?;
            } else {
                std::os::windows::fs::symlink_file(&target, dest)?;
            }
            return Ok(());
        }
    }
    if meta.is_dir() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(dest)?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir(dest)?;
        }
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_entry_recursive(&entry.path(), &dest.join(entry.file_name()), depth + 1)?;
        }
        // Apply directory permissions AFTER populating children so read-only
        // source directories (e.g. 0555) can still be copied completely without
        // exposing private directories with widened permissions mid-copy.
        std::fs::set_permissions(dest, meta.permissions())?;
        return Ok(());
    }
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("cannot copy special file: {}", src.display()),
        ));
    }
    let mut reader = std::fs::File::open(src)?;
    let mut open_opts = std::fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o600);
    }
    let mut writer = open_opts.open(dest)?;
    std::io::copy(&mut reader, &mut writer)?;
    writer.sync_all()?;
    std::fs::set_permissions(dest, meta.permissions())?;
    Ok(())
}

fn cleanup_partial_dest(dest: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(dest) else {
        return;
    };
    if meta.is_dir() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_dir_all(dest);
    } else {
        let _ = std::fs::remove_file(dest);
    }
}

pub fn handle_file_copy(tx: &mpsc::Sender<TerminalMessage>, msg: TerminalMessage) {
    let resp_type = "file_copy_resp";
    if msg.cwd.is_empty() || msg.name.is_empty() {
        send(
            tx,
            err_resp(
                resp_type,
                &msg,
                "source path and destination path are required".into(),
            ),
        );
        return;
    }
    let src = resolve_user_path(&msg.cwd);
    let dest = resolve_user_path(&msg.name);
    let src_meta = match std::fs::symlink_metadata(&src) {
        Ok(m) => m,
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, e.to_string()));
            return;
        }
    };
    let Some(parent) = dest.parent() else {
        send(
            tx,
            err_resp(
                resp_type,
                &msg,
                format!("invalid destination path: {}", dest.display()),
            ),
        );
        return;
    };
    if !parent.exists() {
        send(
            tx,
            err_resp(
                resp_type,
                &msg,
                format!("destination directory does not exist: {}", parent.display()),
            ),
        );
        return;
    }
    if std::fs::symlink_metadata(&dest).is_ok() {
        send(
            tx,
            err_resp(
                resp_type,
                &msg,
                format!("destination already exists: {}", dest.display()),
            ),
        );
        return;
    }
    let parent_canon = match std::fs::canonicalize(parent) {
        Ok(p) => p,
        Err(e) => {
            send(tx, err_resp(resp_type, &msg, e.to_string()));
            return;
        }
    };
    let dest_canon = match dest.file_name() {
        Some(name) => parent_canon.join(name),
        None => parent_canon.clone(),
    };
    // Only canonicalize real directories for self-cycle detection; symlinks
    // (including dangling links) are copied verbatim without dereferencing.
    if src_meta.is_dir() {
        let src_canon = match std::fs::canonicalize(&src) {
            Ok(p) => p,
            Err(e) => {
                send(tx, err_resp(resp_type, &msg, e.to_string()));
                return;
            }
        };
        if dest_canon == src_canon {
            send(
                tx,
                err_resp(
                    resp_type,
                    &msg,
                    "source and destination refer to the same path".into(),
                ),
            );
            return;
        }
        if dest_canon.starts_with(&src_canon) {
            send(
                tx,
                err_resp(
                    resp_type,
                    &msg,
                    "cannot copy a directory into itself".into(),
                ),
            );
            return;
        }
    }
    match copy_entry_recursive(&src, &dest, 0) {
        Ok(()) => send(tx, ok_resp(resp_type, &msg)),
        Err(e) => {
            cleanup_partial_dest(&dest);
            send(tx, err_resp(resp_type, &msg, e.to_string()));
        }
    }
}
