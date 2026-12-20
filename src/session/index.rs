//! Optional, rebuildable session listing data. The index lives beside
//! `sessions`, whose every child is an input to the deterministic scan cap.
//! One append per published change, as in vercel-labs/fx@1da8221ca
//! src/core/session_manager/catalog.zig:1-11,55-62,694-740. xfx also
//! publishes a separate manifest, so a row needs both files' stamps.
//! No writer waits for the cache, and neither a read nor a failed append
//! changes the session's commit boundary.

use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use rustix::fs::{flock, openat, FlockOperation, Mode, OFlags, CWD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{SessionId, SessionSummary, EVENTS_FILE, MANIFEST_FILE};

const FILE: &str = "index.jsonl";
// Only the recent end is needed. A row outside this window costs the same
// manifest read as a profile that predates the index. Bound writes too.
const WINDOW: u64 = 8 * 1024 * 1024;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_LINE: u64 = 128 * 1024;
const PREFIX: &[u8] = br#"{"sha256":""#;
const SEPARATOR: &[u8] = b"\",\"put\":";

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct FileStamp {
    device: u64,
    inode: u64,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    fn read(path: &Path) -> Option<Self> {
        let meta = fs::symlink_metadata(path).ok()?;
        if !private_file(&meta) {
            return None;
        }
        Some(Self {
            device: meta.dev(),
            inode: meta.ino(),
            bytes: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Stamp {
    manifest: FileStamp,
    log: FileStamp,
}

impl Stamp {
    pub(super) fn read(dir: &Path) -> Option<Self> {
        if !private_dir(&fs::symlink_metadata(dir).ok()?) {
            return None;
        }
        Some(Self {
            manifest: FileStamp::read(&dir.join(MANIFEST_FILE))?,
            log: FileStamp::read(&dir.join(EVENTS_FILE))?,
        })
    }
}

fn private_dir(meta: &Metadata) -> bool {
    meta.is_dir() && meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0
}

fn private_file(meta: &Metadata) -> bool {
    meta.is_file()
        && meta.nlink() == 1
        && meta.uid() == rustix::process::geteuid().as_raw()
        && meta.mode() & 0o7777 == 0o600
}

// Pin the profile first. O_NOFOLLOW on the final component alone would
// still follow a substituted profile. No directory is ever created here.
fn open(profile: &Path, writing: bool) -> Option<File> {
    let common = OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let dir = File::from(
        openat(
            CWD,
            profile,
            common | OFlags::DIRECTORY | OFlags::RDONLY,
            Mode::empty(),
        )
        .ok()?,
    );
    if !private_dir(&dir.metadata().ok()?) {
        return None;
    }
    let flags = if writing {
        OFlags::RDWR | OFlags::CREATE | OFlags::APPEND
    } else {
        OFlags::RDONLY
    };
    let file = File::from(openat(&dir, FILE, common | flags, Mode::RUSR | Mode::WUSR).ok()?);
    private_file(&file.metadata().ok()?).then_some(file)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    stamp: Stamp,
    summary: SessionSummary,
}

impl Entry {
    fn line(&self) -> Option<Vec<u8>> {
        let body = serde_json::to_vec(self).ok()?;
        let mut line = Vec::with_capacity(body.len() + 96);
        line.extend_from_slice(PREFIX);
        write!(&mut line, "{:x}", Sha256::digest(&body)).ok()?;
        line.extend_from_slice(SEPARATOR);
        line.extend_from_slice(&body);
        line.extend_from_slice(b"}\n");
        (line.len() as u64 <= MAX_LINE).then_some(line)
    }

    fn decode(line: &[u8]) -> Option<Self> {
        let contents = line.strip_prefix(PREFIX)?.strip_suffix(b"}\n")?;
        let (expected, rest) = contents.split_at_checked(64)?;
        let body = rest.strip_prefix(SEPARATOR)?;
        if format!("{:x}", Sha256::digest(body)).as_bytes() != expected {
            return None;
        }
        let entry: Self = serde_json::from_slice(body).ok()?;
        SessionId::parse(&entry.summary.id).ok()?;
        Some(entry)
    }
}

#[derive(Default)]
pub(super) struct Catalog(HashMap<String, Entry>);

pub(super) enum Lookup {
    Hit(SessionSummary),
    Stale,
    Missing,
}

impl Catalog {
    pub(super) fn load(profile: &Path, cancelled: &mut impl FnMut() -> bool) -> Self {
        let Some(mut file) = open(profile, false) else {
            return Self::default();
        };
        Self::read(&mut file, cancelled).unwrap_or_default()
    }

    fn read(file: &mut File, cancelled: &mut impl FnMut() -> bool) -> io::Result<Self> {
        let len = file.metadata()?.len();
        if len > MAX_BYTES {
            return Ok(Self::default());
        }
        let start = len.saturating_sub(WINDOW);
        file.seek(SeekFrom::Start(start))?;
        let mut reader = BufReader::new(file.take(len - start));
        if start > 0 {
            reader.skip_until(b'\n')?;
        }
        let mut result = Self::default();
        let mut buf = Vec::new();
        while !cancelled() {
            buf.clear();
            if (&mut reader)
                .take(MAX_LINE + 1)
                .read_until(b'\n', &mut buf)?
                == 0
            {
                break;
            }
            if buf.len() as u64 > MAX_LINE {
                return Ok(Self::default());
            }
            if let Some(entry) = Entry::decode(&buf) {
                result.0.insert(entry.summary.id.clone(), entry);
            }
        }
        Ok(result)
    }

    pub(super) fn take(&mut self, id: &SessionId, dir: &Path) -> Lookup {
        let Some(entry) = self.0.remove(id.as_str()) else {
            return Lookup::Missing;
        };
        if Stamp::read(dir).as_ref() == Some(&entry.stamp) {
            Lookup::Hit(entry.summary)
        } else {
            Lookup::Stale
        }
    }
}

/// The manifest and both stamps must still describe the same publication.
/// A fork calls publish in its staging folder, so the caller gives us the
/// final directory, where an unpublished fork will have no stamp.
pub(super) fn publish(profile: &Path, dir: &Path, summary: SessionSummary, manifest: &[u8]) {
    let Some(stamp) = Stamp::read(dir) else {
        return;
    };
    if stamp.manifest.bytes != manifest.len() as u64 {
        return;
    }
    let Ok(fd) = openat(
        CWD,
        dir.join(MANIFEST_FILE),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    ) else {
        return;
    };
    let mut actual = Vec::new();
    if File::from(fd)
        .take(manifest.len() as u64 + 1)
        .read_to_end(&mut actual)
        .is_err()
        || actual != manifest
        || Stamp::read(dir).as_ref() != Some(&stamp)
    {
        return;
    }
    let Some(line) = (Entry { stamp, summary }).line() else {
        return;
    };
    let Some(mut file) = open(profile, true) else {
        return;
    };
    if flock(&file, FlockOperation::NonBlockingLockExclusive).is_err() {
        return;
    }
    let _ = append(&mut file, &line);
}

fn append(file: &mut File, line: &[u8]) -> io::Result<()> {
    let len = file.metadata()?.len();
    if len + 1 + line.len() as u64 > MAX_BYTES {
        return Ok(());
    }
    // Preserve a crash fragment but do not let it swallow the next put.
    if len > 0 {
        let mut last = [0];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            file.write_all(b"\n")?;
        }
    }
    file.write_all(line)
}
