//! Tar streams in and out of containers. What comes out was written by an agent, so it is
//! unpacked defensively: regular files and directories only, inside the destination, within a size budget.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::SandboxError;
use crate::error::io_err;

/// Top-level entries of a crate directory that never enter a sandbox.
pub(crate) const SKIPPED_TOP: [&str; 2] = ["target", ".git"];

/// Checks that `rel` is a plain relative path (`src/lib.rs`), with no `..`, root or prefix.
pub fn workspace_path(rel: &str) -> Result<PathBuf, SandboxError> {
    let path = Path::new(rel);
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(SandboxError::BadPath(rel.to_owned())),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(SandboxError::BadPath(rel.to_owned()));
    }
    Ok(out)
}

/// Writes a tar of the contents of `dir` to `out`, without the top-level entries in `skip`.
/// Symbolic links are left out, and nothing outside `dir` is read.
pub(crate) fn pack_dir(dir: &Path, skip: &[&str], out: &mut dyn Write) -> io::Result<()> {
    let mut builder = tar::Builder::new(out);
    builder.follow_symlinks(false);
    builder.mode(tar::HeaderMode::Deterministic);
    pack_entries(&mut builder, dir, Path::new(""), skip)?;
    builder.into_inner()?.flush()
}

fn pack_entries(
    builder: &mut tar::Builder<&mut dyn Write>,
    dir: &Path,
    rel: &Path,
    skip: &[&str],
) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        if rel.as_os_str().is_empty() && skip.iter().any(|s| name == **s) {
            continue;
        }
        let path = entry.path();
        let inner = rel.join(&name);
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_dir() {
            builder.append_dir(&inner, &path)?;
            pack_entries(builder, &path, &inner, &[])?;
        } else if kind.is_file() {
            builder.append_file(&inner, &mut File::open(&path)?)?;
        }
    }
    Ok(())
}

/// Writes a tar holding `bytes` at `rel`, with its parent directories.
pub(crate) fn pack_file(rel: &Path, bytes: &[u8], out: &mut dyn Write) -> io::Result<()> {
    let mut builder = tar::Builder::new(out);
    let mut parent = PathBuf::new();
    if let Some(dirs) = rel.parent() {
        for part in dirs.components() {
            parent.push(part);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_mode(0o755);
            header.set_size(0);
            builder.append_data(&mut header, &parent, io::empty())?;
        }
    }
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(bytes.len() as u64);
    builder.append_data(&mut header, rel, bytes)?;
    builder.into_inner()?.flush()
}

/// Makes sure `dest` exists and is empty.
pub(crate) fn prepare_dest(dest: &Path) -> Result<(), SandboxError> {
    if dest.exists() {
        if fs::read_dir(dest).map_err(io_err(dest))?.next().is_some() {
            return Err(SandboxError::NotEmpty(dest.to_owned()));
        }
        Ok(())
    } else {
        fs::create_dir_all(dest).map_err(io_err(dest))
    }
}

/// What an unpacked archive held.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Unpacked {
    /// Regular files written, relative to the destination.
    pub files: Vec<PathBuf>,
    /// Entries left out because they were not regular files or directories (links, devices).
    pub skipped: Vec<PathBuf>,
}

/// Unpacks the tar in `reader` into `dest`, which must exist and be empty. Only regular files
/// and directories are written; links and special files are skipped. Fails on a path that
/// would leave `dest`, or when the files add up to more than `limit` bytes.
pub(crate) fn unpack(reader: impl Read, dest: &Path, limit: u64) -> Result<Unpacked, SandboxError> {
    let mut archive = tar::Archive::new(reader);
    let mut out = Unpacked::default();
    let mut total: u64 = 0;
    for entry in archive.entries().map_err(SandboxError::Archive)? {
        let mut entry = entry.map_err(SandboxError::Archive)?;
        let raw = entry.path().map_err(SandboxError::Archive)?.into_owned();
        let Some(rel) = inside(&raw)? else {
            continue;
        };
        let target = dest.join(&rel);
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                fs::create_dir_all(&target).map_err(io_err(&target))?;
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let size = entry.header().size().map_err(SandboxError::Archive)?;
                total = total.saturating_add(size);
                if total > limit {
                    return Err(SandboxError::TooLarge {
                        what: raw.display().to_string(),
                        limit,
                    });
                }
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(io_err(parent))?;
                }
                // `create_new` refuses to replace anything, links included.
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)
                    .map_err(io_err(&target))?;
                io::copy(&mut (&mut entry).take(size), &mut file).map_err(io_err(&target))?;
                let executable = entry.header().mode().is_ok_and(|m| m & 0o111 != 0);
                set_mode(&target, executable)?;
                out.files.push(rel);
            }
            _ => out.skipped.push(rel),
        }
    }
    Ok(out)
}

/// The bytes of the single regular file in the tar `reader`, at most `limit` of them.
pub(crate) fn single_file(
    reader: impl Read,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, SandboxError> {
    let mut archive = tar::Archive::new(reader);
    let mut entries = archive.entries().map_err(SandboxError::Archive)?;
    let Some(entry) = entries.next() else {
        return Err(SandboxError::NotAFile(name.to_owned()));
    };
    let mut entry = entry.map_err(SandboxError::Archive)?;
    if !matches!(
        entry.header().entry_type(),
        tar::EntryType::Regular | tar::EntryType::Continuous
    ) {
        return Err(SandboxError::NotAFile(name.to_owned()));
    }
    let size = entry.header().size().map_err(SandboxError::Archive)?;
    if size > limit {
        return Err(SandboxError::TooLarge {
            what: name.to_owned(),
            limit,
        });
    }
    let mut bytes = Vec::new();
    (&mut entry)
        .take(size)
        .read_to_end(&mut bytes)
        .map_err(SandboxError::Archive)?;
    Ok(bytes)
}

/// The path of an archive entry relative to where it is unpacked; `None` for the root itself.
fn inside(raw: &Path) -> Result<Option<PathBuf>, SandboxError> {
    let mut rel = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::Normal(part) => rel.push(part),
            Component::CurDir => {}
            _ => return Err(SandboxError::BadPath(raw.display().to_string())),
        }
    }
    Ok((!rel.as_os_str().is_empty()).then_some(rel))
}

#[cfg(unix)]
fn set_mode(path: &Path, executable: bool) -> Result<(), SandboxError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(io_err(path))
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: bool) -> Result<(), SandboxError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(archive: &[u8]) -> Vec<String> {
        tar::Archive::new(archive)
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().display().to_string())
            .collect()
    }

    #[test]
    fn workspace_paths_stay_inside() {
        assert_eq!(
            workspace_path("src/lib.rs").unwrap(),
            Path::new("src/lib.rs")
        );
        assert_eq!(
            workspace_path("./Cargo.toml").unwrap(),
            Path::new("Cargo.toml")
        );
        for bad in ["", ".", "../x", "src/../../x", "/etc/passwd"] {
            assert!(workspace_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn packing_leaves_out_build_output_history_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join("Cargo.toml"), "[package]").unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
        fs::write(
            root.join("src/nested/target"),
            "a file named target is kept below the top",
        )
        .unwrap();
        fs::write(root.join("target/debug/x"), "").unwrap();
        fs::write(root.join(".git/HEAD"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", root.join("src/link")).unwrap();

        let mut archive = Vec::new();
        pack_dir(root, &SKIPPED_TOP, &mut archive).unwrap();
        assert_eq!(
            names(&archive),
            [
                "Cargo.toml",
                "src",
                "src/lib.rs",
                "src/nested",
                "src/nested/target"
            ]
        );
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Vec::new();
        pack_file(Path::new("a/b/c.rs"), b"fn main() {}", &mut archive).unwrap();
        assert_eq!(names(&archive), ["a", "a/b", "a/b/c.rs"]);

        let dest = dir.path().join("out");
        fs::create_dir(&dest).unwrap();
        let unpacked = unpack(&archive[..], &dest, 1 << 20).unwrap();
        assert_eq!(unpacked.files, [PathBuf::from("a/b/c.rs")]);
        assert_eq!(
            fs::read_to_string(dest.join("a/b/c.rs")).unwrap(),
            "fn main() {}"
        );

        let mut archive = Vec::new();
        pack_file(Path::new("x.txt"), b"bytes", &mut archive).unwrap();
        assert_eq!(single_file(&archive[..], "x.txt", 100).unwrap(), b"bytes");
        assert!(matches!(
            single_file(&archive[..], "x.txt", 2),
            Err(SandboxError::TooLarge { .. })
        ));
    }

    fn entry(builder: &mut tar::Builder<Vec<u8>>, kind: tar::EntryType, path: &str, data: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        if kind == tar::EntryType::Symlink {
            header.set_link_name("/etc/passwd").unwrap();
        }
        // Bypass the builder's own path checks to forge hostile names.
        let name = path.as_bytes();
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        header.set_cksum();
        builder.append(&header, data).unwrap();
    }

    #[test]
    fn unpacking_skips_links_and_refuses_escapes() {
        let dir = tempfile::tempdir().unwrap();

        let mut builder = tar::Builder::new(Vec::new());
        entry(&mut builder, tar::EntryType::Directory, "./", b"");
        entry(
            &mut builder,
            tar::EntryType::Regular,
            "./src/lib.rs",
            b"code",
        );
        entry(&mut builder, tar::EntryType::Symlink, "./passwd", b"");
        entry(
            &mut builder,
            tar::EntryType::Regular,
            "./passwd",
            b"through the link?",
        );
        let archive = builder.into_inner().unwrap();
        let dest = dir.path().join("one");
        fs::create_dir(&dest).unwrap();
        let unpacked = unpack(&archive[..], &dest, 1 << 20).unwrap();
        assert_eq!(unpacked.skipped, [PathBuf::from("passwd")]);
        assert_eq!(unpacked.files, ["src/lib.rs", "passwd"].map(PathBuf::from));
        assert!(
            !fs::symlink_metadata(dest.join("passwd"))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let mut builder = tar::Builder::new(Vec::new());
        entry(&mut builder, tar::EntryType::Regular, "../escaped", b"x");
        let archive = builder.into_inner().unwrap();
        let dest = dir.path().join("two");
        fs::create_dir(&dest).unwrap();
        assert!(matches!(
            unpack(&archive[..], &dest, 1 << 20),
            Err(SandboxError::BadPath(_))
        ));
        assert!(!dir.path().join("escaped").exists());

        let mut builder = tar::Builder::new(Vec::new());
        entry(&mut builder, tar::EntryType::Regular, "a", &[0; 600]);
        entry(&mut builder, tar::EntryType::Regular, "b", &[0; 600]);
        let archive = builder.into_inner().unwrap();
        let dest = dir.path().join("three");
        fs::create_dir(&dest).unwrap();
        assert!(matches!(
            unpack(&archive[..], &dest, 1000),
            Err(SandboxError::TooLarge { .. })
        ));
    }
}
