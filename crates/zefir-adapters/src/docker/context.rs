//! Build contexts from GitHub source archives.
//!
//! GitHub serves a commit as a `.tar.gz` (`git archive`) whose entries all
//! sit under one top-level folder (`<owner>-<repo>-<sha>/`), preceded by a
//! pax global header. The Docker builder wants an uncompressed tar whose root
//! is the build context, so the archive is repacked: the top folder is
//! stripped, only the context directory is kept (re-rooted), and entries that
//! could escape it (absolute paths, `..`, hard links outside the context) are
//! refused. Symbolic links are kept as links: the builder never follows them
//! out of the context.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use tar::{Archive, Builder, EntryType, Header};
use zefir_domain::RepoPath;
use zefir_domain::ports::BuildError;

fn invalid(reason: impl Into<String>) -> BuildError {
    BuildError::InvalidSource(reason.into())
}

/// The entry's path relative to the repository root (the archive's top
/// folder stripped), `None` for the top folder itself.
fn repo_relative(path: &Path) -> Result<Option<PathBuf>, BuildError> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "the archive has an unsafe path `{}`",
                    path.display()
                )));
            }
        }
    }
    if parts.len() <= 1 {
        return Ok(None);
    }
    Ok(Some(parts[1..].iter().collect()))
}

/// The path relative to `context`, `None` when outside it.
fn in_context(path: &Path, context: &RepoPath) -> Option<PathBuf> {
    if context.is_root() {
        return Some(path.to_path_buf());
    }
    path.strip_prefix(context.as_str())
        .ok()
        .filter(|rest| !rest.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// Repacks the GitHub archive at `archive` into an uncompressed build context
/// at `out` holding only `context`, and checks that `dockerfile` (relative to
/// the context) is a file in it. Returns the bytes of file content written.
///
/// # Errors
///
/// [`BuildError::InvalidSource`] for an unreadable or unsafe archive, a
/// context larger than `max_bytes`, a missing context or Dockerfile.
#[allow(clippy::too_many_lines)] // One pass over the archive, one arm per entry type.
pub fn prepare_context(
    archive: &Path,
    context: &RepoPath,
    dockerfile: &str,
    out: &Path,
    max_bytes: u64,
) -> Result<u64, BuildError> {
    let io = |what: &str, e: std::io::Error| invalid(format!("{what}: {e}"));
    let source = File::open(archive).map_err(|e| io("cannot open the source archive", e))?;
    let mut archive = Archive::new(GzDecoder::new(BufReader::new(source)));
    let target = File::create(out).map_err(|e| io("cannot write the build context", e))?;
    let mut builder = Builder::new(BufWriter::new(target));
    builder.follow_symlinks(false);
    let mut files = BTreeSet::new();
    let mut size: u64 = 0;
    let mut entries = 0_usize;
    for entry in archive
        .entries()
        .map_err(|e| io("cannot read the source archive", e))?
    {
        let mut entry = entry.map_err(|e| io("cannot read the source archive", e))?;
        let kind = entry.header().entry_type();
        if matches!(kind, EntryType::XGlobalHeader | EntryType::XHeader) {
            continue;
        }
        let path = entry
            .path()
            .map_err(|e| io("unreadable path in the source archive", e))?
            .into_owned();
        let Some(relative) = repo_relative(&path)? else {
            continue;
        };
        let Some(relative) = in_context(&relative, context) else {
            continue;
        };
        let mut header = Header::new_gnu();
        header.set_mode(entry.header().mode().unwrap_or(0o644));
        header.set_mtime(entry.header().mtime().unwrap_or(0));
        header.set_entry_type(kind);
        match kind {
            EntryType::Regular | EntryType::Continuous => {
                size = size.saturating_add(entry.size());
                if size > max_bytes {
                    return Err(invalid(format!(
                        "the build context is larger than {max_bytes} bytes"
                    )));
                }
                header.set_size(entry.size());
                files.insert(relative.clone());
                builder
                    .append_data(&mut header, &relative, &mut entry)
                    .map_err(|e| io("cannot write the build context", e))?;
            }
            EntryType::Directory => {
                header.set_size(0);
                builder
                    .append_data(&mut header, &relative, std::io::empty())
                    .map_err(|e| io("cannot write the build context", e))?;
            }
            EntryType::Symlink => {
                let target = entry
                    .link_name()
                    .map_err(|e| io("unreadable link in the source archive", e))?
                    .ok_or_else(|| invalid("a symbolic link has no target"))?
                    .into_owned();
                header.set_size(0);
                builder
                    .append_link(&mut header, &relative, &target)
                    .map_err(|e| io("cannot write the build context", e))?;
            }
            EntryType::Link => {
                let target = entry
                    .link_name()
                    .map_err(|e| io("unreadable link in the source archive", e))?
                    .ok_or_else(|| invalid("a hard link has no target"))?
                    .into_owned();
                let target = repo_relative(&target)?
                    .and_then(|t| in_context(&t, context))
                    .ok_or_else(|| {
                        invalid(format!(
                            "`{}` is a hard link out of the build context",
                            relative.display()
                        ))
                    })?;
                header.set_size(0);
                builder
                    .append_link(&mut header, &relative, &target)
                    .map_err(|e| io("cannot write the build context", e))?;
            }
            // Devices, FIFOs and anything else have no place in a context.
            _ => continue,
        }
        entries += 1;
    }
    if entries == 0 {
        return Err(invalid(format!(
            "the build context `{}` is empty or does not exist in the repository",
            context.as_str()
        )));
    }
    if !files.contains(Path::new(dockerfile)) {
        return Err(invalid(format!(
            "no Dockerfile at `{dockerfile}` in the build context `{}`",
            context.as_str()
        )));
    }
    builder
        .into_inner()
        .and_then(|mut w| std::io::Write::flush(&mut w))
        .map_err(|e| io("cannot write the build context", e))?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    /// Entries of a fake GitHub archive: path, kind, content or link target.
    enum Item<'a> {
        File(&'a str, &'a str),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
        Hardlink(&'a str, &'a str),
    }

    /// Writes a `.tar.gz` like GitHub's (pax global header, one top folder).
    fn archive(dir: &Path, items: &[Item<'_>]) -> PathBuf {
        let path = dir.join("source.tar.gz");
        let gz = GzEncoder::new(File::create(&path).unwrap(), Compression::fast());
        let mut b = Builder::new(gz);
        let mut pax = Header::new_ustar();
        let comment = b"52 comment=0123456789abcdef0123456789abcdef01234567\n";
        pax.set_entry_type(EntryType::XGlobalHeader);
        pax.set_size(comment.len() as u64);
        pax.set_cksum();
        b.append_data(&mut pax, "pax_global_header", &comment[..])
            .unwrap();
        let mut top = Header::new_gnu();
        top.set_entry_type(EntryType::Directory);
        top.set_mode(0o755);
        top.set_size(0);
        b.append_data(&mut top, "acme-web-0123456/", std::io::empty())
            .unwrap();
        for item in items {
            let mut h = Header::new_gnu();
            h.set_mode(0o644);
            match item {
                Item::File(p, content) => {
                    h.set_size(content.len() as u64);
                    b.append_data(&mut h, format!("acme-web-0123456/{p}"), content.as_bytes())
                        .unwrap();
                }
                Item::Dir(p) => {
                    h.set_entry_type(EntryType::Directory);
                    h.set_size(0);
                    b.append_data(&mut h, format!("acme-web-0123456/{p}"), std::io::empty())
                        .unwrap();
                }
                Item::Symlink(p, target) => {
                    h.set_entry_type(EntryType::Symlink);
                    h.set_size(0);
                    b.append_link(&mut h, format!("acme-web-0123456/{p}"), target)
                        .unwrap();
                }
                Item::Hardlink(p, target) => {
                    h.set_entry_type(EntryType::Link);
                    h.set_size(0);
                    b.append_link(
                        &mut h,
                        format!("acme-web-0123456/{p}"),
                        format!("acme-web-0123456/{target}"),
                    )
                    .unwrap();
                }
            }
        }
        b.into_inner().unwrap().finish().unwrap().flush().unwrap();
        path
    }

    /// The entries of the repacked context: path → content (or `-> target`).
    fn entries(path: &Path) -> Vec<(String, String)> {
        let mut a = Archive::new(File::open(path).unwrap());
        a.entries()
            .unwrap()
            .map(|e| {
                let mut e = e.unwrap();
                let name = e.path().unwrap().display().to_string();
                let body = match e.header().entry_type() {
                    EntryType::Symlink | EntryType::Link => {
                        format!("-> {}", e.link_name().unwrap().unwrap().display())
                    }
                    EntryType::Directory => "dir".to_owned(),
                    _ => {
                        let mut s = String::new();
                        e.read_to_string(&mut s).unwrap();
                        s
                    }
                };
                (name, body)
            })
            .collect()
    }

    #[test]
    fn the_repository_root_becomes_the_context_root() {
        let dir = tempfile::tempdir().unwrap();
        let src = archive(
            dir.path(),
            &[
                Item::File("Dockerfile", "FROM scratch\n"),
                Item::Dir("src"),
                Item::File("src/main.rs", "fn main() {}"),
                Item::Symlink("latest", "src/main.rs"),
            ],
        );
        let out = dir.path().join("context.tar");
        let size = prepare_context(&src, &RepoPath::root(), "Dockerfile", &out, 1 << 20).unwrap();
        assert_eq!(size, 25);
        assert_eq!(
            entries(&out),
            [
                ("Dockerfile".into(), "FROM scratch\n".into()),
                ("src".into(), "dir".into()),
                ("src/main.rs".into(), "fn main() {}".into()),
                ("latest".into(), "-> src/main.rs".into()),
            ]
        );
    }

    #[test]
    fn only_the_context_directory_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let src = archive(
            dir.path(),
            &[
                Item::File("README.md", "top"),
                Item::File("apps/web/Dockerfile", "FROM scratch\n"),
                Item::File("apps/web/index.html", "hi"),
                Item::Hardlink("apps/web/copy.html", "apps/web/index.html"),
                Item::File("apps/webby/other", "no"),
            ],
        );
        let out = dir.path().join("context.tar");
        prepare_context(
            &src,
            &RepoPath::new("apps/web").unwrap(),
            "Dockerfile",
            &out,
            1 << 20,
        )
        .unwrap();
        assert_eq!(
            entries(&out),
            [
                ("Dockerfile".into(), "FROM scratch\n".into()),
                ("index.html".into(), "hi".into()),
                ("copy.html".into(), "-> index.html".into()),
            ]
        );
    }

    #[test]
    fn hard_links_out_of_the_context_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let src = archive(
            dir.path(),
            &[
                Item::File("secret.txt", "s"),
                Item::File("app/Dockerfile", "FROM scratch\n"),
                Item::Hardlink("app/leak", "secret.txt"),
            ],
        );
        let err = prepare_context(
            &src,
            &RepoPath::new("app").unwrap(),
            "Dockerfile",
            &dir.path().join("c.tar"),
            1 << 20,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("out of the build context"),
            "{err}"
        );
    }

    #[test]
    fn a_missing_dockerfile_or_context_and_oversized_sources_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let src = archive(dir.path(), &[Item::File("Dockerfile", "FROM scratch\n")]);
        let out = dir.path().join("c.tar");
        let err = prepare_context(&src, &RepoPath::root(), "docker/Dockerfile", &out, 1 << 20)
            .unwrap_err();
        assert!(err.to_string().contains("no Dockerfile"), "{err}");
        let err = prepare_context(
            &src,
            &RepoPath::new("nope").unwrap(),
            "Dockerfile",
            &out,
            1 << 20,
        )
        .unwrap_err();
        assert!(err.to_string().contains("empty or does not exist"), "{err}");
        let err = prepare_context(&src, &RepoPath::root(), "Dockerfile", &out, 4).unwrap_err();
        assert!(err.to_string().contains("larger than 4 bytes"), "{err}");
        let garbage = dir.path().join("garbage.tar.gz");
        std::fs::write(&garbage, b"not gzip").unwrap();
        assert!(prepare_context(&garbage, &RepoPath::root(), "Dockerfile", &out, 1 << 20).is_err());
    }

    #[test]
    fn unsafe_paths_are_refused() {
        assert!(repo_relative(Path::new("top/../etc/passwd")).is_err());
        assert!(repo_relative(Path::new("/etc/passwd")).is_err());
        assert_eq!(repo_relative(Path::new("top")).unwrap(), None);
        assert_eq!(
            repo_relative(Path::new("top/a/b")).unwrap(),
            Some(PathBuf::from("a/b"))
        );
    }
}
