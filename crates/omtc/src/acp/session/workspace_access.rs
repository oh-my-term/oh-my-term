use super::*;

impl AcpSession {
    pub(in crate::acp) fn permission_mode(&self) -> AcpPermissionMode {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.permission_mode
    }

    pub(in crate::acp) fn path_within_workspace(&self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return false;
        }
        let Some(cwd_canon) = self.cwd_canonical.lock().unwrap_or_else(|e| e.into_inner()).clone()
        else {
            return false;
        };
        let candidate = {
            let p = PathBuf::from(trimmed);
            // Joining onto a verbatim Windows path can normalize away "..".
            if p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                return false;
            }
            #[cfg(windows)]
            if !p.is_absolute() && (p.has_root() || matches!(p.components().next(), Some(std::path::Component::Prefix(_)))) {
                return false;
            }
            if p.is_absolute() {
                p
            } else {
                cwd_canon.join(p)
            }
        };
        let mut built = PathBuf::new();
        let mut saw_missing = false;
        for comp in candidate.components() {
            built.push(comp.as_os_str());
            // A Windows drive prefix is not a directory until the root separator.
            #[cfg(windows)]
            if matches!(comp, std::path::Component::Prefix(_)) {
                continue;
            }
            if saw_missing {
                continue;
            }
            match std::fs::symlink_metadata(&built) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        let Ok(canon) = std::fs::canonicalize(&built) else {
                            return false;
                        };
                        if !canon.starts_with(&cwd_canon) {
                            return false;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let Some(parent) = built.parent() else {
                        return false;
                    };
                    let Ok(canon_parent) = std::fs::canonicalize(parent) else {
                        return false;
                    };
                    if !canon_parent.starts_with(&cwd_canon) {
                        return false;
                    }
                    saw_missing = true;
                }
                Err(_) => return false,
            }
        }
        if !saw_missing {
            let Ok(canon) = std::fs::canonicalize(&candidate) else {
                return false;
            };
            return canon.starts_with(&cwd_canon);
        }
        true
    }

    fn is_path_like_key(key: &str) -> bool {
        let k = key.trim().to_ascii_lowercase();
        matches!(
            k.as_str(),
            "path"
                | "file"
                | "file_path"
                | "filepath"
                | "target"
                | "target_path"
                | "targetpath"
                | "dest"
                | "destination"
                | "source"
                | "src"
                | "cwd"
                | "dir"
                | "directory"
                | "root"
                | "workspace"
                | "paths"
                | "files"
                | "targets"
                | "sources"
                | "directories"
                | "folder"
                | "folders"
                | "old_path"
                | "new_path"
                | "from"
                | "to"
        ) || k.ends_with("_path")
            || k.ends_with("_dir")
            || k.ends_with("_file")
            || k.ends_with("path")
            || k.ends_with("dir")
            || k.ends_with("file")
    }

    fn is_safe_non_path_raw_input_key(key: &str) -> bool {
        let k = key.trim().to_ascii_lowercase();
        matches!(
            k.as_str(),
            "old_string"
                | "new_string"
                | "old_str"
                | "new_str"
                | "oldtext"
                | "newtext"
                | "old_text"
                | "new_text"
                | "content"
                | "contents"
                | "text"
                | "patch"
                | "diff"
                | "edits"
                | "changes"
                | "hunks"
                | "pattern"
                | "query"
                | "regex"
                | "glob"
                | "include"
                | "exclude"
                | "line"
                | "lines"
                | "start_line"
                | "end_line"
                | "startline"
                | "endline"
                | "insert_line"
                | "view_range"
                | "offset"
                | "limit"
                | "max_results"
                | "replace_all"
                | "replaceall"
                | "case_sensitive"
                | "casesensitive"
                | "multiline"
                | "include_hidden"
                | "encoding"
                | "context"
                | "before"
                | "after"
                | "summary"
                | "description"
                | "reason"
                | "explanation"
                | "thought"
                | "thinking"
                | "create_if_missing"
                | "overwrite"
        )
    }

    fn check_raw_input_paths(&self, val: &Value, depth: usize, saw_path: &mut bool) -> bool {
        if depth > 8 {
            return false;
        }
        match val {
            Value::Null => true,
            Value::Object(map) => {
                for (k, v) in map {
                    if Self::is_path_like_key(k) {
                        match v {
                            Value::Null => {}
                            Value::String(s) => {
                                *saw_path = true;
                                if !self.path_within_workspace(s) {
                                    return false;
                                }
                            }
                            Value::Array(items) => {
                                for item in items {
                                    match item {
                                        Value::String(s) => {
                                            *saw_path = true;
                                            if !self.path_within_workspace(s) {
                                                return false;
                                            }
                                        }
                                        Value::Object(_) => {
                                            if !self.check_raw_input_paths(item, depth + 1, saw_path) {
                                                return false;
                                            }
                                        }
                                        _ => return false,
                                    }
                                }
                            }
                            Value::Object(_) => {
                                if !self.check_raw_input_paths(v, depth + 1, saw_path) {
                                    return false;
                                }
                            }
                            _ => return false,
                        }
                    } else if Self::is_safe_non_path_raw_input_key(k) {
                        if (v.is_object() || v.is_array())
                            && !self.check_raw_input_paths(v, depth + 1, saw_path)
                        {
                            return false;
                        }
                    } else {
                        // Fail closed on unrecognized keys in rawInput: we cannot prove
                        // an unknown argument won't target a resource outside the workspace.
                        return false;
                    }
                }
                true
            }
            Value::Array(items) => items
                .iter()
                .all(|item| self.check_raw_input_paths(item, depth + 1, saw_path)),
            _ => false,
        }
    }

    pub(in crate::acp) fn is_auto_edit_safe(&self, kind: &str, raw_tool_call: &Value) -> bool {
        let safe_kind = matches!(kind, "read" | "edit" | "search" | "think");
        if !safe_kind {
            return false;
        }
        let mut saw_path = false;
        if let Some(locs_val) = raw_tool_call.get("locations") {
            let Some(arr) = locs_val.as_array() else {
                return false;
            };
            for loc in arr {
                let Some(p) = loc.get("path").and_then(Value::as_str) else {
                    return false;
                };
                saw_path = true;
                if !self.path_within_workspace(p) {
                    return false;
                }
            }
        }
        if let Some(content_val) = raw_tool_call.get("content") {
            let Some(arr) = content_val.as_array() else {
                return false;
            };
            for item in arr {
                if item.get("type").and_then(Value::as_str) == Some("diff") {
                    let Some(p) = item.get("path").and_then(Value::as_str) else {
                        return false;
                    };
                    saw_path = true;
                    if !self.path_within_workspace(p) {
                        return false;
                    }
                }
            }
        }
        if let Some(raw_in) = raw_tool_call
            .get("rawInput")
            .or_else(|| raw_tool_call.get("raw_input"))
            && !self.check_raw_input_paths(raw_in, 0, &mut saw_path)
        {
            return false;
        }
        if kind != "think" && !saw_path {
            return false;
        }
        true
    }
}
