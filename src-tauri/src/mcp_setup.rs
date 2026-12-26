// Download the MCP server source from our R2 CDN into a user-chosen
// folder.  The app does NOT run or manage it — the user installs deps
// + registers it with their MCP client themselves (see
// rust/shardx-launcher/mcp/README.md).
//
// The bundle ships pre-packed at ~12 KB (just index.js + package.json
// + README.md), so the download is instant and contains no
// node_modules / .gitignore noise.

use anyhow::{bail, Context, Result};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// Public R2.dev URL for the MCP server bundle (matches the launcher's
/// runtime bucket — same CDN as the browser, Widevine and fingerprint
/// library archives).
const MCP_ARCHIVE_URL: &str =
    "https://pub-e57a7c60f6934eb09a6600bf2fc59cdc.r2.dev/ShardX-MCP.tar.gz";

/// Top-level directory inside the tarball that wraps the actual files.
const MCP_TOP_DIR: &str = "ShardX-MCP";

/// Validate a tar entry path and strip the optional `ShardX-MCP/` wrapper dir.
///
/// Rejects `Component::ParentDir` (`..`), `Component::RootDir` (`/`),
/// `Component::Prefix` (Windows drive/UNC prefixes), embedded backslashes, and
/// NUL bytes. Returns `Ok(None)` for the wrapper directory entry itself (or `.`).
fn sanitize_tar_path(raw: &Path) -> Result<Option<PathBuf>> {
    let raw_str = raw.to_string_lossy();
    if raw_str.contains('\0') {
        bail!("refusing tar entry with NUL byte in path");
    }
    if raw_str.contains('\\') {
        bail!("refusing tar entry with backslash path separator: {raw_str}");
    }

    let mut parts: Vec<&OsStr> = Vec::new();
    for comp in raw.components() {
        match comp {
            Component::Prefix(_) => {
                bail!("refusing tar entry with path prefix: {}", raw.display())
            }
            Component::RootDir => {
                bail!("refusing absolute tar entry path: {}", raw.display())
            }
            Component::ParentDir => {
                bail!(
                    "refusing tar entry with parent-dir traversal (..): {}",
                    raw.display()
                )
            }
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s.contains('\\') || s.contains('\0') {
                    bail!("refusing malformed tar entry path: {}", raw.display());
                }
                // Guard against Windows drive prefixes (e.g. "C:foo") even on Unix hosts.
                if parts.is_empty() && s.len() >= 2 && s.as_bytes()[1] == b':' {
                    bail!("refusing tar entry with drive prefix: {}", raw.display());
                }
                parts.push(seg);
            }
        }
    }

    let slice = match parts.first().and_then(|s| s.to_str()) {
        Some(first) if first == MCP_TOP_DIR => &parts[1..],
        _ => &parts[..],
    };
    if slice.is_empty() {
        return Ok(None);
    }

    let mut rel = PathBuf::new();
    for seg in slice {
        rel.push(seg);
    }
    Ok(Some(rel))
}

/// Returns `true` when a symlink or hardlink target escapes the extraction root
/// (absolute, prefixed, malformed, or traversing above `dest` via `..`).
fn link_escapes_target(rel_entry: &Path, link_target: &Path, is_hardlink: bool) -> bool {
    let raw = link_target.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return true;
    }

    let mut depth: isize = if is_hardlink {
        0
    } else {
        rel_entry
            .parent()
            .map(|p| p.components().count() as isize)
            .unwrap_or(0)
    };

    for (idx, comp) in link_target.components().enumerate() {
        match comp {
            Component::Prefix(_) | Component::RootDir => return true,
            Component::CurDir => {}
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if idx == 0 && s.len() >= 2 && s.as_bytes()[1] == b':' {
                    return true;
                }
                if is_hardlink && idx == 0 && s == MCP_TOP_DIR {
                    continue;
                }
                depth += 1;
            }
        }
    }
    false
}

/// Ensures no existing component between `dest` and `dest.join(rel)` is a symlink,
/// preventing writes from escaping through a pre-existing symlink inside `dest`.
fn ensure_no_symlink_components(dest: &Path, rel: &Path) -> Result<()> {
    let mut cur = dest.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            bail!("unsafe relative path component in {}", rel.display());
        };
        cur.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                bail!(
                    "refusing to write through existing symlink at {}",
                    cur.display()
                );
            }
        }
    }
    Ok(())
}

/// Validate and extract a gzipped MCP tarball into `dest`.
///
/// Validates EVERY archive entry in a first pass before touching the filesystem,
/// so a malicious archive leaves zero partial files behind.
fn extract_mcp_archive(bytes: &[u8], dest: &Path) -> Result<usize> {
    // Pass 1: validate every entry before writing anything to disk.
    let mut regular_files = 0usize;
    {
        let gz = flate2::read::GzDecoder::new(bytes);
        let mut archive = tar::Archive::new(gz);
        for entry in archive.entries()? {
            let entry = entry?;
            let entry_type = entry.header().entry_type();
            if entry_type.is_pax_global_extensions()
                || entry_type.is_pax_local_extensions()
                || entry_type.is_gnu_longname()
                || entry_type.is_gnu_longlink()
            {
                continue;
            }
            let path = entry.path()?.into_owned();
            let rel = sanitize_tar_path(&path)?;

            if entry_type.is_symlink() || entry_type.is_hard_link() {
                let kind = if entry_type.is_symlink() { "symlink" } else { "hardlink" };
                let target = entry
                    .link_name()?
                    .map(|p| p.into_owned())
                    .unwrap_or_default();
                let escapes = match rel.as_deref() {
                    Some(r) => link_escapes_target(r, &target, entry_type.is_hard_link()),
                    None => true,
                };
                if escapes {
                    bail!(
                        "refusing tar {kind} escaping target directory: {} -> {}",
                        path.display(),
                        target.display()
                    );
                }
                bail!(
                    "refusing tar {kind} entry in MCP archive: {} -> {}",
                    path.display(),
                    target.display()
                );
            } else if entry_type.is_dir() {
                continue;
            } else if entry_type.is_file() {
                if rel.is_some() {
                    regular_files += 1;
                }
            } else {
                bail!(
                    "refusing unsupported tar entry type {:?}: {}",
                    entry_type,
                    path.display()
                );
            }
        }
    }

    if regular_files == 0 {
        bail!("MCP archive contained no files (CDN delivered an empty bundle?)");
    }

    // Pass 2: unpack validated regular files and directories into `dest`.
    std::fs::create_dir_all(dest)?;
    let gz = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(gz);
    let mut extracted = 0usize;

    for entry in archive.entries()? {
        let mut entry = entry?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_global_extensions()
            || entry_type.is_pax_local_extensions()
            || entry_type.is_gnu_longname()
            || entry_type.is_gnu_longlink()
        {
            continue;
        }
        let path = entry.path()?.into_owned();
        let Some(rel) = sanitize_tar_path(&path)? else {
            continue;
        };
        ensure_no_symlink_components(dest, &rel)?;
        let out = dest.join(&rel);
        if entry_type.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else if entry_type.is_file() {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut file = std::fs::File::create(&out)
                .with_context(|| format!("create {}", out.display()))?;
            std::io::copy(&mut entry, &mut file)
                .with_context(|| format!("extract {}", out.display()))?;
            extracted += 1;
        }
    }

    Ok(extracted)
}

/// Download the MCP server into `<dir>/mcp` and return that path.
pub async fn download_mcp(dir: &Path) -> Result<PathBuf> {
    let dest = dir.join("mcp");
    let bytes = reqwest::get(MCP_ARCHIVE_URL)
        .await
        .context("download MCP archive")?
        .error_for_status()
        .context("MCP archive request failed")?
        .bytes()
        .await
        .context("read MCP archive")?;

    extract_mcp_archive(&bytes, &dest)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    enum RawEntry<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
        Hardlink(&'a str, &'a str),
    }

    /// Build a real `.tar.gz` with raw header paths (bypassing `tar::Builder::append_path`
    /// restrictions so traversal/absolute/symlink attack payloads are faithfully tested).
    fn build_tar_gz(entries: &[RawEntry<'_>]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        for entry in entries {
            let mut header = tar::Header::new_gnu();
            match entry {
                RawEntry::File(path, data) => {
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_size(data.len() as u64);
                    header.set_mode(0o644);
                    write_raw_header_path(&mut header, path);
                    header.set_cksum();
                    enc.write_all(header.as_bytes()).unwrap();
                    enc.write_all(data).unwrap();
                    let pad = (512 - (data.len() % 512)) % 512;
                    if pad > 0 {
                        enc.write_all(&vec![0u8; pad]).unwrap();
                    }
                }
                RawEntry::Dir(path) => {
                    header.set_entry_type(tar::EntryType::Directory);
                    header.set_size(0);
                    header.set_mode(0o755);
                    write_raw_header_path(&mut header, path);
                    header.set_cksum();
                    enc.write_all(header.as_bytes()).unwrap();
                }
                RawEntry::Symlink(path, target) => {
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_size(0);
                    header.set_mode(0o777);
                    write_raw_header_path(&mut header, path);
                    write_raw_link_name(&mut header, target);
                    header.set_cksum();
                    enc.write_all(header.as_bytes()).unwrap();
                }
                RawEntry::Hardlink(path, target) => {
                    header.set_entry_type(tar::EntryType::Link);
                    header.set_size(0);
                    header.set_mode(0o644);
                    write_raw_header_path(&mut header, path);
                    write_raw_link_name(&mut header, target);
                    header.set_cksum();
                    enc.write_all(header.as_bytes()).unwrap();
                }
            }
        }
        // End-of-archive: two 512-byte zero blocks.
        enc.write_all(&[0u8; 1024]).unwrap();
        enc.finish().unwrap()
    }

    fn write_raw_header_path(header: &mut tar::Header, path: &str) {
        let bytes = path.as_bytes();
        assert!(bytes.len() < 100, "test path too long: {path}");
        let raw = header.as_gnu_mut().unwrap();
        raw.name[..bytes.len()].copy_from_slice(bytes);
        raw.name[bytes.len()] = 0;
    }

    fn write_raw_link_name(header: &mut tar::Header, target: &str) {
        let bytes = target.as_bytes();
        assert!(bytes.len() < 100, "test target too long: {target}");
        let raw = header.as_gnu_mut().unwrap();
        raw.linkname[..bytes.len()].copy_from_slice(bytes);
        raw.linkname[bytes.len()] = 0;
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "shardx-mcp-setup-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn valid_archive_extracts_cleanly_and_strips_wrapper_dir() {
        let root = temp_dir("valid");
        let dest = root.join("mcp");
        let tgz = build_tar_gz(&[
            RawEntry::Dir("ShardX-MCP/"),
            RawEntry::File("ShardX-MCP/index.js", b"console.log('ok');"),
            RawEntry::File("./ShardX-MCP/package.json", br#"{"name":"mcp"}"#),
            RawEntry::Dir("ShardX-MCP/lib/"),
            RawEntry::File("ShardX-MCP/lib/helper.js", b"export const x = 1;"),
        ]);

        let count = extract_mcp_archive(&tgz, &dest).expect("valid archive extracts");
        assert_eq!(count, 3);
        assert_eq!(std::fs::read_to_string(dest.join("index.js")).unwrap(), "console.log('ok');");
        assert_eq!(std::fs::read_to_string(dest.join("package.json")).unwrap(), r#"{"name":"mcp"}"#);
        assert_eq!(
            std::fs::read_to_string(dest.join("lib").join("helper.js")).unwrap(),
            "export const x = 1;"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_parent_dir_traversal_without_writing_any_files() {
        let root = temp_dir("parent-dir");
        let dest = root.join("mcp");

        for bad_path in [
            "../outside.txt",
            "ShardX-MCP/../../outside.txt",
            "ShardX-MCP/sub/../../outside.txt",
            "ShardX-MCP\\..\\outside.txt",
        ] {
            let tgz = build_tar_gz(&[
                RawEntry::File("ShardX-MCP/index.js", b"good"),
                RawEntry::File(bad_path, b"pwned"),
            ]);
            let err = extract_mcp_archive(&tgz, &dest)
                .expect_err(&format!("expected traversal rejection for {bad_path}"))
                .to_string();
            assert!(
                err.contains("parent-dir") || err.contains("backslash"),
                "unexpected error for {bad_path}: {err}"
            );
            assert!(!dest.exists(), "must not partially unpack before validation fails");
            assert!(!root.join("outside.txt").exists(), "must not escape dest");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_absolute_and_prefix_paths() {
        let root = temp_dir("abs-prefix");
        let dest = root.join("mcp");

        for bad_path in ["/etc/passwd", "/ShardX-MCP/index.js", "C:/Windows/evil.txt", "C:evil.txt"] {
            let tgz = build_tar_gz(&[RawEntry::File(bad_path, b"evil")]);
            let err = extract_mcp_archive(&tgz, &dest)
                .expect_err(&format!("expected rejection for {bad_path}"))
                .to_string();
            assert!(
                err.contains("absolute") || err.contains("prefix"),
                "unexpected error for {bad_path}: {err}"
            );
            assert!(!dest.exists());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_symlinks_and_hardlinks_escaping_target() {
        let root = temp_dir("links");
        let dest = root.join("mcp");

        let escaping_symlinks = [
            ("ShardX-MCP/escape", "../../outside.txt"),
            ("ShardX-MCP/sub/escape", "../../outside.txt"),
            ("ShardX-MCP/abs", "/etc/passwd"),
            ("ShardX-MCP/drive", "C:/Windows/win.ini"),
        ];
        for (path, target) in escaping_symlinks {
            let tgz = build_tar_gz(&[
                RawEntry::File("ShardX-MCP/index.js", b"good"),
                RawEntry::Symlink(path, target),
            ]);
            let err = extract_mcp_archive(&tgz, &dest)
                .expect_err(&format!("expected symlink rejection for {path} -> {target}"))
                .to_string();
            assert!(err.contains("escaping target directory"), "{err}");
            assert!(!dest.exists());
        }

        // Escaping hardlink also rejected before unpacking.
        let tgz_hard = build_tar_gz(&[
            RawEntry::File("ShardX-MCP/index.js", b"good"),
            RawEntry::Hardlink("ShardX-MCP/hl", "../../etc/passwd"),
        ]);
        let err = extract_mcp_archive(&tgz_hard, &dest).unwrap_err().to_string();
        assert!(err.contains("escaping target directory"), "{err}");
        assert!(!dest.exists());

        // Unit check on link_escapes_target helper for internal vs escaping relative links.
        assert!(!link_escapes_target(Path::new("sub/a.js"), Path::new("../index.js"), false));
        assert!(link_escapes_target(Path::new("sub/a.js"), Path::new("../../escape.js"), false));
        assert!(link_escapes_target(Path::new("a.js"), Path::new("/etc/passwd"), false));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_empty_archive() {
        let root = temp_dir("empty");
        let dest = root.join("mcp");
        let tgz = build_tar_gz(&[RawEntry::Dir("ShardX-MCP/")]);
        let err = extract_mcp_archive(&tgz, &dest).unwrap_err().to_string();
        assert!(err.contains("no files"), "{err}");
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
