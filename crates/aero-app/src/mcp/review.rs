//! Durable review requests shared by the MCP process and the desktop app.

use std::fs::{self, File, OpenOptions};
use std::io::BufReader;
use std::path::{Path, PathBuf};

use aero_core::transaction::FileChange;
use aero_core::{Workspace, WorkspaceError, WorkspacePath, identity};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Proposal {
    id: String,
    client: String,
    path: String,
    before: Option<String>,
    after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Preview {
    pub id: String,
    pub client: String,
    pub path: String,
    pub removed: String,
    pub added: String,
}

impl Proposal {
    pub(super) fn new(client: &str, path: &WorkspacePath, before: Option<String>, after: String) -> Self {
        Self {
            id: identity::new_block_id(),
            client: client.to_owned(),
            path: path.to_string(),
            before,
            after,
        }
    }

    pub(super) fn enqueue(&self, data: &Path, workspace: &Workspace) -> Result<&str, String> {
        let directory = directory(data, workspace.id()).map_err(|e| e.to_string())?;
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let mut file = tempfile::NamedTempFile::new_in(&directory).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, self).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist_noclobber(directory.join(format!("{}.json", self.id))).map_err(|e| e.to_string())?;
        Ok(&self.id)
    }

    pub(super) fn file_change(self, workspace: &Workspace) -> Result<FileChange, String> {
        let path = super::note_path(workspace, &self.path)?;
        Ok(FileChange {
            path,
            before: self.before.map(String::into_bytes),
            after: Some(self.after.into_bytes()),
        })
    }

    fn preview(self) -> Preview {
        let before: Vec<_> = self.before.as_deref().unwrap_or_default().split_inclusive('\n').collect();
        let after: Vec<_> = self.after.split_inclusive('\n').collect();
        let prefix = before.iter().zip(&after).take_while(|(a, b)| a == b).count();
        let suffix = before[prefix..]
            .iter()
            .rev()
            .zip(after[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        Preview {
            id: self.id,
            client: self.client,
            path: self.path,
            removed: before[prefix..before.len() - suffix].concat(),
            added: after[prefix..after.len() - suffix].concat(),
        }
    }
}

fn directory(data: &Path, workspace_id: &str) -> Result<PathBuf, std::io::Error> {
    if !super::valid_workspace_id(workspace_id) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Workspace ID 无效。"));
    }
    Ok(data.join("mcp-review").join(workspace_id))
}

/// The queue is append-only until a request is resolved. Paths also identify the list revision.
///
/// # Errors
///
/// Returns an error if the queue cannot be read.
pub(crate) fn entries(data: &Path, workspace_id: &str) -> Result<Vec<PathBuf>, std::io::Error> {
    let entries = match fs::read_dir(directory(data, workspace_id)?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json") && entry.file_type()?.is_file() {
            files.push(path);
        }
    }
    files.sort_unstable();
    Ok(files)
}

/// Load display data for a queue revision. An entry can disappear as another process resolves it.
///
/// # Errors
///
/// Returns an error if any remaining proposal is unreadable.
pub(crate) fn previews(entries: &[PathBuf]) -> Result<Vec<Preview>, String> {
    entries
        .iter()
        .filter_map(|path| match File::open(path) {
            Ok(file) => Some(read(file, path).map(Proposal::preview)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => Some(Err(error.to_string())),
        })
        .collect()
}

fn read(file: File, path: &Path) -> Result<Proposal, String> {
    let proposal: Proposal = serde_json::from_reader(BufReader::new(file)).map_err(|e| e.to_string())?;
    if path.file_stem().and_then(|name| name.to_str()) != Some(proposal.id.as_str()) {
        return Err("待审阅变更的 ID 与文件不匹配。".into());
    }
    Ok(proposal)
}

/// Resolve a pending entry. Failed or stale writes leave the proposal available for review.
///
/// # Errors
///
/// Returns an error if the proposal is already claimed, unreadable, stale, or could not be resolved.
pub(crate) fn apply<T>(
    data: &Path,
    workspace: &Workspace,
    id: &str,
    apply: impl FnOnce(FileChange) -> Result<T, String>,
) -> Result<T, String> {
    resolve(data, workspace.id(), id, |proposal| apply(proposal.file_change(workspace)?))
}

/// Remove a pending entry while leaving the note as saved.
/// # Errors
/// Returns an error if the entry cannot be resolved.
pub(crate) fn reject(data: &Path, workspace_id: &str, id: &str) -> Result<(), String> {
    resolve(data, workspace_id, id, |_| Ok(()))
}

fn resolve<T>(
    data: &Path,
    workspace_id: &str,
    id: &str,
    apply: impl FnOnce(Proposal) -> Result<T, String>,
) -> Result<T, String> {
    if !identity::is_block_id(id) {
        return Err("待审阅变更 ID 无效。".into());
    }
    let path = directory(data, workspace_id).map_err(|e| e.to_string())?.join(format!("{id}.json"));
    let file = File::open(&path).map_err(|e| e.to_string())?;
    file.try_lock().map_err(|e| format!("待审阅变更正在处理：{e}"))?;
    if !path.is_file() {
        return Err("这项变更已处理。".into());
    }
    let proposal = read(file.try_clone().map_err(|e| e.to_string())?, &path)?;
    let result = apply(proposal)?;
    fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok(result)
}

/// Serialize reviewed and explicitly authorized MCP disk changes across local processes.
/// # Errors
/// Returns a lock or disk operation error.
pub(crate) fn with_write_lock<T>(
    data: &Path,
    workspace: &Workspace,
    work: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let directory = directory(data, workspace.id()).map_err(|e| e.to_string())?;
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("write.lock"))
        .map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    work()
}

pub(super) fn apply_direct(workspace: &Workspace, change: &FileChange) -> Result<(), WorkspaceError> {
    let after = change.after.as_deref().expect("MCP writes always have an after image");
    match &change.before {
        Some(before) => workspace.replace_bytes(&change.path, before, after),
        None => workspace.create_bytes(&change.path, after),
    }
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::files::{Operation, execute_test};

    #[test]
    fn review_applies_one_change_keeps_stale_proposal_and_allows_rejection() {
        let data = tempfile::tempdir().expect("app data fixture");
        let notes = tempfile::tempdir().expect("Workspace fixture");
        let workspace = Workspace::open(notes.path()).expect("open test Workspace");
        let path = WorkspacePath::new("note.md").expect("note path");
        fs::write(workspace.fs_path(&path), "Original\n").expect("write note fixture");
        let valid = Proposal::new("Test", &path, Some("Original\n".into()), "New\n".into());
        let stale = Proposal::new("Test", &path, Some("Different\n".into()), "Stale\n".into());
        valid.enqueue(data.path(), &workspace).expect("enqueue valid change");
        stale.enqueue(data.path(), &workspace).expect("enqueue conflicting change");
        let queue = entries(data.path(), workspace.id()).expect("list reviews");
        assert_eq!(queue.len(), 2);
        let previews = previews(&queue).expect("preview both proposals");
        let first = previews.iter().find(|p| p.id == valid.id).expect("preview valid");
        assert_eq!((&*first.removed, &*first.added), ("Original\n", "New\n"));
        let error = execute_test(
            &workspace,
            Operation::ApplyMcpReview {
                ids: vec![valid.id, stale.id.clone()],
                data: data.path().into(),
                journal: data.path().join("journal"),
            },
        )
        .expect("run review operation");
        assert!(error.is_some(), "stale proposal should be reported");
        assert_eq!(fs::read_to_string(workspace.fs_path(&path)).expect("read approved note"), "New\n");
        assert_eq!(entries(data.path(), workspace.id()).expect("review queue").len(), 1);
        reject(data.path(), workspace.id(), &stale.id).expect("reject stale proposal");
        assert!(entries(data.path(), workspace.id()).expect("review queue").is_empty());
    }
}
