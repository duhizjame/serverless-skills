//! Remote skill sources: traits for fetching and discovering skill archives,
//! plus safe streaming tarball extraction.

use std::{
    fs,
    future::Future,
    io::Read,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

use flate2::read::GzDecoder;
use tar::EntryType;

const MIB: u64 = 1024 * 1024;

/// Archive keys must end with this.
const ARCHIVE_SUFFIX: &str = ".tar.gz";

/// Boxed `Send` future, so [`SkillSource`] can be used as `dyn`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a fetch found.
#[derive(Debug, PartialEq, Eq)]
pub enum Fetched {
    /// The version the caller already has is current; nothing was unpacked.
    Unchanged,
    /// A new version was unpacked into the directory the caller gave.
    Updated {
        /// The new version.
        etag: String,
        /// Bytes of regular files unpacked.
        bytes: u64,
    },
}

/// Somewhere skills can be fetched from into a local directory.
pub trait SkillSource: Send + Sync + 'static {
    /// How logs and errors name this source.
    fn id(&self) -> String;

    /// Unpack the skills into `dest`, a directory the caller owns and removes
    /// again when it does not use it, unless their version still equals
    /// `etag`. `max_bytes` bounds what may be unpacked.
    fn fetch(
        &self,
        etag: Option<String>,
        dest: PathBuf,
        max_bytes: u64,
    ) -> BoxFuture<'_, anyhow::Result<Fetched>>;
}

/// Somewhere that names the archives to serve, asked again on each refresh.
pub trait Discovery: Send + Sync + 'static {
    /// How logs and errors name this place.
    fn id(&self) -> String;

    /// The archives there now, in a stable order. May stop once it has found
    /// more than `limit`, so the caller can refuse the answer.
    fn list(&self, limit: usize) -> BoxFuture<'_, anyhow::Result<Vec<Arc<dyn SkillSource>>>>;
}

/// A `*.tar.gz` directly under `prefix`, with a name before the suffix.
pub fn is_archive_key(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(ARCHIVE_SUFFIX))
        .is_some_and(|stem| !stem.is_empty() && !stem.contains('/'))
}

/// Extract regular files only, and the directories they need. Directory entries
/// are skipped: their mode could make a directory read-only, which blocks both
/// the files inside it and its later removal. `unpack_in` already refuses
/// entries that would land outside `dest` (`..`, absolute paths). Stops before
/// the file that would take the total past `max_bytes`. Returns the total.
pub fn unpack(archive: impl Read, dest: &Path, max_bytes: u64) -> anyhow::Result<u64> {
    fs::create_dir_all(dest)?;
    let mut tar = tar::Archive::new(GzDecoder::new(archive));
    let mut total: u64 = 0;
    for entry in tar.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind != EntryType::Regular {
            continue;
        }
        total = total.saturating_add(entry.size());
        anyhow::ensure!(
            total <= max_bytes,
            "skills tarball unpacks to more than the limit of {} MiB",
            max_bytes / MIB
        );
        entry.unpack_in(dest)?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use flate2::{Compression, write::GzEncoder};

    fn header(kind: EntryType, size: u64) -> tar::Header {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_size(size);
        h.set_mode(0o644);
        h
    }

    /// One `skill-<i>/SKILL.md` of `size` bytes for each entry of `sizes`.
    fn archive_of(sizes: &[usize]) -> Vec<u8> {
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (i, &size) in sizes.iter().enumerate() {
            let body = vec![b'x'; size];
            b.append_data(
                &mut header(EntryType::Regular, u64::try_from(size).unwrap()),
                format!("skill-{i}/SKILL.md"),
                &body[..],
            )
            .unwrap();
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn only_tarballs_directly_under_the_prefix_are_archives() {
        let p = "skillsets/";
        assert!(is_archive_key("skillsets/aws.tar.gz", p));
        assert!(!is_archive_key("skillsets/.tar.gz", p));
        assert!(!is_archive_key("skillsets/nested/aws.tar.gz", p));
        assert!(!is_archive_key("skillsets/aws.tgz", p));
        assert!(!is_archive_key("skillsets/README.md", p));
        assert!(!is_archive_key("other/aws.tar.gz", p));
    }

    #[test]
    fn unpack_refuses_a_tarball_over_the_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let half = 512 * 1024 + 1;

        let err = unpack(&archive_of(&[half, half])[..], tmp.path(), MIB).unwrap_err();

        assert!(format!("{err:#}").contains("limit of 1 MiB"), "{err:#}");
    }

    #[test]
    fn unpack_accepts_a_tarball_exactly_at_the_limit_and_counts_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("new");

        let bytes = unpack(&archive_of(&[512 * 1024, 512 * 1024])[..], &dest, MIB).unwrap();

        assert_eq!(bytes, MIB);
        assert!(dest.join("skill-1/SKILL.md").is_file());
    }

    fn archive() -> Vec<u8> {
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let body = b"---\nname: hello\ndescription: hi\n---\n";
        b.append_data(
            &mut header(EntryType::Regular, u64::try_from(body.len()).unwrap()),
            "./hello/SKILL.md",
            &body[..],
        )
        .unwrap();
        // `append_data` refuses `..`, so write the raw name into the header.
        let mut evil = header(EntryType::Regular, 4);
        evil.as_gnu_mut().unwrap().name[..12].copy_from_slice(b"../escape.md");
        evil.set_cksum();
        b.append(&evil, &b"evil"[..]).unwrap();
        let mut link = header(EntryType::Symlink, 0);
        link.set_link_name("/etc/passwd").unwrap();
        b.append_data(&mut link, "hello/passwd", io::empty())
            .unwrap();
        b.into_inner().unwrap().finish().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn unpack_accepts_read_only_directories() {
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut dir = header(EntryType::Directory, 0);
        dir.set_mode(0o555);
        b.append_data(&mut dir, "hello", io::empty()).unwrap();
        b.append_data(
            &mut header(EntryType::Regular, 1),
            "hello/SKILL.md",
            &b"x"[..],
        )
        .unwrap();
        let archive = b.into_inner().unwrap().finish().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");

        unpack(&archive[..], &root, MIB).unwrap();

        assert!(root.join("hello/SKILL.md").is_file());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unpack_skips_unsafe_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");

        unpack(&archive()[..], &root, MIB).unwrap();

        assert!(root.join("hello/SKILL.md").is_file());
        assert!(!root.join("hello/passwd").exists());
        assert!(!tmp.path().join("escape.md").exists());
    }
}
