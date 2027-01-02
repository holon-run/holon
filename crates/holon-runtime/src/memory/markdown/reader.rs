//! Anchor enumeration and every child open to the same no-follow directory.
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use holon_domain::runtime_ref::valid_memory_topic;

const MAX_MEMORY_DIR_SCAN_ENTRIES: usize = 256;
pub(super) const MAX_SCAN_BYTES: u64 = 4 * 1024 * 1024;

pub(super) enum ReadOutcome {
    Missing,
    Oversized,
    Found(Source),
}

pub(super) struct Directory {
    path: PathBuf,
    handle: File,
}

pub(super) struct Source {
    pub path: PathBuf,
    pub text: String,
    pub modified: DateTime<Utc>,
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

impl Directory {
    pub fn open(home: &Path) -> io::Result<Option<Self>> {
        let path = home.join("memory");
        let Some(metadata) = optional(fs::symlink_metadata(&path))? else {
            return Ok(None);
        };
        if !metadata.is_dir() {
            return Ok(None);
        }
        #[cfg(unix)]
        let handle = {
            use rustix::fs::{open, Mode, OFlags};
            File::from(open(
                &path,
                OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?)
        };
        #[cfg(windows)]
        let handle = {
            use std::os::windows::fs::OpenOptionsExt;
            // Open the reparse point itself, and deny delete sharing while pinned.
            let handle = File::options()
                .read(true)
                .share_mode(3)
                .custom_flags(0x00200000 | 0x02000000)
                .open(&path)?;
            if !handle.metadata()?.is_dir() {
                return Ok(None);
            }
            handle
        };
        Ok(Some(Self { path, handle }))
    }

    pub fn topics(&self) -> io::Result<(Vec<String>, bool)> {
        #[cfg(unix)]
        let mut entries = rustix::fs::Dir::read_from(&self.handle)?
            .filter(
                |entry| !matches!(entry, Ok(e) if matches!(e.file_name().to_bytes(), b"." | b"..")),
            )
            .map(|entry| Ok::<_, io::Error>(entry?.file_name().to_str().ok().map(str::to_owned)));
        #[cfg(windows)]
        let mut entries =
            fs::read_dir(&self.path)?.map(|entry| entry.map(|e| e.file_name().into_string().ok()));
        let mut names = BTreeSet::new();
        for name in entries.by_ref().take(MAX_MEMORY_DIR_SCAN_ENTRIES) {
            if let Some(name) = name? {
                if let Some(topic) = name.strip_suffix(".md").filter(|s| valid_memory_topic(s)) {
                    if !matches!(topic, "self" | "operator") {
                        names.insert(name);
                    }
                }
            }
        }
        // Only probe for overflow; do not inspect another filename.
        let partial = entries.next().transpose()?.is_some();
        let mut topics = vec!["self".to_string(), "operator".to_string()];
        topics.extend(
            names
                .into_iter()
                .map(|name| name[..name.len() - 3].to_owned()),
        );
        Ok((topics, partial))
    }

    fn open_file(&self, topic: &str) -> io::Result<Option<(PathBuf, File)>> {
        if !valid_memory_topic(topic) {
            return Ok(None);
        }
        let name = format!("{topic}.md");
        let path = self.path.join(&name);
        #[cfg(unix)]
        let file = {
            use rustix::fs::{openat, statat, AtFlags, FileType, Mode, OFlags};
            let Some(stat) = optional(
                statat(&self.handle, &name, AtFlags::SYMLINK_NOFOLLOW).map_err(Into::into),
            )?
            else {
                return Ok(None);
            };
            if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                return Ok(None);
            }
            let flags = OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            File::from(openat(&self.handle, &name, flags, Mode::empty())?)
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            if !optional(fs::symlink_metadata(&path))?.is_some_and(|m| m.is_file()) {
                return Ok(None);
            }
            File::options()
                .read(true)
                .custom_flags(0x00200000)
                .open(&path)?
        };
        Ok(Some((path, file)))
    }

    pub fn read(&self, topic: &str, bounded: bool) -> io::Result<ReadOutcome> {
        let Some((path, mut file)) = self.open_file(topic)? else {
            return Ok(ReadOutcome::Missing);
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Ok(ReadOutcome::Missing);
        }
        if bounded && metadata.len() > MAX_SCAN_BYTES {
            return Ok(ReadOutcome::Oversized);
        }
        let mut bytes = Vec::new();
        if bounded {
            file.take(MAX_SCAN_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_SCAN_BYTES {
                return Ok(ReadOutcome::Oversized);
            }
        } else {
            file.read_to_end(&mut bytes)?;
        }
        let text =
            String::from_utf8(bytes).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        Ok(ReadOutcome::Found(Source {
            path,
            text,
            modified: metadata.modified()?.into(),
        }))
    }
}
