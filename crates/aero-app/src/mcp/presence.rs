//! Share live MCP connection counts with desktop windows in the same app data directory.

use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use uuid::Uuid;

pub(super) enum Kind {
    Client,
    Request,
}

pub(super) struct Lease {
    _file: File,
    path: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) clients: usize,
    pub(crate) requests: usize,
}

impl Lease {
    pub(super) fn open(data: &Path, workspace: &str, kind: Kind) -> io::Result<Self> {
        let directory = directory(data, workspace)?;
        fs::create_dir_all(&directory)?;
        let staging = tempfile::NamedTempFile::new_in(&directory)?;
        staging.as_file().lock()?;
        let extension = match kind {
            Kind::Client => "client",
            Kind::Request => "request",
        };
        let path = directory.join(Uuid::new_v4().simple().to_string()).with_extension(extension);
        // Publish only after locking, so the reader never sees a partially created lease.
        let file = staging.persist_noclobber(&path)?;
        Ok(Self { _file: file, path })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn directory(data: &Path, workspace: &str) -> io::Result<PathBuf> {
    if !super::valid_workspace_id(workspace) {
        return Err(io::Error::new(ErrorKind::InvalidInput, "Workspace ID 无效。"));
    }
    Ok(data.join("mcp-presence").join(workspace))
}

/// Count held leases and remove any unlocked files left behind by an exited process.
pub(crate) fn counts(data: &Path, workspace: &str) -> io::Result<Counts> {
    let mut counts = Counts::default();
    let entries = match fs::read_dir(directory(data, workspace)?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(counts),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        let counter = match path.extension().and_then(|extension| extension.to_str()) {
            Some("client") => &mut counts.clients,
            Some("request") => &mut counts.requests,
            _ => continue,
        };
        if !path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| Uuid::parse_str(stem).is_ok())
        {
            continue;
        }
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => continue,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        match file.try_lock_shared() {
            Err(TryLockError::WouldBlock) => *counter += 1,
            // Only the owner and scanners remove this uniquely named file.
            Ok(()) => {
                let _ = fs::remove_file(path);
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_live_leases_by_workspace_and_discards_unlocked_markers() {
        let data = tempfile::tempdir().unwrap();
        let first = Lease::open(data.path(), "notes", Kind::Client).unwrap();
        let second = Lease::open(data.path(), "notes", Kind::Client).unwrap();
        let request = Lease::open(data.path(), "notes", Kind::Request).unwrap();
        let other = Lease::open(data.path(), "other", Kind::Client).unwrap();
        let stale = first.path.with_file_name(format!("{}.client", Uuid::new_v4()));
        File::create(&stale).unwrap();

        assert_eq!(counts(data.path(), "notes").unwrap(), Counts { clients: 2, requests: 1 });
        assert!(!stale.exists());
        assert_eq!(counts(data.path(), "other").unwrap(), Counts { clients: 1, requests: 0 });
        drop((first, request, other));
        assert_eq!(counts(data.path(), "notes").unwrap(), Counts { clients: 1, requests: 0 });
        drop(second);
        assert_eq!(counts(data.path(), "notes").unwrap(), Counts::default());
    }
}
