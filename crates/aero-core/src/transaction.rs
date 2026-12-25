//! Recoverable multi-file writes. Each file is atomic; the workspace is journaled.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{Workspace, WorkspacePath};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub struct FileChange {
    pub path: WorkspacePath,
    /// None means create-only; Some is the exact version observed before preparation.
    pub before: Option<Vec<u8>>,
    /// None means delete.
    pub after: Option<Vec<u8>>,
}

impl FileChange {
    pub fn reverse(&self) -> Self {
        Self { path: self.path.clone(), before: self.after.clone(), after: self.before.clone() }
    }
}

#[derive(Clone, Debug)]
pub struct DirectoryChange {
    pub path: WorkspacePath,
    pub before: bool,
    pub after: bool,
}

impl DirectoryChange {
    pub fn reverse(&self) -> Self {
        Self { path: self.path.clone(), before: self.after, after: self.before }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Prepared,
    Committing,
    Committed,
    RollingBack,
}

#[derive(Serialize, Deserialize)]
struct Record {
    path: String,
    before: Option<String>,
    after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restore: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct DirectoryRecord {
    path: String,
    before: bool,
    after: bool,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u8,
    #[serde(rename = "vault")]
    workspace: String,
    phase: Phase,
    files: Vec<Record>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    directories: Vec<DirectoryRecord>,
}

/// A prepared journal with the byte images needed to commit or recover a multi-file operation.
pub struct Transaction {
    directory: PathBuf,
    manifest: Manifest,
    changes: Vec<FileChange>,
    observations: Vec<FileChange>,
    restorations: HashMap<WorkspacePath, Vec<u8>>,
}

fn directory_check(workspace: &Workspace, path: &WorkspacePath, exists: bool) -> Result<(), String> {
    workspace.validate_local_path(path).map_err(|e| e.to_string())?;
    match fs::symlink_metadata(workspace.fs_path(path)) {
        Ok(metadata) if exists && metadata.is_dir() => Ok(()),
        Err(error) if !exists && error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(format!("目录版本冲突：{path}")),
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:016x}", crate::parse::hash_bytes(bytes))
}

fn current(workspace: &Workspace, path: &WorkspacePath) -> Result<Option<Vec<u8>>, String> {
    workspace.validate_local_path(path).map_err(|e| e.to_string())?;
    match workspace.read_bytes(path) {
        Ok((bytes, _)) => Ok(Some(bytes)),
        Err(crate::WorkspaceError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(error) => Err(error.to_string()),
    }
}

fn check(workspace: &Workspace, change: &FileChange, expected: &Option<Vec<u8>>) -> Result<(), String> {
    if &current(workspace, &change.path)? != expected {
        return Err(format!("文件版本冲突：{}", change.path));
    }
    if change.before == change.after {
        return Ok(());
    }
    check_writable(workspace, &change.path)
}

/// Check whether a transaction can write the file or its closest existing directory.
///
/// # Errors
///
/// Returns an error for a path outside the workspace or a read-only file or directory.
pub fn check_writable(workspace: &Workspace, path: &WorkspacePath) -> Result<(), String> {
    workspace.validate_local_path(path).map_err(|e| e.to_string())?;
    let path = workspace.fs_path(path);
    if let Ok(metadata) = fs::metadata(&path)
        && metadata.permissions().readonly()
    {
        return Err(format!("文件只读：{}", path.display()));
    }
    let mut directory = path.parent();
    while let Some(dir) = directory {
        match fs::metadata(dir) {
            Ok(meta) if meta.permissions().readonly() => return Err(format!("目录只读：{}", dir.display())),
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => directory = dir.parent(),
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<(), String> {
    File::open(path).and_then(|file| file.sync_all()).map_err(|e| e.to_string())
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| e.to_string())?;
    file.write_all(bytes).and_then(|_| file.sync_all()).map_err(|e| e.to_string())
}

fn apply(
    workspace: &Workspace,
    change: &FileChange,
    expected: &Option<Vec<u8>>,
    after: &Option<Vec<u8>>,
) -> Result<(), String> {
    check(workspace, change, expected)?;
    if expected == after {
        return Ok(());
    }
    match (expected, after) {
        (None, Some(bytes)) => {
            workspace.create_bytes(&change.path, bytes).map_err(|e| e.to_string())?;
        }
        (Some(previous), Some(bytes)) => {
            workspace.replace_bytes(&change.path, previous, bytes).map_err(|e| e.to_string())?;
        }
        (Some(_), None) => {
            fs::remove_file(workspace.fs_path(&change.path)).map_err(|e| e.to_string())?;
        }
        (None, None) => return Ok(()),
    }
    let path = workspace.fs_path(&change.path);
    if after.is_some() {
        File::open(&path).and_then(|file| file.sync_all()).map_err(|e| e.to_string())?;
    }
    if let Some(parent) = path.parent() {
        sync_directory(parent)?;
    }
    Ok(())
}

impl Transaction {
    /// Check the observed versions and persist a journal before changing participant files.
    ///
    /// # Errors
    ///
    /// Returns an error when participants repeat, their disk versions differ, or the journal cannot be written.
    pub fn prepare(workspace: &Workspace, root: &Path, changes: Vec<FileChange>) -> Result<Self, String> {
        Self::prepare_restoring(workspace, root, changes, HashMap::new())
    }

    /// Pending cuts already changed their source before this transaction.
    /// Their recovery image therefore differs from the version being validated.
    ///
    /// # Errors
    ///
    /// Returns the errors from [`Self::prepare`] and rejects a restoration without a matching participant.
    pub fn prepare_restoring(
        workspace: &Workspace,
        root: &Path,
        changes: Vec<FileChange>,
        restorations: HashMap<WorkspacePath, Vec<u8>>,
    ) -> Result<Self, String> {
        Self::prepare_with(workspace, root, changes, restorations, || Ok(()))
    }

    fn prepare_with(
        workspace: &Workspace,
        root: &Path,
        changes: Vec<FileChange>,
        restorations: HashMap<WorkspacePath, Vec<u8>>,
        mut checkpoint: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        let mut paths = HashSet::new();
        for change in &changes {
            if !paths.insert(change.path.clone()) {
                return Err(format!("事务含重复文件：{}", change.path));
            }
            check(workspace, change, &change.before)?;
        }
        if restorations.keys().any(|path| !paths.contains(path)) {
            return Err("恢复来源不在事务参与文件中".into());
        }
        let (observations, changes): (Vec<_>, Vec<_>) = changes
            .into_iter()
            .partition(|change| change.before == change.after && !restorations.contains_key(&change.path));
        fs::create_dir_all(root).map_err(|e| e.to_string())?;
        let directory = root.join(ulid::Ulid::generate().to_string().to_ascii_lowercase());
        fs::create_dir(&directory).map_err(|e| e.to_string())?;
        checkpoint()?;
        let records = changes
            .iter()
            .map(|change| Record {
                path: change.path.as_str().into(),
                before: change.before.as_deref().map(digest),
                after: change.after.as_deref().map(digest),
                restore: restorations.get(&change.path).map(|b| digest(b)),
            })
            .collect();
        let mut transaction = Self {
            directory,
            changes,
            observations,
            restorations,
            manifest: Manifest {
                version: 1,
                workspace: workspace.id().into(),
                phase: Phase::Prepared,
                files: records,
                directories: Vec::new(),
            },
        };
        for (i, change) in transaction.changes.iter().enumerate() {
            for (name, bytes) in [("before", &change.before), ("after", &change.after)] {
                if let Some(bytes) = bytes {
                    write_synced(&transaction.directory.join(format!("{i}.{name}")), bytes)?;
                    checkpoint()?;
                }
            }
            if let Some(bytes) = transaction.restorations.get(&change.path) {
                write_synced(&transaction.directory.join(format!("{i}.restore")), bytes)?;
                checkpoint()?;
            }
        }
        transaction.phase(Phase::Prepared)?;
        checkpoint()?;
        sync_directory(root)?;
        checkpoint()?;
        Ok(transaction)
    }

    pub fn prepare_paths(
        workspace: &Workspace,
        root: &Path,
        changes: Vec<FileChange>,
        directories: &[DirectoryChange],
    ) -> Result<Self, String> {
        let mut seen = HashSet::new();
        for directory in directories {
            if !seen.insert(directory.path.clone()) {
                return Err("目录事务含重复路径".into());
            }
            directory_check(workspace, &directory.path, directory.before)?;
            if directory.before != directory.after {
                check_writable(workspace, &directory.path)?;
            }
        }
        let mut transaction = Self::prepare(workspace, root, changes)?;
        transaction.manifest.directories = directories
            .iter()
            .map(|dir| DirectoryRecord { path: dir.path.to_string(), before: dir.before, after: dir.after })
            .collect();
        transaction.phase(Phase::Prepared)?;
        Ok(transaction)
    }

    fn directory_phase(&self, workspace: &Workspace, after: bool, create: bool) -> Result<(), String> {
        let mut directories: Vec<_> = self
            .manifest
            .directories
            .iter()
            .filter(|dir| (if after { dir.after } else { dir.before }) == create)
            .collect();
        directories.sort_by_key(|dir| dir.path.matches('/').count());
        if !create {
            directories.reverse();
        }
        for dir in directories {
            let path = WorkspacePath::new(&dir.path).map_err(|e| e.to_string())?;
            workspace.validate_local_path(&path).map_err(|e| e.to_string())?;
            let absolute = workspace.fs_path(&path);
            if create {
                fs::create_dir_all(&absolute).map_err(|e| e.to_string())?;
                sync_directory(&absolute)?;
            } else if absolute.exists() {
                fs::remove_dir(&absolute)
                    .map_err(|e| format!("目录已变化或不为空，保留目录 {}：{e}", dir.path))?;
            }
            if let Some(parent) = absolute.parent()
                && parent.exists()
            {
                sync_directory(parent)?;
            }
        }
        Ok(())
    }

    /// Directory containing the durable manifest and the participant byte images.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn phase(&mut self, phase: Phase) -> Result<(), String> {
        self.manifest.phase = phase;
        let bytes = toml::to_string(&self.manifest).map_err(|e| e.to_string())?;
        let temp = self.directory.join("manifest.next");
        if temp.exists() {
            fs::remove_file(&temp).map_err(|e| e.to_string())?;
        }
        write_synced(&temp, bytes.as_bytes())?;
        fs::rename(&temp, self.directory.join("manifest.toml")).map_err(|e| e.to_string())?;
        sync_directory(&self.directory)
    }

    /// Recheck all participants, publish the writes, and return the changes for undo.
    ///
    /// # Errors
    ///
    /// Returns an error on validation, write, or journal failure. A failed rollback leaves its journal for recovery.
    pub fn commit(self, workspace: &Workspace) -> Result<Vec<FileChange>, String> {
        self.commit_checked(workspace, || Ok(()))
    }

    /// Recheck an additional workspace invariant before writing and before sealing the journal.
    ///
    /// # Errors
    ///
    /// Returns commit or validation errors and rolls back the transaction on failure.
    pub fn commit_checked(
        self,
        workspace: &Workspace,
        validate: impl FnMut() -> Result<(), String>,
    ) -> Result<Vec<FileChange>, String> {
        self.commit_with(workspace, validate, |_| Ok(()))
    }

    /// Restore pending cuts and discard a prepared journal.
    ///
    /// # Errors
    ///
    /// Returns an error when a cut source has changed again or the rollback or cleanup fails.
    pub fn cancel(mut self, workspace: &Workspace) -> Result<(), String> {
        self.rollback(workspace)
    }

    fn commit_with(
        mut self,
        workspace: &Workspace,
        mut validate: impl FnMut() -> Result<(), String>,
        mut hook: impl FnMut(usize) -> Result<(), String>,
    ) -> Result<Vec<FileChange>, String> {
        let commit = (|| {
            // Validate all participants again before the first write.
            for change in self.changes.iter().chain(&self.observations) {
                check(workspace, change, &change.before)?;
            }
            for dir in &self.manifest.directories {
                directory_check(
                    workspace,
                    &WorkspacePath::new(&dir.path).map_err(|e| e.to_string())?,
                    dir.before,
                )?;
            }
            validate()?;
            self.phase(Phase::Committing)?;
            self.directory_phase(workspace, true, true)?;
            for (i, change) in self.changes.iter().enumerate() {
                apply(workspace, change, &change.before, &change.after)?;
                hook(i)?;
            }
            // A checked reference or an earlier participant may change while
            // later files are written. Revalidate before sealing the journal.
            for change in &self.changes {
                check(workspace, change, &change.after)?;
            }
            for change in &self.observations {
                check(workspace, change, &change.before)?;
            }
            self.directory_phase(workspace, true, false)?;
            validate()?;
            self.phase(Phase::Committed)
        })();
        if let Err(cause) = commit {
            let rollback = self.rollback(workspace);
            return Err(match rollback {
                Ok(()) => format!("事务失败，已恢复原内容：{cause}"),
                Err(error) => {
                    format!("事务失败：{cause}；恢复冲突：{error}；恢复副本：{}", self.directory.display())
                }
            });
        }
        // A failed cleanup is harmless: committed journals are idempotently checked on startup.
        let _ = fs::remove_dir_all(&self.directory);
        Ok(self.changes)
    }

    fn rollback(&mut self, workspace: &Workspace) -> Result<(), String> {
        // Before commit starts, only pending cuts may have changed the workspace.
        // Keep the Prepared phase so an interrupted cancellation follows the same rule on recovery.
        let prepared = self.manifest.phase == Phase::Prepared;
        if !prepared {
            self.phase(Phase::RollingBack)?;
        }
        let mut conflicts = Vec::new();
        if !prepared && let Err(error) = self.directory_phase(workspace, false, true) {
            conflicts.push(error);
        }
        for change in self.changes.iter().rev() {
            let restoration = self.restorations.get(&change.path);
            if prepared && restoration.is_none() {
                continue;
            }
            let restore = restoration.cloned().or_else(|| change.before.clone());
            match current(workspace, &change.path) {
                Ok(value) if value == restore => {}
                Ok(value) if value == change.before || (!prepared && value == change.after) => {
                    let recovery = FileChange { path: change.path.clone(), before: value, after: restore };
                    if let Err(error) = apply(workspace, &recovery, &recovery.before, &recovery.after) {
                        conflicts.push(error);
                    }
                }
                Ok(_) => conflicts.push(format!("{} 已被外部修改，保留当前文件", change.path)),
                Err(error) => conflicts.push(error),
            }
        }
        if !prepared && let Err(error) = self.directory_phase(workspace, false, false) {
            conflicts.push(error);
        }
        if conflicts.is_empty() {
            fs::remove_dir_all(&self.directory).map_err(|e| e.to_string())?;
            Ok(())
        } else {
            Err(conflicts.join("；"))
        }
    }

    fn load(workspace: &Workspace, directory: PathBuf) -> Result<Self, String> {
        let source = fs::read_to_string(directory.join("manifest.toml")).map_err(|e| e.to_string())?;
        let manifest: Manifest = toml::from_str(&source).map_err(|e| e.to_string())?;
        if manifest.version != 1 || manifest.workspace != workspace.id() {
            return Err("事务日志版本或 Workspace 不匹配".into());
        }
        let mut directory_paths = HashSet::new();
        for dir in &manifest.directories {
            let path = WorkspacePath::new(&dir.path).map_err(|e| e.to_string())?;
            workspace.validate_local_path(&path).map_err(|e| e.to_string())?;
            if !directory_paths.insert(path) {
                return Err("事务日志含重复目录".into());
            }
        }
        let mut paths = HashSet::new();
        let mut changes = Vec::new();
        let mut restorations = HashMap::new();
        for (i, record) in manifest.files.iter().enumerate() {
            let path = WorkspacePath::new(&record.path).map_err(|e| e.to_string())?;
            if !paths.insert(path.clone()) {
                return Err("事务日志含重复文件".into());
            }
            let read = |name, hash: &Option<String>| -> Result<Option<Vec<u8>>, String> {
                let Some(hash) = hash else { return Ok(None) };
                let bytes = fs::read(directory.join(format!("{i}.{name}"))).map_err(|e| e.to_string())?;
                if &digest(&bytes) != hash {
                    return Err("恢复镜像校验失败".into());
                }
                Ok(Some(bytes))
            };
            let before = read("before", &record.before)?;
            let after = read("after", &record.after)?;
            if let Some(bytes) = read("restore", &record.restore)? {
                restorations.insert(path.clone(), bytes);
            }
            changes.push(FileChange { path, before, after });
        }
        Ok(Self { directory, manifest, changes, observations: Vec::new(), restorations })
    }
}

/// Must finish before opening writable editors. Conflicts retain all journal versions.
///
/// # Errors
///
/// Returns journal read and validation errors, rollback conflicts, or failures removing completed journals.
pub fn recover(workspace: &Workspace, root: &Path) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    let mut errors = Vec::new();
    for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        let directory = entry.path();
        if !directory.join("manifest.toml").exists() {
            continue;
        }
        let result = (|| {
            let mut transaction = Transaction::load(workspace, directory.clone())?;
            if transaction.manifest.phase == Phase::Committed {
                for change in &transaction.changes {
                    if current(workspace, &change.path)? != change.after {
                        return Err(format!("已提交事务的 {} 有新版本，保留日志供恢复", change.path));
                    }
                }
                for dir in &transaction.manifest.directories {
                    directory_check(
                        workspace,
                        &WorkspacePath::new(&dir.path).map_err(|e| e.to_string())?,
                        dir.after,
                    )?;
                }
                fs::remove_dir_all(&directory).map_err(|e| e.to_string())
            } else {
                transaction.rollback(workspace)
            }
        })();
        if let Err(error) = result {
            errors.push(format!("{}：{error}", directory.display()));
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_path_recovery_checks_directory_versions() {
        let (_temp, workspace, root, changes) = fixture();
        let path = WorkspacePath::new("new-empty").unwrap();
        let mut tx = Transaction::prepare_paths(
            &workspace,
            &root,
            changes,
            &[DirectoryChange { path: path.clone(), before: false, after: true }],
        )
        .unwrap();
        for change in &tx.changes {
            apply(&workspace, change, &change.before, &change.after).unwrap();
        }
        tx.phase(Phase::Committed).unwrap();
        assert!(
            recover(&workspace, &root).is_err(),
            "a committed empty directory must not disappear unnoticed"
        );
        fs::create_dir(workspace.fs_path(&path)).unwrap();
        recover(&workspace, &root).unwrap();
    }

    #[test]
    fn interrupted_path_transaction_restores_empty_directories_and_bytes() {
        for committed_files in 0..=2 {
            let (_temp, workspace, root, _) = fixture();
            let from = WorkspacePath::new("old/file.bin").unwrap();
            let to = WorkspacePath::new("new/file.bin").unwrap();
            workspace.create_bytes(&from, b"resource").unwrap();
            fs::create_dir(workspace.root().join("old/empty")).unwrap();
            let changes = vec![
                FileChange { path: to.clone(), before: None, after: Some(b"resource".to_vec()) },
                FileChange { path: from.clone(), before: Some(b"resource".to_vec()), after: None },
            ];
            let dirs = [
                DirectoryChange { path: WorkspacePath::new("old").unwrap(), before: true, after: false },
                DirectoryChange {
                    path: WorkspacePath::new("old/empty").unwrap(),
                    before: true,
                    after: false,
                },
                DirectoryChange { path: WorkspacePath::new("new").unwrap(), before: false, after: true },
                DirectoryChange {
                    path: WorkspacePath::new("new/empty").unwrap(),
                    before: false,
                    after: true,
                },
            ];
            let mut tx = Transaction::prepare_paths(&workspace, &root, changes, &dirs).unwrap();
            tx.phase(Phase::Committing).unwrap();
            tx.directory_phase(&workspace, true, true).unwrap();
            for change in tx.changes.iter().take(committed_files) {
                apply(&workspace, change, &change.before, &change.after).unwrap();
            }
            if committed_files == 2 {
                tx.directory_phase(&workspace, true, false).unwrap();
            }
            drop(tx);
            recover(&workspace, &root).unwrap();
            assert_eq!(workspace.read_bytes(&from).unwrap().0, b"resource");
            assert!(workspace.root().join("old/empty").is_dir());
            assert!(!workspace.root().join("new").exists());
        }
    }

    #[test]
    fn observations_are_checked_without_journaling_or_requiring_write_access() {
        let (_temp, workspace, root, mut changes) = fixture();
        let path = WorkspacePath::new("read-only.md").unwrap();
        workspace.create_bytes(&path, b"observed").unwrap();
        let original = fs::metadata(workspace.fs_path(&path)).unwrap().permissions();
        let mut permissions = original.clone();
        permissions.set_readonly(true);
        fs::set_permissions(workspace.fs_path(&path), permissions).unwrap();
        changes.push(FileChange {
            path: path.clone(),
            before: Some(b"observed".to_vec()),
            after: Some(b"observed".to_vec()),
        });
        let transaction = Transaction::prepare(&workspace, &root, changes.clone()).unwrap();
        assert_eq!(transaction.manifest.files.len(), 2);
        transaction.commit(&workspace).unwrap();
        let transaction =
            Transaction::prepare(&workspace, &root, changes.iter().map(FileChange::reverse).collect())
                .unwrap();
        fs::set_permissions(workspace.fs_path(&path), original).unwrap();
        fs::write(workspace.fs_path(&path), b"external").unwrap();
        assert!(transaction.commit(&workspace).is_err());
        assert_eq!(workspace.read_bytes(&changes[0].path).unwrap().0, b"changed");
    }

    fn fixture() -> (tempfile::TempDir, Workspace, PathBuf, Vec<FileChange>) {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("workspace")).unwrap();
        let workspace = Workspace::open(temp.path().join("workspace")).unwrap();
        let first = WorkspacePath::new("first.md").unwrap();
        workspace.create_bytes(&first, b"first").unwrap();
        let changes = vec![
            FileChange { path: first, before: Some(b"first".to_vec()), after: Some(b"changed".to_vec()) },
            FileChange {
                path: WorkspacePath::new("second.md").unwrap(),
                before: None,
                after: Some(b"created".to_vec()),
            },
        ];
        let root = temp.path().join("journal");
        (temp, workspace, root, changes)
    }

    #[test]
    fn failure_rolls_back_every_written_file_and_creation() {
        for failure in 0..2 {
            let (_temp, workspace, root, changes) = fixture();
            let tx = Transaction::prepare(&workspace, &root, changes.clone()).unwrap();
            assert!(
                tx.commit_with(
                    &workspace,
                    || Ok(()),
                    |i| if i == failure { Err("injected failure".into()) } else { Ok(()) }
                )
                .is_err()
            );
            for change in changes {
                assert_eq!(current(&workspace, &change.path).unwrap(), change.before);
            }
        }
    }

    #[test]
    fn interrupted_mirror_and_manifest_publication_leave_the_uncut_source_on_disk() {
        for failure in 0..7 {
            let (_temp, workspace, root, mut changes) = fixture();
            let source = changes[0].path.clone();
            changes[0].after = Some(b"cut source".to_vec());
            let destination = changes[1].path.clone();
            let mut step = 0;
            let result = Transaction::prepare_with(&workspace, &root, changes, HashMap::new(), || {
                step += 1;
                if step == failure + 1 { Err("interrupted during preparation".into()) } else { Ok(()) }
            });
            // Directory, three images, manifest and its parent are the six checkpoints.
            if failure == 6 {
                assert!(result.is_ok());
            } else {
                assert!(result.is_err(), "checkpoint {failure}");
            }
            recover(&workspace, &root).unwrap();
            assert_eq!(workspace.read_bytes(&source).unwrap().0, b"first", "checkpoint {failure}");
            assert!(!workspace.exists(&destination), "checkpoint {failure}");
        }
    }

    #[test]
    fn prepared_transaction_preserves_external_files_and_restores_pending_cut() {
        #[derive(Debug)]
        enum Action {
            Cancel,
            Commit,
            Recover,
        }
        for action in [Action::Cancel, Action::Commit, Action::Recover] {
            let (_temp, workspace, root, mut changes) = fixture();
            let destination = changes[1].path.clone();
            let source = WorkspacePath::new("cut.md").unwrap();
            workspace.create_bytes(&source, b"cut state").unwrap();
            changes.push(FileChange {
                path: source.clone(),
                before: Some(b"cut state".to_vec()),
                after: Some(b"cut state".to_vec()),
            });
            let tx = Transaction::prepare_restoring(
                &workspace,
                &root,
                changes,
                HashMap::from([(source.clone(), b"original".to_vec())]),
            )
            .unwrap();
            // Another writer publishes the same bytes planned for this create-only change.
            workspace.create_bytes(&destination, b"created").unwrap();
            match action {
                Action::Cancel => tx.cancel(&workspace).unwrap(),
                Action::Commit => assert!(tx.commit(&workspace).is_err()),
                Action::Recover => recover(&workspace, &root).unwrap(),
            }
            assert_eq!(workspace.read_bytes(&destination).unwrap().0, b"created", "{action:?}");
            assert_eq!(workspace.read_bytes(&source).unwrap().0, b"original", "{action:?}");
        }
    }

    #[test]
    fn changes_during_commit_are_detected_before_success() {
        for participant in [false, true] {
            let (_temp, workspace, root, mut changes) = fixture();
            let observed = WorkspacePath::new("observed.md").unwrap();
            workspace.create_bytes(&observed, b"reference").unwrap();
            changes.push(FileChange {
                path: observed.clone(),
                before: Some(b"reference".to_vec()),
                after: Some(b"reference".to_vec()),
            });
            let changed = if participant { changes[0].path.clone() } else { observed };
            let tx = Transaction::prepare(&workspace, &root, changes.clone()).unwrap();
            let journal = tx.directory.clone();
            assert!(
                tx.commit_with(
                    &workspace,
                    || Ok(()),
                    |i| {
                        if i == 1 {
                            workspace.write_bytes(&changed, b"external").map_err(|e| e.to_string())?;
                        }
                        Ok(())
                    }
                )
                .is_err()
            );
            assert_eq!(workspace.read_bytes(&changed).unwrap().0, b"external");
            assert_eq!(current(&workspace, &changes[1].path).unwrap(), None);
            if participant {
                assert!(journal.join("0.before").exists());
            } else {
                assert_eq!(current(&workspace, &changes[0].path).unwrap(), changes[0].before);
            }
        }
    }

    #[test]
    fn interrupted_commit_recovers_and_never_overwrites_external_edits() {
        for external in [false, true] {
            let (_temp, workspace, root, changes) = fixture();
            let mut tx = Transaction::prepare(&workspace, &root, changes.clone()).unwrap();
            tx.phase(Phase::Committing).unwrap();
            apply(&workspace, &changes[0], &changes[0].before, &changes[0].after).unwrap();
            if external {
                workspace.write_bytes(&changes[0].path, b"external").unwrap();
            }
            let result = recover(&workspace, &root);
            if external {
                assert!(result.is_err());
                assert_eq!(current(&workspace, &changes[0].path).unwrap(), Some(b"external".to_vec()));
                assert!(tx.directory.join("0.before").exists());
            } else {
                result.unwrap();
                assert_eq!(current(&workspace, &changes[0].path).unwrap(), changes[0].before);
                recover(&workspace, &root).unwrap();
            }
        }
    }

    #[test]
    fn pending_cut_recovery_restores_source_even_before_its_first_write() {
        for written in [false, true] {
            let (_temp, workspace, root, mut changes) = fixture();
            let source = WorkspacePath::new("source.md").unwrap();
            workspace.create_bytes(&source, b"cut state").unwrap();
            changes.push(FileChange {
                path: source.clone(),
                before: Some(b"cut state".to_vec()),
                after: Some(b"cut state".to_vec()),
            });
            let mut tx = Transaction::prepare_restoring(
                &workspace,
                &root,
                changes.clone(),
                HashMap::from([(source.clone(), b"original with cut block".to_vec())]),
            )
            .unwrap();
            tx.phase(Phase::Committing).unwrap();
            if written {
                apply(&workspace, &changes[0], &changes[0].before, &changes[0].after).unwrap();
            }
            recover(&workspace, &root).unwrap();
            assert_eq!(workspace.read_bytes(&source).unwrap().0, b"original with cut block");
            assert_eq!(workspace.read_bytes(&changes[0].path).unwrap().0, b"first");
        }
    }
}
