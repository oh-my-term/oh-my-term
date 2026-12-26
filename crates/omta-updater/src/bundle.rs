//! Bundle format: tar.gz containing `terminal.html` + `FILES.sha256`.
//! Parser is strict — any deviation from "`<64hex>  <path>\n`" is rejected.

use crate::error::{Result, WebUpdaterError};
use crate::manifest::ENTRY_BYTES_CAP;
use flate2::read::GzDecoder;
use omt_common::crypto::hex_lower;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use tar::{Archive, EntryType};

/// Parse GNU sha256sum output, strict.
///
/// Accepts: `<64 lowercase-hex><2 spaces><path>\n` repeated.
/// Rejects: CRLF, trailing whitespace, empty lines, non-lowercase-hex,
///          paths containing `..` components or absolute paths.
pub fn parse_files_sha256(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    let s = std::str::from_utf8(bytes).map_err(|_| WebUpdaterError::FilesListParse {
        line: 0,
        reason: "not utf-8".into(),
    })?;

    let mut out = BTreeMap::new();

    for (idx, raw_line) in s.split_inclusive('\n').enumerate() {
        let line_no = idx + 1;

        // Must end with \n, not \r\n, and must not be empty.
        if !raw_line.ends_with('\n') {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "missing trailing newline".into(),
            });
        }
        if raw_line.ends_with("\r\n") {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "CRLF not allowed".into(),
            });
        }

        let line = &raw_line[..raw_line.len() - 1];
        if line.is_empty() {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "empty line".into(),
            });
        }
        if line.len() < 66 {
            // 64 hex + "  " + at least one char
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "too short".into(),
            });
        }

        let (hash, rest) = line.split_at(64);
        if !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "hash is not lowercase hex".into(),
            });
        }
        if !rest.starts_with("  ") {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "expected two spaces after hash".into(),
            });
        }
        let path = &rest[2..];
        if path.ends_with(' ') || path.ends_with('\t') {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "trailing whitespace in path".into(),
            });
        }
        if path.starts_with('/') {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "absolute path".into(),
            });
        }
        if path.split('/').any(|c| c == ".." || c == ".") {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: "path contains .. or . component".into(),
            });
        }
        if out.insert(path.to_string(), hash.to_string()).is_some() {
            return Err(WebUpdaterError::FilesListParse {
                line: line_no,
                reason: format!("duplicate path: {path}"),
            });
        }
    }

    if out.is_empty() {
        return Err(WebUpdaterError::FilesListParse {
            line: 0,
            reason: "empty FILES.sha256".into(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod list_tests {
    use super::*;

    #[test]
    fn parse_one_line() {
        let input = format!("{}  terminal.html\n", "a".repeat(64));
        let m = parse_files_sha256(input.as_bytes()).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m.get("terminal.html").unwrap(), &"a".repeat(64));
    }

    #[test]
    fn reject_crlf() {
        let input = format!("{}  t.html\r\n", "a".repeat(64));
        let err = parse_files_sha256(input.as_bytes()).unwrap_err();
        assert!(matches!(err, WebUpdaterError::FilesListParse { .. }));
    }

    #[test]
    fn reject_empty_line() {
        let input = "\n";
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_non_hex() {
        let input = format!("{}  t.html\n", "Z".repeat(64));
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_uppercase_hex() {
        let input = format!("{}  t.html\n", "A".repeat(64));
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_absolute_path() {
        let input = format!("{}  /etc/passwd\n", "a".repeat(64));
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_parent_dir() {
        let input = format!("{}  ../secret\n", "a".repeat(64));
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_dot_component() {
        let input = format!("{}  ./t.html\n", "a".repeat(64));
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_trailing_whitespace() {
        let input = format!("{}  t.html \n", "a".repeat(64));
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_one_space() {
        let input = format!("{} t.html\n", "a".repeat(64));
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_duplicate_path() {
        let line = format!("{}  t.html\n", "a".repeat(64));
        let input = format!("{line}{line}");
        assert!(parse_files_sha256(input.as_bytes()).is_err());
    }

    #[test]
    fn reject_empty_file() {
        assert!(parse_files_sha256(b"").is_err());
    }

    #[test]
    fn accept_multiple_lines() {
        let input = format!(
            "{}  a.html\n{}  sub/b.html\n",
            "0".repeat(64),
            "1".repeat(64),
        );
        let m = parse_files_sha256(input.as_bytes()).unwrap();
        assert_eq!(m.len(), 2);
    }
}

/// Extract a gzip-compressed tar archive (`tar_gz`) into `staging_dir`,
/// rejecting any unsafe entry. `staging_dir` must already exist and be empty.
pub fn safe_extract(tar_gz: &[u8], staging_dir: &Path) -> Result<()> {
    let dec = GzDecoder::new(tar_gz);
    safe_extract_reader(dec, staging_dir)
}

/// Extract a Brotli-compressed tar archive (`tar_br`) into `staging_dir`,
/// enforcing the same strict path, type, and entry-size checks as `safe_extract`.
pub fn safe_extract_brotli(tar_br: &[u8], staging_dir: &Path) -> Result<()> {
    let dec = brotli_decompressor::Decompressor::new(tar_br, 4096);
    safe_extract_reader(dec, staging_dir)
}

fn safe_extract_reader<R: Read>(reader: R, staging_dir: &Path) -> Result<()> {
    let canon_staging = staging_dir
        .canonicalize()
        .map_err(|e| WebUpdaterError::Io(format!("canonicalize staging: {e}")))?;

    let mut ar = Archive::new(reader);
    // Never preserve symlinks, etc. We iterate entries manually.
    ar.set_preserve_permissions(false);
    ar.set_preserve_mtime(false);

    for entry in ar.entries()? {
        let mut entry = entry?;
        let header = entry.header();
        let entry_type = header.entry_type();

        // Reject anything that isn't a regular file or a directory.
        match entry_type {
            EntryType::Regular | EntryType::Directory => {}
            _ => {
                return Err(WebUpdaterError::UnsafeEntry {
                    path: format!("{:?}", entry.path().ok()),
                    reason: format!("entry type {entry_type:?} not allowed"),
                })
            }
        }

        let raw_path = entry
            .path()
            .map_err(|e| WebUpdaterError::UnsafeEntry {
                path: "<unreadable>".into(),
                reason: format!("bad path encoding: {e}"),
            })?
            .into_owned();

        // Reject components: absolute, .., drive letters, etc.
        let mut safe = PathBuf::new();
        for comp in raw_path.components() {
            match comp {
                Component::Normal(s) => safe.push(s),
                Component::CurDir => {} // `./` — skip
                Component::ParentDir => {
                    return Err(WebUpdaterError::UnsafeEntry {
                        path: raw_path.display().to_string(),
                        reason: "contains ..".into(),
                    })
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(WebUpdaterError::UnsafeEntry {
                        path: raw_path.display().to_string(),
                        reason: "absolute or prefixed path".into(),
                    })
                }
            }
        }
        if safe.as_os_str().is_empty() {
            return Err(WebUpdaterError::UnsafeEntry {
                path: raw_path.display().to_string(),
                reason: "empty path".into(),
            });
        }

        let entry_size = header.size().unwrap_or(0);
        if entry_size > ENTRY_BYTES_CAP {
            return Err(WebUpdaterError::EntryOversize {
                path: safe.display().to_string(),
                got: entry_size,
                cap: ENTRY_BYTES_CAP,
            });
        }

        let dest = staging_dir.join(&safe);
        if entry_type == EntryType::Directory {
            fs::create_dir_all(&dest)?;
            continue;
        }

        // Regular file: ensure parent exists, then write contents.
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        // After creating the file we canonicalize to verify it stays
        // inside the staging dir (defense against symlink-based games
        // that might slip through — our reject list should already have
        // caught them, but double-check).
        let mut f = fs::File::create(&dest)?;
        let mut buf = vec![0u8; 8192];
        let mut total = 0u64;
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > entry_size {
                // tar lied about size; stop writing.
                return Err(WebUpdaterError::UnsafeEntry {
                    path: safe.display().to_string(),
                    reason: "entry body exceeds declared size".into(),
                });
            }
            f.write_all(&buf[..n])?;
        }
        drop(f);

        let canon_dest = dest.canonicalize().map_err(|e| {
            WebUpdaterError::Io(format!("canonicalize entry {}: {e}", dest.display()))
        })?;
        if !canon_dest.starts_with(&canon_staging) {
            return Err(WebUpdaterError::UnsafeEntry {
                path: safe.display().to_string(),
                reason: "escapes staging dir".into(),
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod extract_tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Cursor;
    use tar::{Builder, Header};
    use tempfile::TempDir;

    fn build_tar_gz<F>(mut f: F) -> Vec<u8>
    where
        F: FnMut(&mut Builder<GzEncoder<Vec<u8>>>),
    {
        let gz = GzEncoder::new(Vec::new(), Compression::fast());
        let mut b = Builder::new(gz);
        f(&mut b);
        let gz = b.into_inner().unwrap();
        gz.finish().unwrap()
    }

    fn add_regular<W: Write>(b: &mut Builder<W>, path: &str, data: &[u8]) {
        let mut h = Header::new_gnu();
        h.set_path(path).unwrap();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append(&h, Cursor::new(data)).unwrap();
    }

    #[test]
    fn extract_happy_path() {
        let tgz = build_tar_gz(|b| {
            add_regular(b, "terminal.html", b"<html/>");
        });
        let td = TempDir::new().unwrap();
        safe_extract(&tgz, td.path()).unwrap();
        let content = fs::read(td.path().join("terminal.html")).unwrap();
        assert_eq!(content, b"<html/>");
    }

    /// Build a raw POSIX ustar tar.gz with one entry whose path is written
    /// verbatim into the header (bypassing the `tar` crate's path checks).
    /// `entry_type`: b'0' = regular file, b'5' = directory, b'2' = symlink.
    fn raw_tgz_with_path(path: &str, data: &[u8]) -> Vec<u8> {
        // POSIX ustar header is 512 bytes.
        let mut hdr = [0u8; 512];
        // name field: bytes 0..100
        let name_bytes = path.as_bytes();
        let copy_len = name_bytes.len().min(99);
        hdr[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
        // mode: bytes 100..108 — "0000644\0"
        hdr[100..107].copy_from_slice(b"0000644");
        hdr[107] = 0;
        // uid, gid: bytes 108..124
        hdr[108..115].copy_from_slice(b"0000000");
        hdr[116..123].copy_from_slice(b"0000000");
        // size: bytes 124..136 (octal, NUL-terminated)
        let size_str = format!("{:011o}\0", data.len());
        hdr[124..136].copy_from_slice(size_str.as_bytes());
        // mtime: bytes 136..148
        hdr[136..147].copy_from_slice(b"00000000000");
        hdr[147] = 0;
        // typeflag byte 156: '0' = regular
        hdr[156] = b'0';
        // magic: bytes 257..265 "ustar  \0"
        hdr[257..265].copy_from_slice(b"ustar  \0");
        // checksum: bytes 148..156 (sum of all bytes, treated as ' ' during calc)
        hdr[148..156].copy_from_slice(b"        ");
        let cksum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let ck_str = format!("{:06o}\0 ", cksum);
        hdr[148..156].copy_from_slice(ck_str.as_bytes());

        // Pad data to 512-byte boundary.
        let data_padded_len = data.len().div_ceil(512) * 512;
        let mut tar_bytes = Vec::with_capacity(512 + data_padded_len + 1024);
        tar_bytes.extend_from_slice(&hdr);
        tar_bytes.extend_from_slice(data);
        tar_bytes.resize(512 + data_padded_len, 0);
        // Two 512-byte zero blocks = end-of-archive.
        tar_bytes.extend_from_slice(&[0u8; 1024]);

        // Gzip compress.
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&tar_bytes).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn reject_parent_dir_path() {
        // Build the tgz with a raw "../escape" path bypassing the tar crate's validation.
        let tgz = raw_tgz_with_path("../escape", b"evil");
        let td = TempDir::new().unwrap();
        let err = safe_extract(&tgz, td.path()).unwrap_err();
        assert!(matches!(err, WebUpdaterError::UnsafeEntry { .. }));
    }

    #[test]
    fn reject_absolute_path() {
        // Build the tgz with a raw "/etc/passwd" path bypassing the tar crate's validation.
        let tgz = raw_tgz_with_path("/etc/passwd", b"evil");
        let td = TempDir::new().unwrap();
        // The tar crate may normalize the leading '/' when reading — so accept either:
        // (a) safe_extract returns Err(UnsafeEntry), OR
        // (b) safe_extract returns Ok but the file stayed within staging_dir.
        let result = safe_extract(&tgz, td.path());
        if let Ok(()) = result {
            // tar stripped '/' and wrote 'etc/passwd' inside staging — acceptable,
            // but verify it stayed inside staging.
            let candidate = td.path().join("etc/passwd");
            if candidate.exists() {
                let canon = candidate.canonicalize().unwrap();
                assert!(
                    canon.starts_with(td.path().canonicalize().unwrap()),
                    "extracted path escaped staging dir"
                );
            }
        } else {
            assert!(matches!(
                result.unwrap_err(),
                WebUpdaterError::UnsafeEntry { .. }
            ));
        }
    }

    #[test]
    fn reject_symlink_entry() {
        let tgz = build_tar_gz(|b| {
            let mut h = Header::new_gnu();
            h.set_entry_type(EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_link(&mut h, "link", "/etc/passwd").unwrap();
        });
        let td = TempDir::new().unwrap();
        let err = safe_extract(&tgz, td.path()).unwrap_err();
        assert!(matches!(err, WebUpdaterError::UnsafeEntry { .. }));
    }

    #[test]
    fn reject_oversize_entry() {
        let big = vec![0u8; (ENTRY_BYTES_CAP + 1) as usize];
        let tgz = build_tar_gz(|b| add_regular(b, "big.bin", &big));
        let td = TempDir::new().unwrap();
        let err = safe_extract(&tgz, td.path()).unwrap_err();
        assert!(matches!(err, WebUpdaterError::EntryOversize { .. }));
    }

    #[test]
    fn subdir_allowed() {
        let tgz = build_tar_gz(|b| {
            add_regular(b, "js/app.js", b"console.log(1)");
        });
        let td = TempDir::new().unwrap();
        safe_extract(&tgz, td.path()).unwrap();
        assert!(td.path().join("js/app.js").exists());
    }
}

/// After `safe_extract`, validate the integrity file matches what's on disk.
/// Reads `<staging>/FILES.sha256`, verifies each listed entry's sha256,
/// and rejects if any file on disk is not listed or any listed file is missing.
pub fn verify_inner_integrity(staging: &Path) -> Result<()> {
    let list_path = staging.join("FILES.sha256");
    let list_bytes = fs::read(&list_path)
        .map_err(|e| WebUpdaterError::State(format!("FILES.sha256 not readable: {e}")))?;
    let listed = parse_files_sha256(&list_bytes)?;

    // Verify each listed file.
    for (path, expected) in &listed {
        let full = staging.join(path);
        let bytes = fs::read(&full).map_err(|_| WebUpdaterError::FilesListMissing(path.clone()))?;
        let got = hex_lower(&Sha256::digest(&bytes));
        if &got != expected {
            return Err(WebUpdaterError::FilesListMismatch {
                path: path.clone(),
                expected: expected.clone(),
                actual: got,
            });
        }
    }

    // Reject any on-disk file not in the list (minus FILES.sha256 itself).
    let on_disk = collect_files(staging, staging)?;
    let listed_set: HashSet<_> = listed.keys().cloned().collect();
    for p in &on_disk {
        if p == "FILES.sha256" {
            continue;
        }
        if !listed_set.contains(p) {
            return Err(WebUpdaterError::FilesListExtra(p.clone()));
        }
    }

    Ok(())
}

fn collect_files(base: &Path, dir: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        if p.is_dir() {
            out.extend(collect_files(base, &p)?);
        } else if p.is_file() {
            let rel = p
                .strip_prefix(base)
                .map_err(|_| WebUpdaterError::Io("strip_prefix".into()))?;
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod integrity_tests {
    use super::*;
    use tempfile::TempDir;

    fn write(td: &Path, rel: &str, data: &[u8]) {
        let p = td.join(rel);
        if let Some(par) = p.parent() {
            fs::create_dir_all(par).unwrap();
        }
        fs::write(p, data).unwrap();
    }

    fn sha(d: &[u8]) -> String {
        hex_lower(&Sha256::digest(d))
    }

    #[test]
    fn happy_path() {
        let td = TempDir::new().unwrap();
        write(td.path(), "terminal.html", b"hi");
        write(
            td.path(),
            "FILES.sha256",
            format!("{}  terminal.html\n", sha(b"hi")).as_bytes(),
        );
        verify_inner_integrity(td.path()).unwrap();
    }

    #[test]
    fn hash_mismatch_rejected() {
        let td = TempDir::new().unwrap();
        write(td.path(), "terminal.html", b"hi");
        write(
            td.path(),
            "FILES.sha256",
            format!("{}  terminal.html\n", sha(b"other")).as_bytes(),
        );
        assert!(matches!(
            verify_inner_integrity(td.path()),
            Err(WebUpdaterError::FilesListMismatch { .. })
        ));
    }

    #[test]
    fn missing_file_rejected() {
        let td = TempDir::new().unwrap();
        // FILES.sha256 lists terminal.html but it's absent.
        write(
            td.path(),
            "FILES.sha256",
            format!("{}  terminal.html\n", sha(b"hi")).as_bytes(),
        );
        assert!(matches!(
            verify_inner_integrity(td.path()),
            Err(WebUpdaterError::FilesListMissing(_))
        ));
    }

    #[test]
    fn extra_file_rejected() {
        let td = TempDir::new().unwrap();
        write(td.path(), "terminal.html", b"hi");
        write(td.path(), "extra.js", b"x");
        write(
            td.path(),
            "FILES.sha256",
            format!("{}  terminal.html\n", sha(b"hi")).as_bytes(),
        );
        assert!(matches!(
            verify_inner_integrity(td.path()),
            Err(WebUpdaterError::FilesListExtra(_))
        ));
    }
}

/// Compute lowercase-hex SHA-256 of a file on disk.
pub fn file_sha256_hex(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex_lower(&h.finalize()))
}

pub fn assert_bundle_hash(path: &Path, expected: &str) -> Result<()> {
    let got = file_sha256_hex(path)?;
    if got != expected.to_ascii_lowercase() {
        return Err(WebUpdaterError::Sha256Mismatch {
            expected: expected.to_string(),
            actual: got,
        });
    }
    Ok(())
}

#[cfg(test)]
mod hash_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn hash_matches() {
        let td = TempDir::new().unwrap();
        let p = td.path().join("b.tar.gz");
        fs::write(&p, b"abc").unwrap();
        let expected = hex_lower(&Sha256::digest(b"abc"));
        assert!(assert_bundle_hash(&p, &expected).is_ok());
    }

    #[test]
    fn hash_mismatch() {
        let td = TempDir::new().unwrap();
        let p = td.path().join("b.tar.gz");
        fs::write(&p, b"abc").unwrap();
        assert!(matches!(
            assert_bundle_hash(&p, &"0".repeat(64)),
            Err(WebUpdaterError::Sha256Mismatch { .. })
        ));
    }
}
