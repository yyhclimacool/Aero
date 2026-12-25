//! 笔记重命名：从磁盘准备改写计划，逐文件校验后提交，普通失败回滚并保留恢复副本。
//! 不依赖可重建索引；即使索引尚未完成也不会漏改链接。多文件操作不是崩溃原子事务。

use std::path::PathBuf;

use crate::links::{self, Resolution, Resolver};
use crate::{Document, FileStamp, Workspace, WorkspaceError, WorkspacePath};

#[derive(Debug, thiserror::Error)]
pub enum RenameError {
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error("{0}")]
    Invalid(String),
    #[error("文件在准备重命名后发生变化，请重试：{0}")]
    Changed(String),
    #[error("重命名失败：{cause}。恢复副本：{recovery}。回滚结果：{rollback}")]
    Commit { cause: String, recovery: PathBuf, rollback: String },
}

struct Change {
    path: WorkspacePath,
    before: Vec<u8>,
    after: Vec<u8>,
}

pub struct RenamePlan {
    workspace: Workspace,
    from: WorkspacePath,
    to: WorkspacePath,
    directory: bool,
    files: Vec<WorkspacePath>,
    folders: Vec<WorkspacePath>,
    observed: Vec<(WorkspacePath, FileStamp)>,
    changes: Vec<Change>,
    links_changed: usize,
    source_stamp: Option<FileStamp>,
}

pub struct RenameReport {
    pub from: WorkspacePath,
    pub to: WorkspacePath,
    pub directory: bool,
    /// 已修改链接文本的笔记（含重命名后的自身路径）。
    pub updated: Vec<WorkspacePath>,
    pub links_changed: usize,
}

impl RenamePlan {
    pub fn prepare_title(
        workspace: &Workspace,
        path: WorkspacePath,
        title: String,
    ) -> Result<Self, RenameError> {
        if title.trim().is_empty() || title.chars().any(char::is_control) {
            return Err(RenameError::Invalid("标题不能为空或包含控制字符".into()));
        }
        Self::prepare_inner(workspace, path.clone(), path, Some(title.trim()), false)
    }

    pub fn prepare(
        workspace: &Workspace,
        from: WorkspacePath,
        to: WorkspacePath,
    ) -> Result<Self, RenameError> {
        Self::prepare_inner(workspace, from, to, None, false)
    }

    /// Attachment moves use the same validation, recovery copies and rollback
    /// as note moves. Link destinations are resolved against both catalogs.
    pub fn prepare_attachment(
        workspace: &Workspace,
        from: WorkspacePath,
        to: WorkspacePath,
    ) -> Result<Self, RenameError> {
        if crate::attachments::Kind::for_path(from.as_str()).is_none()
            || crate::attachments::Kind::for_path(from.as_str())
                != crate::attachments::Kind::for_path(to.as_str())
        {
            return Err(RenameError::Invalid("请选择相同类型的附件路径".into()));
        }
        Self::prepare_inner(workspace, from, to, None, true)
    }

    fn prepare_inner(
        workspace: &Workspace,
        from: WorkspacePath,
        to: WorkspacePath,
        new_title: Option<&str>,
        attachment: bool,
    ) -> Result<Self, RenameError> {
        if new_title.is_none() {
            workspace.validate_rename(&from, &to)?;
        } else {
            workspace.validate_local_path(&from)?;
        }
        let directory = workspace.fs_path(&from).is_dir();
        if (from == to && new_title.is_none())
            || (directory && new_title.is_some())
            || (!attachment && !directory && (!from.is_note() || !to.is_note()))
            || to
                .as_str()
                .split('/')
                .any(|part| part.starts_with('.') || (!attachment && part.ends_with(".assets")))
        {
            return Err(RenameError::Invalid("请选择不同的笔记路径或文件夹，不能移入隐藏或附件目录".into()));
        }
        let paths = workspace.notes()?;
        if !attachment && !directory && !paths.contains(&from) {
            return Err(RenameError::Invalid("被忽略的笔记不能参与全库链接更新".into()));
        }
        let source_stamp = if attachment { Some(workspace.read_bytes(&from)?.1) } else { None };
        let files = file_catalog(workspace)?;
        if attachment && !files.contains(&from) {
            return Err(RenameError::Invalid("被忽略的附件不能参与链接更新".into()));
        }
        let folders = workspace.folders()?;
        if directory && !folders.contains(&from) {
            return Err(RenameError::Invalid("被忽略的目录不能移动".into()));
        }
        let mut before = Resolver::new();
        let mut after = Resolver::new();
        let mut observed = Vec::with_capacity(paths.len());
        for path in paths {
            let (bytes, stamp) = workspace.read_bytes(&path)?;
            let doc = Document::from_bytes(&bytes)
                .map_err(|_| WorkspaceError::Utf8 { path: workspace.fs_path(&path) })?;
            let title = doc.front_matter_title().map(|(_, title)| title);
            let aliases = doc.front_matter_aliases();
            before.insert(path.clone(), title.as_deref(), &aliases);
            let after_title = if path == from { new_title.or(title.as_deref()) } else { title.as_deref() };
            after.insert(relocated(&path, &from, &to, directory), after_title, &aliases);
            observed.push((path, stamp));
        }
        let after_files = files.iter().map(|p| relocated_file(p, &from, &to, directory)).collect::<Vec<_>>();
        let context = RewriteContext {
            from: &from,
            to: &to,
            directory,
            new_title,
            before: &before,
            after: &after,
            files: &files,
            after_files: &after_files,
            attachments: crate::attachments::Catalog::new(files.clone()),
            after_attachments: crate::attachments::Catalog::new(after_files.clone()),
            mapping: None,
        };
        let mut changes = Vec::new();
        let mut links_changed = 0;
        for (path, stamp) in &observed {
            let (bytes, current) = workspace.read_bytes(path)?;
            if current.hash != stamp.hash {
                return Err(RenameError::Changed(path.to_string()));
            }
            let (mut rewritten, count) = context.rewrite(&bytes, path)?;
            if path == &from
                && let Some(title) = new_title
            {
                rewritten = retitled(&rewritten, title)?;
            }
            if count > 0 || relocated(path, &from, &to, directory) != *path || rewritten != bytes {
                changes.push(Change { path: path.clone(), before: bytes, after: rewritten });
                links_changed += count;
            }
        }
        Ok(Self {
            workspace: workspace.clone(),
            from,
            to,
            directory,
            files,
            folders,
            observed,
            changes,
            links_changed,
            source_stamp,
        })
    }

    pub fn other_files_changed(&self) -> usize {
        self.changes.iter().filter(|c| c.path != self.from && c.before != c.after).count()
    }

    pub fn execute(self) -> Result<RenameReport, RenameError> {
        self.execute_with(|_| Ok(()))
    }

    fn validate(&self) -> Result<(), RenameError> {
        if self.from != self.to {
            self.workspace.validate_rename(&self.from, &self.to)?;
        } else {
            self.workspace.validate_local_path(&self.from)?;
        }
        if let Some(stamp) = self.source_stamp
            && self.workspace.read_bytes(&self.from)?.1.hash != stamp.hash
        {
            return Err(RenameError::Changed(self.from.to_string()));
        }
        let paths: Vec<_> = self.observed.iter().map(|(p, _)| p.clone()).collect();
        self.workspace.validate_local_path(&WorkspacePath::new(".aero")?)?;
        if self.workspace.notes()? != paths
            || file_catalog(&self.workspace)? != self.files
            || self.workspace.folders()? != self.folders
        {
            return Err(RenameError::Changed("笔记或附件列表".into()));
        }
        // 名字或标题可能改变解析结果；未改写笔记也检查元数据。
        for (path, stamp) in &self.observed {
            self.workspace.validate_local_path(path)?;
            if self.workspace.read_bytes(path)?.1.hash != stamp.hash {
                return Err(RenameError::Changed(path.to_string()));
            }
        }
        for change in &self.changes {
            if self.workspace.read_bytes(&change.path)?.0 != change.before {
                return Err(RenameError::Changed(change.path.to_string()));
            }
        }
        Ok(())
    }

    fn actual_path(&self, change: &Change) -> WorkspacePath {
        relocated(&change.path, &self.from, &self.to, self.directory)
    }

    fn execute_with(
        self,
        mut before_write: impl FnMut(&WorkspacePath) -> Result<(), RenameError>,
    ) -> Result<RenameReport, RenameError> {
        self.validate()?;
        // 所有原件先落盘：普通 I/O 错误可回滚，进程中止后也能按 manifest 手工恢复。
        let recovery = format!(".aero/rename-{}", ulid::Ulid::generate());
        let recovery_path = self.workspace.fs_path(&WorkspacePath::new(&recovery)?);
        let mut directory = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            directory.mode(0o700);
        }
        directory
            .create(&recovery_path)
            .map_err(|source| WorkspaceError::Io { path: recovery_path, source })?;
        #[derive(serde::Serialize)]
        struct Manifest<'a> {
            from: &'a str,
            to: &'a str,
            files: Vec<RecoveryFile<'a>>,
        }
        #[derive(serde::Serialize)]
        struct RecoveryFile<'a> {
            original: &'a str,
            backup: String,
        }
        let mut files = Vec::new();
        for (i, change) in self.changes.iter().enumerate() {
            self.workspace
                .create_bytes(&WorkspacePath::new(&format!("{recovery}/{i}.md"))?, &change.before)?;
            files.push(RecoveryFile { original: change.path.as_str(), backup: format!("{i}.md") });
        }
        let manifest = toml::to_string(&Manifest { from: self.from.as_str(), to: self.to.as_str(), files })
            .map_err(|e| RenameError::Invalid(e.to_string()))?;
        self.workspace
            .create_bytes(&WorkspacePath::new(&format!("{recovery}/manifest.toml"))?, manifest.as_bytes())?;
        let recovery = self.workspace.fs_path(&WorkspacePath::new(&recovery)?);
        // 备份期间仍可能被外部程序改动，再校验一次才开始修改。
        self.validate()?;
        let mut renamed = false;
        let mut written = Vec::new();
        let result = (|| {
            if self.from != self.to {
                self.workspace.rename(&self.from, &self.to)?;
                renamed = true;
                let mut expected: Vec<_> = self
                    .observed
                    .iter()
                    .map(|(path, _)| relocated(path, &self.from, &self.to, self.directory))
                    .collect();
                expected.sort();
                let mut expected_files: Vec<_> = self
                    .files
                    .iter()
                    .map(|path| relocated_file(path, &self.from, &self.to, self.directory))
                    .collect();
                expected_files.sort();
                if self.workspace.notes()? != expected
                    || file_catalog(&self.workspace)? != expected_files
                    || (self.directory && !self.workspace.folders()?.contains(&self.to))
                {
                    return Err(RenameError::Invalid(
                        "目标目录的忽略规则改变了笔记可见性，已停止移动".into(),
                    ));
                }
            }
            for (i, change) in self.changes.iter().enumerate() {
                if change.before == change.after {
                    continue;
                }
                let path = self.actual_path(change);
                before_write(&path)?;
                self.workspace.validate_local_path(&path)?;
                if self.workspace.read_bytes(&path)?.0 != change.before {
                    return Err(RenameError::Changed(path.to_string()));
                }
                // 即使写后 stat 失败，文件也可能已经发布；回滚要涵盖本次尝试。
                written.push(i);
                self.workspace.write_bytes(&path, &change.after)?;
            }
            Ok::<_, RenameError>(())
        })();
        if let Err(error) = result {
            let mut failures = Vec::new();
            if self.from != self.to && !renamed && self.workspace.exists(&self.to) {
                failures.push("新路径仍然存在，请检查新旧笔记及附件目录".into());
            }
            for &i in written.iter().rev() {
                let change = &self.changes[i];
                let path = self.actual_path(change);
                let restored = (|| {
                    self.workspace.validate_local_path(&path)?;
                    let (bytes, _) = self.workspace.read_bytes(&path)?;
                    if bytes == change.before {
                        return Ok(());
                    }
                    if bytes != change.after {
                        return Err(RenameError::Changed(path.to_string()));
                    }
                    self.workspace.write_bytes(&path, &change.before)?;
                    Ok::<_, RenameError>(())
                })();
                if let Err(e) = restored {
                    failures.push(e.to_string());
                }
            }
            if renamed && let Err(e) = self.workspace.rename(&self.to, &self.from) {
                failures.push(e.to_string());
            }
            return Err(RenameError::Commit {
                cause: error.to_string(),
                recovery,
                rollback: if failures.is_empty() {
                    "已撤回本次改动".into()
                } else {
                    failures.join("；")
                },
            });
        }
        let updated =
            self.changes.iter().filter(|c| c.before != c.after).map(|c| self.actual_path(c)).collect();
        let _ = std::fs::remove_dir_all(recovery);
        Ok(RenameReport {
            from: self.from,
            to: self.to,
            directory: self.directory,
            updated,
            links_changed: self.links_changed,
        })
    }
}

/// A staged path operation. Preparing it never changes the workspace.
#[derive(Clone)]
pub struct PathPlan {
    changes: Vec<crate::transaction::FileChange>,
    directories: Vec<crate::transaction::DirectoryChange>,
    moves: std::collections::BTreeMap<WorkspacePath, WorkspacePath>,
    notes_before: Vec<WorkspacePath>,
    notes_after: Vec<WorkspacePath>,
    folders_before: Vec<WorkspacePath>,
    folders_after: Vec<WorkspacePath>,
    files_before: Vec<WorkspacePath>,
    files_after: Vec<WorkspacePath>,
    inventories_before: Vec<(WorkspacePath, Vec<WorkspacePath>)>,
    inventories_after: Vec<(WorkspacePath, Vec<WorkspacePath>)>,
}

fn inventory(workspace: &Workspace, root: &WorkspacePath) -> Result<Vec<WorkspacePath>, String> {
    workspace.validate_local_path(root).map_err(|e| e.to_string())?;
    if !workspace.fs_path(root).exists() {
        return Ok(Vec::new());
    }
    let mut pending = vec![workspace.fs_path(root)];
    let mut paths = Vec::new();
    while let Some(path) = pending.pop() {
        let relative = WorkspacePath::from_fs(workspace.root(), &path).map_err(|e| e.to_string())?;
        workspace.validate_local_path(&relative).map_err(|e| e.to_string())?;
        let metadata = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path).map_err(|e| e.to_string())? {
                pending.push(entry.map_err(|e| e.to_string())?.path());
            }
        } else if !metadata.is_file() {
            return Err("子目录包含不支持的文件类型".into());
        }
        paths.push(relative);
    }
    paths.sort();
    Ok(paths)
}

pub fn map_path(
    path: &WorkspacePath,
    mapping: &std::collections::BTreeMap<WorkspacePath, WorkspacePath>,
) -> WorkspacePath {
    let mut rules: Vec<_> = mapping.iter().collect();
    rules.sort_by_key(|(from, _)| std::cmp::Reverse(from.as_str().len()));
    for (from, to) in rules {
        let mapped = relocated(path, from, to, !from.is_note());
        if &mapped != path {
            return mapped;
        }
    }
    path.clone()
}

impl PathPlan {
    pub fn prepare(
        workspace: &Workspace,
        mapping: std::collections::BTreeMap<WorkspacePath, WorkspacePath>,
        patches: Vec<crate::transaction::FileChange>,
    ) -> Result<Self, String> {
        use crate::transaction::{DirectoryChange, FileChange};
        use std::collections::{BTreeMap, BTreeSet};
        let notes_before = workspace.notes().map_err(|e| e.to_string())?;
        let files_before = file_catalog(workspace).map_err(|e| e.to_string())?;
        let mut files: BTreeSet<_> = files_before.iter().cloned().collect();
        let mut roots = BTreeSet::new();
        let folders_before = workspace.folders().map_err(|e| e.to_string())?;
        let mut folders: BTreeSet<_> = folders_before.iter().cloned().collect();
        for (from, to) in &mapping {
            if from == to {
                continue;
            }
            workspace.validate_local_path(from).map_err(|e| e.to_string())?;
            workspace.validate_local_path(to).map_err(|e| e.to_string())?;
            if to.as_str().split('/').any(|part| part.starts_with('.') || part.ends_with(".assets")) {
                return Err("笔记不能移入隐藏或附件目录".into());
            }
            let companions = if from.is_note() {
                if !notes_before.contains(from) || !to.is_note() {
                    return Err("只能移动可见的 Markdown 笔记".into());
                }
                [from.children_dir(), from.assets_dir()].into_iter().flatten().collect::<Vec<_>>()
            } else {
                vec![from.clone()]
            };
            for root in companions {
                roots.insert(root.clone());
                roots.insert(map_path(&root, &mapping));
                if to.as_str().starts_with(&format!("{root}/")) {
                    return Err("不能把父笔记移入自己的子目录".into());
                }
                let absolute = workspace.fs_path(&root);
                if !absolute.exists() {
                    continue;
                }
                let mut pending = vec![absolute];
                while let Some(path) = pending.pop() {
                    let relative =
                        WorkspacePath::from_fs(workspace.root(), &path).map_err(|e| e.to_string())?;
                    workspace.validate_local_path(&relative).map_err(|e| e.to_string())?;
                    let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
                    if meta.is_dir() {
                        folders.insert(relative);
                        for entry in std::fs::read_dir(path).map_err(|e| e.to_string())? {
                            pending.push(entry.map_err(|e| e.to_string())?.path());
                        }
                    } else if meta.is_file() {
                        files.insert(relative);
                    } else {
                        return Err("子目录包含符号链接或不支持的文件，移动已拒绝".into());
                    }
                }
            }
        }
        let before_files: Vec<_> = files.iter().cloned().collect();
        let mut after_files: Vec<_> = files.iter().map(|path| map_file(path, &mapping)).collect();
        after_files.sort();
        let mut targets = BTreeSet::new();
        for path in &after_files {
            if !targets.insert(path.as_str().to_lowercase()) {
                return Err("目标路径冲突，未覆盖已有文件".into());
            }
        }
        for folder in &folders {
            if !targets.insert(map_path(folder, &mapping).as_str().to_lowercase()) {
                return Err("目录或文件目标路径冲突".into());
            }
        }
        let mut before = Resolver::new();
        let mut after = Resolver::new();
        for path in &notes_before {
            let (doc, _) = workspace.read(path).map_err(|e| e.to_string())?;
            before.insert(path.clone(), Some(&doc.title_or(path.stem())), &doc.front_matter_aliases());
            let mapped = map_path(path, &mapping);
            after.insert(
                mapped,
                doc.front_matter_title().map(|(_, title)| title).as_deref(),
                &doc.front_matter_aliases(),
            );
        }
        let anchor = notes_before.first().cloned().unwrap_or(WorkspacePath::new("unused.md").unwrap());
        let context = RewriteContext {
            from: &anchor,
            to: &anchor,
            directory: false,
            new_title: None,
            before: &before,
            after: &after,
            files: &before_files,
            after_files: &after_files,
            attachments: crate::attachments::Catalog::new(before_files.clone()),
            after_attachments: crate::attachments::Catalog::new(after_files.clone()),
            mapping: Some(&mapping),
        };
        let patches: BTreeMap<_, _> = patches.into_iter().map(|patch| (patch.path.clone(), patch)).collect();
        let mut changes: BTreeMap<WorkspacePath, FileChange> = BTreeMap::new();
        let mut moves = BTreeMap::new();
        for path in files {
            let (bytes, _) = workspace.read_bytes(&path).map_err(|e| e.to_string())?;
            let patched = if let Some(patch) = patches.get(&path) {
                if patch.before.as_deref() != Some(bytes.as_slice()) {
                    return Err(format!("文件版本已变化：{path}"));
                }
                patch.after.clone().ok_or("路径操作不能删除补丁中的笔记")?
            } else {
                bytes.clone()
            };
            let rewritten = if notes_before.contains(&path) {
                context.rewrite(&patched, &path).map_err(|e| e.to_string())?.0
            } else {
                patched
            };
            let target = map_file(&path, &mapping);
            workspace.validate_local_path(&target).map_err(|e| e.to_string())?;
            if target != path {
                if workspace.exists(&target) {
                    return Err(format!("目标已存在：{target}"));
                }
                moves.insert(path.clone(), target.clone());
                changes.insert(path.clone(), FileChange { path, before: Some(bytes), after: None });
                if changes
                    .insert(target.clone(), FileChange { path: target, before: None, after: Some(rewritten) })
                    .is_some()
                {
                    return Err("路径相互覆盖，迁移已拒绝".into());
                }
            } else {
                changes
                    .insert(path.clone(), FileChange { path, before: Some(bytes), after: Some(rewritten) });
            }
        }
        let mut directories = BTreeMap::new();
        for folder in &folders {
            let target = map_path(folder, &mapping);
            if &target != folder {
                if workspace.fs_path(&target).exists() {
                    return Err(format!("目标子目录已存在：{target}"));
                }
                directories.insert(
                    folder.clone(),
                    DirectoryChange { path: folder.clone(), before: true, after: false },
                );
                directories
                    .insert(target.clone(), DirectoryChange { path: target, before: false, after: true });
            }
        }
        let final_paths: Vec<_> = changes
            .values()
            .filter(|change| change.after.is_some())
            .map(|change| change.path.clone())
            .chain(
                directories
                    .values()
                    .filter(|directory| directory.after)
                    .map(|directory| directory.path.clone()),
            )
            .collect();
        for path in &final_paths {
            let mut dir = path.parent();
            while !dir.is_empty() {
                let path = WorkspacePath::new(dir).map_err(|e| e.to_string())?;
                if !workspace.fs_path(&path).exists() {
                    directories.entry(path.clone()).or_insert(DirectoryChange {
                        path,
                        before: false,
                        after: true,
                    });
                }
                dir = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
            }
        }
        let mut notes_after: Vec<_> = notes_before.iter().map(|path| map_path(path, &mapping)).collect();
        notes_after.sort();
        let mut folders_after: BTreeSet<_> =
            folders_before.iter().map(|path| map_path(path, &mapping)).collect();
        for dir in directories.values() {
            if !dir.after {
                folders_after.remove(&dir.path);
            } else if !dir
                .path
                .as_str()
                .split('/')
                .any(|part| part.starts_with('.') || part.ends_with(".assets"))
                && (after_files.iter().any(|file| file.as_str().starts_with(&format!("{}/", dir.path)))
                    || folders_after
                        .iter()
                        .any(|folder| folder.as_str().starts_with(&format!("{}/", dir.path))))
            {
                folders_after.insert(dir.path.clone());
            }
        }
        let inventories_before = roots
            .iter()
            .map(|root| Ok((root.clone(), inventory(workspace, root)?)))
            .collect::<Result<Vec<_>, String>>()?;
        let mut all_after: BTreeSet<_> =
            after_files.iter().cloned().chain(folders.iter().map(|path| map_path(path, &mapping))).collect();
        for dir in directories.values() {
            if dir.after {
                all_after.insert(dir.path.clone());
            } else {
                all_after.remove(&dir.path);
            }
        }
        let inventories_after = roots
            .into_iter()
            .map(|root| {
                let entries = all_after
                    .iter()
                    .filter(|path| *path == &root || path.as_str().starts_with(&format!("{root}/")))
                    .cloned()
                    .collect();
                (root, entries)
            })
            .collect();
        let mut files_after: Vec<_> = files_before.iter().map(|path| map_file(path, &mapping)).collect();
        files_after.sort();
        Ok(Self {
            changes: changes.into_values().collect(),
            directories: directories.into_values().collect(),
            moves,
            notes_before,
            notes_after,
            folders_before,
            folders_after: folders_after.into_iter().collect(),
            files_before,
            files_after,
            inventories_before,
            inventories_after,
        })
    }

    pub fn moves(&self) -> &std::collections::BTreeMap<WorkspacePath, WorkspacePath> {
        &self.moves
    }
    pub fn changes(&self) -> &[crate::transaction::FileChange] {
        &self.changes
    }
    pub fn directories(&self) -> &[crate::transaction::DirectoryChange] {
        &self.directories
    }
    pub fn validate(&self, workspace: &Workspace, after: bool) -> Result<(), String> {
        let notes = workspace.notes().map_err(|e| e.to_string())?;
        let folders = workspace.folders().map_err(|e| e.to_string())?;
        let files = file_catalog(workspace).map_err(|e| e.to_string())?;
        if files != *if after { &self.files_after } else { &self.files_before } {
            return Err("文件目录在预览后变化".into());
        }
        for (root, expected) in if after { &self.inventories_after } else { &self.inventories_before } {
            if inventory(workspace, root)? != *expected {
                return Err(format!("子目录在预览后变化：{root}"));
            }
        }
        if notes != (if after { &self.notes_after } else { &self.notes_before }).clone()
            || folders != (if after { &self.folders_after } else { &self.folders_before }).clone()
        {
            return Err("目录或忽略规则在准备后变化，操作已停止".into());
        }
        Ok(())
    }
}

fn resolves_to(resolver: &Resolver, target: &str, dir: &str, path: &WorkspacePath) -> bool {
    matches!(resolver.resolve(target, None, dir), Resolution::Resolved { path: p, .. } if &p == path)
}

fn replacement(
    target: &str,
    dir: &str,
    to: &WorkspacePath,
    after: &Resolver,
    embed: bool,
) -> Result<String, RenameError> {
    let extension = target.to_ascii_lowercase().ends_with(".md");
    let name = if extension { to.file_name() } else { to.stem() };
    let qualified = if extension { to.as_str() } else { to.as_str().strip_suffix(".md").unwrap() };
    let preferred = name.to_owned();
    let candidates = if target.contains('/') {
        [qualified.to_owned(), relative_path(dir, qualified), name.to_owned(), to.to_string()]
    } else {
        [preferred, name.to_owned(), qualified.to_owned(), to.to_string()]
    };
    for candidate in candidates {
        if !(embed && crate::attachments::Kind::for_path(&candidate).is_some())
            && resolves_to(after, &candidate, dir, to)
            && let Some(escaped) = links::escape_target(&candidate)
        {
            // 使用同一解析器确认新名字可由 wikilink 表达（含转义标点）。
            let probe = links::scan(&format!("[[{escaped}]]"));
            if probe.len() == 1 && probe[0].target == candidate {
                return Ok(escaped);
            }
        }
    }
    Err(RenameError::Invalid(format!("无法从 {dir}/ 写出不歧义的链接到 {to}，请换一个文件名")))
}

fn retitled(bytes: &[u8], title: &str) -> Result<Vec<u8>, RenameError> {
    let doc = Document::from_bytes(bytes).map_err(|e| RenameError::Invalid(e.to_string()))?;
    if doc.front_matter_title().is_none() {
        return Err(RenameError::Invalid("笔记没有可编辑的 front matter title".into()));
    }
    let bom = if bytes.starts_with(b"\xEF\xBB\xBF") { 3 } else { 0 };
    let text = std::str::from_utf8(&bytes[bom..]).expect("document is UTF-8");
    let (mut range, _) = crate::document::front_matter_title(text).expect("title checked above");
    if range.start > 0 && matches!(text.as_bytes()[range.start - 1], b'"' | b'\'') {
        range.start -= 1;
        range.end += 1;
    }
    let escaped = format!("\"{}\"", title.replace('\\', "\\\\").replace('"', "\\\""));
    let mut result = bytes.to_vec();
    result.splice(bom + range.start..bom + range.end, escaped.bytes());
    if Document::from_bytes(&result).ok().and_then(|d| d.front_matter_title()).map(|(_, t)| t).as_deref()
        != Some(title)
    {
        return Err(RenameError::Invalid("无法无损写入标题".into()));
    }
    Ok(result)
}

fn relocated_file(
    path: &WorkspacePath,
    from: &WorkspacePath,
    to: &WorkspacePath,
    directory: bool,
) -> WorkspacePath {
    if !directory && from.children_dir().as_ref() == Some(path) {
        return path.clone();
    }
    relocated(path, from, to, directory)
}

fn map_file(
    path: &WorkspacePath,
    mapping: &std::collections::BTreeMap<WorkspacePath, WorkspacePath>,
) -> WorkspacePath {
    let mut rules: Vec<_> = mapping.iter().collect();
    rules.sort_by_key(|(from, _)| std::cmp::Reverse(from.as_str().len()));
    for (from, to) in rules {
        let target = relocated_file(path, from, to, !from.is_note());
        if &target != path {
            return target;
        }
    }
    path.clone()
}

fn relocated(
    path: &WorkspacePath,
    from: &WorkspacePath,
    to: &WorkspacePath,
    directory: bool,
) -> WorkspacePath {
    if path == from {
        return to.clone();
    }
    let roots = if directory {
        vec![(from.clone(), to.clone())]
    } else {
        [from.assets_dir().zip(to.assets_dir()), from.children_dir().zip(to.children_dir())]
            .into_iter()
            .flatten()
            .collect()
    };
    for (old, new) in roots {
        if path == &old {
            return new;
        }
        if let Some(rest) = path.as_str().strip_prefix(&format!("{old}/")) {
            return WorkspacePath::new(&format!("{new}/{rest}")).expect("mapped workspace path");
        }
    }
    path.clone()
}

pub(crate) fn file_catalog(workspace: &Workspace) -> Result<Vec<WorkspacePath>, RenameError> {
    let mut walk = ignore::WalkBuilder::new(workspace.root());
    walk.hidden(true).git_ignore(true).require_git(false).follow_links(false);
    let ignore = workspace.root().join(".aero/ignore");
    if ignore.is_file()
        && let Some(error) = walk.add_ignore(ignore)
    {
        return Err(RenameError::Invalid(error.to_string()));
    }
    let mut files = Vec::new();
    for entry in walk.build() {
        let entry = entry.map_err(|e| RenameError::Invalid(e.to_string()))?;
        if entry.file_type().is_some_and(|t| t.is_file()) {
            files.push(WorkspacePath::from_fs(workspace.root(), entry.path())?);
        }
    }
    files.sort();
    Ok(files)
}

struct RewriteContext<'a> {
    from: &'a WorkspacePath,
    to: &'a WorkspacePath,
    directory: bool,
    new_title: Option<&'a str>,
    before: &'a Resolver,
    after: &'a Resolver,
    files: &'a [WorkspacePath],
    after_files: &'a [WorkspacePath],
    attachments: crate::attachments::Catalog,
    after_attachments: crate::attachments::Catalog,
    mapping: Option<&'a std::collections::BTreeMap<WorkspacePath, WorkspacePath>>,
}

impl RewriteContext<'_> {
    fn relocated(&self, path: &WorkspacePath) -> WorkspacePath {
        self.mapping.map_or_else(
            || relocated_file(path, self.from, self.to, self.directory),
            |map| map_file(path, map),
        )
    }

    fn rewrite(&self, bytes: &[u8], source: &WorkspacePath) -> Result<(Vec<u8>, usize), RenameError> {
        let bom = if bytes.starts_with(b"\xEF\xBB\xBF") { 3 } else { 0 };
        let text = std::str::from_utf8(&bytes[bom..])
            .map_err(|_| RenameError::Invalid(format!("{source}: 非 UTF-8")))?;
        let new_source = self.relocated(source);
        let mut edits = Vec::new();
        for span in links::scan_for_rename(text) {
            if span.target.is_empty() {
                continue;
            }
            let embed = span.range.start > 0 && text.as_bytes()[span.range.start - 1] == b'!';
            let attachment = embed && crate::attachments::Kind::for_path(&span.target).is_some();
            let resolved = if attachment {
                self.attachments.resolve(&span.target, source)
            } else {
                self.before.resolve(&span.target, None, source.parent())
            };
            let Resolution::Resolved { path, .. } = resolved else { continue };
            let desired = self.relocated(&path);
            let replacement = if attachment {
                if matches!(self.after_attachments.resolve(&span.target, &new_source), Resolution::Resolved { path, .. } if path == desired)
                {
                    continue;
                }
                let relative = relative_path(new_source.parent(), desired.as_str());
                let mut candidates = vec![relative, desired.to_string(), desired.file_name().into()];
                if !span.target.contains('/') {
                    candidates.reverse();
                }
                candidates.into_iter().find_map(|candidate| {
                    if matches!(self.after_attachments.resolve(&candidate, &new_source), Resolution::Resolved { path, .. } if path == desired) {
                        links::escape_target(&candidate)
                    } else { None }
                }).ok_or_else(|| RenameError::Invalid(format!("无法写出附件链接：{desired}")))?
            } else {
                let explicit_path_moved = span.target.contains('/')
                    && resolve_note_path(&span.target, source.parent(), self.files).as_ref() == Some(&path)
                    && resolve_note_path(&span.target, new_source.parent(), self.after_files).as_ref()
                        != Some(&desired);
                if !explicit_path_moved
                    && resolves_to(self.after, &span.target, new_source.parent(), &desired)
                {
                    continue;
                }
                if desired == *self.from
                    && let Some(title) = self.new_title
                    && !(embed && crate::attachments::Kind::for_path(title).is_some())
                    && resolves_to(self.after, title, new_source.parent(), &desired)
                    && let Some(escaped) = links::escape_target(title)
                {
                    escaped
                } else {
                    replacement(&span.target, new_source.parent(), &desired, self.after, embed)?
                }
            };
            let range = links::target_range(text, &span);
            edits.push((bom + range.start..bom + range.end, replacement));
        }
        // 先用一次解析拿到的地址看有没有要改的：多数笔记一个都没有，省掉每个链接一次的整篇重解析。
        // 判断条件与下面循环里的跳过条件相同。
        let needs_rewrite = |url: &str| {
            if url.is_empty()
                || url.starts_with(['#', '?'])
                || url.starts_with("//")
                || url::Url::parse(url).is_ok()
            {
                return false;
            }
            let split = url.find(['#', '?']).unwrap_or(url.len());
            let Some(decoded) = decode_path(&url[..split]) else { return false };
            let Some(path) = resolve_file(&decoded, source.parent(), self.files) else { return false };
            let desired = self.relocated(&path);
            resolve_file(&decoded, new_source.parent(), self.after_files).as_ref() != Some(&desired)
        };
        let destinations = if crate::markdown_links::link_targets(text).iter().any(|url| needs_rewrite(url)) {
            crate::markdown_links::destinations(text).map_err(RenameError::Invalid)?
        } else {
            Vec::new()
        };
        for destination in destinations {
            let url = &destination.url;
            if url.is_empty()
                || url.starts_with(['#', '?'])
                || url.starts_with("//")
                || url::Url::parse(url).is_ok()
            {
                continue;
            }
            let split = url.find(['#', '?']).unwrap_or(url.len());
            let Some(decoded) = decode_path(&url[..split]) else { continue };
            let Some(path) = resolve_file(&decoded, source.parent(), self.files) else { continue };
            let desired = self.relocated(&path);
            if resolve_file(&decoded, new_source.parent(), self.after_files).as_ref() == Some(&desired) {
                continue;
            }
            let raw = &text[destination.range.clone()];
            let suffix = if split == url.len() {
                ""
            } else {
                raw.char_indices().filter(|(_, ch)| matches!(ch, '#' | '?' | '&' | '\\'))
                    .map(|(at, _)| &raw[at..])
                    .find(|suffix| {
                        let probe = format!("[x](<x{suffix}>)");
                        let arena = comrak::Arena::new();
                        let root = comrak::parse_document(&arena, &probe, &crate::parse::comrak_options());
                        root.descendants().any(|node| matches!(&node.data().value, comrak::nodes::NodeValue::Link(link) if link.url == format!("x{}", &url[split..])))
                    }).ok_or_else(|| RenameError::Invalid(format!("无法保留链接片段：{raw}")))?
            };
            let mut target = if decoded.starts_with('/') {
                format!("/{desired}")
            } else {
                relative_path(new_source.parent(), desired.as_str())
            };
            if decoded.starts_with("./") && !target.starts_with('.') {
                target = format!("./{target}");
            }
            if resolve_file(&target, new_source.parent(), self.after_files).as_ref() != Some(&desired) {
                return Err(RenameError::Invalid(format!("无法写出链接到 {desired}")));
            }
            let replacement = format!("{}{suffix}", encode_path(&target));
            edits.push((bom + destination.range.start..bom + destination.range.end, replacement));
        }
        edits.sort_by_key(|(range, _)| range.start);
        if edits.windows(2).any(|pair| pair[0].0.end > pair[1].0.start) {
            return Err(RenameError::Invalid(format!("链接源区间重叠：{source}")));
        }
        let count = edits.len();
        let mut out = bytes.to_vec();
        for (range, replacement) in edits.into_iter().rev() {
            out.splice(range, replacement.bytes());
        }
        Ok((out, count))
    }
}

fn relative_path(directory: &str, target: &str) -> String {
    let base: Vec<_> = directory.split('/').filter(|s| !s.is_empty()).collect();
    let parts: Vec<_> = target.split('/').collect();
    let common = base.iter().zip(&parts).take_while(|(a, b)| a == b).count();
    std::iter::repeat_n("..", base.len() - common)
        .chain(parts[common..].iter().copied())
        .collect::<Vec<_>>()
        .join("/")
}

fn resolve_note_path(target: &str, directory: &str, files: &[WorkspacePath]) -> Option<WorkspacePath> {
    for dir in [directory, ""] {
        for candidate in [target.to_owned(), format!("{target}.md")] {
            if let Some(path) = resolve_file(&candidate, dir, files).filter(WorkspacePath::is_note) {
                return Some(path);
            }
        }
    }
    None
}

pub(crate) fn resolve_file(target: &str, directory: &str, files: &[WorkspacePath]) -> Option<WorkspacePath> {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        directory.split('/').filter(|s| !s.is_empty()).collect()
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part if part.contains('\\') || part.chars().any(char::is_control) => return None,
            part => parts.push(part),
        }
    }
    let normalized = parts.join("/");
    let mut matches = files.iter().filter(|p| p.as_str().to_lowercase() == normalized.to_lowercase());
    let found = matches.next()?.clone();
    matches.next().is_none().then_some(found)
}

pub(crate) fn decode_path(path: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

pub(crate) fn encode_path(path: &str) -> String {
    let mut encoded = String::new();
    for ch in path.chars() {
        if ch.is_ascii() && (!ch.is_ascii_alphanumeric() && !"/-._~".contains(ch)) {
            use std::fmt::Write;
            write!(encoded, "%{:02X}", ch as u8).expect("string write");
        } else {
            encoded.push(ch);
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(s: &str) -> WorkspacePath {
        WorkspacePath::new(s).unwrap()
    }

    fn setup(files: &[(&str, &str)]) -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in files {
            let p = dir.path().join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        (dir, workspace)
    }

    #[test]
    fn disk_hierarchy_rename_moves_the_paired_subtree_and_assets_and_rewrites_links() {
        let (dir, workspace) = setup(&[
            ("parent.md", "[child](parent/child.md)\n"),
            ("parent/child.md", "[parent](../parent.md) ![image](child.assets/image.png)\n"),
            ("parent/child.assets/image.png", "image"),
            ("parent/child/grand.md", "[[parent/child]]\n"),
            ("parent.assets/p.png", "parent image"),
            ("source.md", "[grand](parent/child/grand.md)\n"),
        ]);
        std::fs::create_dir_all(dir.path().join("parent/empty")).unwrap();
        RenamePlan::prepare(&workspace, path("parent.md"), path("new.md")).unwrap().execute().unwrap();
        assert!(!dir.path().join("parent").exists());
        assert!(dir.path().join("new/empty").is_dir());
        assert!(dir.path().join("new/child.assets/image.png").is_file());
        assert!(dir.path().join("new.assets/p.png").is_file());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("source.md")).unwrap(),
            "[grand](new/child/grand.md)\n"
        );
        assert!(std::fs::read_to_string(dir.path().join("new/child.md")).unwrap().contains("../new.md"));
    }

    #[test]
    fn path_plan_tracks_new_ancestors_of_empty_directory_moves() {
        let (dir, workspace) = setup(&[("note.md", "body")]);
        std::fs::create_dir(dir.path().join("empty")).unwrap();
        let journal = tempfile::tempdir().unwrap();
        let plan = PathPlan::prepare(
            &workspace,
            std::collections::BTreeMap::from([(path("empty"), path("new/empty"))]),
            Vec::new(),
        )
        .unwrap();
        assert!(plan.directories().iter().any(|dir| dir.path == path("new")));
        crate::transaction::Transaction::prepare_paths(
            &workspace,
            journal.path(),
            plan.changes().to_vec(),
            plan.directories(),
        )
        .unwrap()
        .commit(&workspace)
        .unwrap();
        plan.validate(&workspace, true).unwrap();
        crate::transaction::Transaction::prepare_paths(
            &workspace,
            journal.path(),
            plan.changes().iter().map(crate::transaction::FileChange::reverse).collect(),
            &plan.directories().iter().map(crate::transaction::DirectoryChange::reverse).collect::<Vec<_>>(),
        )
        .unwrap()
        .commit(&workspace)
        .unwrap();
        assert!(!dir.path().join("new").exists());
        assert!(dir.path().join("empty").is_dir());
    }

    #[test]
    fn path_plan_rejects_new_hidden_resources_after_preview() {
        let (dir, workspace) =
            setup(&[("parent.md", "body"), ("parent/child.md", "child"), ("source.md", "unchanged")]);
        let plan = PathPlan::prepare(
            &workspace,
            std::collections::BTreeMap::from([(path("parent.md"), path("new.md"))]),
            Vec::new(),
        )
        .unwrap();
        std::fs::write(dir.path().join("parent/.external"), b"keep").unwrap();
        assert!(plan.validate(&workspace, false).is_err());
        assert_eq!(std::fs::read(dir.path().join("parent/.external")).unwrap(), b"keep");
    }

    #[test]
    fn disk_hierarchy_rename_rejects_child_directory_collisions_and_self_descendants() {
        let (dir, workspace) =
            setup(&[("parent.md", "body"), ("parent/child.md", "child"), ("new/unrelated.md", "keep")]);
        assert!(RenamePlan::prepare(&workspace, path("parent.md"), path("new.md")).is_err());
        assert!(RenamePlan::prepare(&workspace, path("parent.md"), path("parent/nested.md")).is_err());
        assert!(dir.path().join("parent/child.md").is_file());
        assert!(dir.path().join("new/unrelated.md").is_file());
    }

    #[test]
    fn move_refuses_ignored_destination_and_stale_directory_contents() {
        let (dir, workspace) = setup(&[("group/a.md", "body\n"), (".gitignore", "ignored/\n")]);
        std::fs::create_dir(dir.path().join("ignored")).unwrap();
        let result = RenamePlan::prepare(&workspace, path("group"), path("ignored/group"))
            .and_then(RenamePlan::execute);
        assert!(result.is_err());
        assert!(dir.path().join("group/a.md").is_file());
        let plan = RenamePlan::prepare(&workspace, path("group"), path("new")).unwrap();
        std::fs::create_dir(dir.path().join("group/new-empty")).unwrap();
        assert!(plan.execute().is_err(), "changed directories must invalidate the plan");
    }

    #[test]
    fn rename_preserves_entity_encoded_fragment_and_query() {
        let source = "[a](old.md&#35;Heading) [b](old.md?x=1&amp;y=2#part)\n";
        let (dir, workspace) = setup(&[("old.md", "body\n"), ("source.md", source)]);
        RenamePlan::prepare(&workspace, path("old.md"), path("new.md")).unwrap().execute().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("source.md")).unwrap(),
            source.replace("old.md", "new.md")
        );
    }

    #[cfg(unix)]
    #[test]
    fn move_refuses_symlinked_recovery_directory_and_changed_link_source() {
        use std::os::unix::fs::symlink;
        let (dir, workspace) = setup(&[("a.md", "body\n"), ("b.md", "[[a]]\n")]);
        let outside = tempfile::tempdir().unwrap();
        std::fs::rename(dir.path().join(".aero"), dir.path().join("parked-config")).unwrap();
        symlink(outside.path(), dir.path().join(".aero")).unwrap();
        assert!(
            RenamePlan::prepare(&workspace, path("a.md"), path("new.md"))
                .and_then(RenamePlan::execute)
                .is_err()
        );
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn move_preserves_absolute_parent_and_encoded_paths_and_only_counts_rewrites() {
        let (dir, workspace) = setup(&[
            ("group/a.md", "[root](/target.md#p) [outside](../target.md)\n"),
            ("group/b.md", "unchanged\n"),
            ("target.md", "[back](group/a.md?raw=1)\n"),
        ]);
        let plan = RenamePlan::prepare(&workspace, path("group"), path("moved")).unwrap();
        assert_eq!(plan.other_files_changed(), 1, "unchanged moved files do not count as link rewrites");
        plan.execute().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("moved/a.md")).unwrap(),
            "[root](/target.md#p) [outside](../target.md)\n"
        );
    }

    #[test]
    fn move_refuses_newly_ignored_attachment_paths() {
        let (dir, workspace) =
            setup(&[("a.md", "![image](a.assets/x.png)\n"), (".gitignore", "dest/*.assets/\n")]);
        std::fs::create_dir(dir.path().join("dest")).unwrap();
        std::fs::create_dir(dir.path().join("a.assets")).unwrap();
        std::fs::write(dir.path().join("a.assets/x.png"), b"image").unwrap();
        assert!(
            RenamePlan::prepare(&workspace, path("a.md"), path("dest/a.md"))
                .and_then(RenamePlan::execute)
                .is_err()
        );
        assert!(dir.path().join("a.assets/x.png").exists());
        assert!(dir.path().join("a.md").exists());
    }

    #[test]
    fn move_empty_directory_cannot_disappear_into_ignored_tree() {
        let (dir, workspace) = setup(&[(".gitignore", "ignored/\n")]);
        std::fs::create_dir(dir.path().join("empty")).unwrap();
        std::fs::create_dir(dir.path().join("ignored")).unwrap();
        assert!(
            RenamePlan::prepare(&workspace, path("empty"), path("ignored/empty"))
                .and_then(RenamePlan::execute)
                .is_err()
        );
        assert!(dir.path().join("empty").is_dir());
    }

    #[test]
    fn retitle_does_not_turn_note_embeds_into_attachment_embeds() {
        let (dir, workspace) =
            setup(&[("note.md", "---\ntitle: Old\n---\nbody\n"), ("source.md", "![[Old]]\n")]);
        std::fs::write(dir.path().join("Photo.png"), b"image").unwrap();
        RenamePlan::prepare_title(&workspace, path("note.md"), "Photo.png".into())
            .unwrap()
            .execute()
            .unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("source.md")).unwrap(), "![[note]]\n");
    }

    #[test]
    fn retitle_updates_only_lost_title_targets_and_preserves_yaml_bytes() {
        let original = "\u{feff}---\r\ntitle: 'Old title' # keep\r\naliases: [Stable]\ncustom: untouched\r\n---\r\n\r\nbody\n";
        let source = "[[Old title#Heading|label]] ![[Old title#^id]] [[Stable]] [[note]] [md](note.md)\n";
        let (dir, workspace) = setup(&[("note.md", original), ("source.md", source)]);
        RenamePlan::prepare_title(&workspace, path("note.md"), "New title".into())
            .unwrap()
            .execute()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.md")).unwrap(),
            original.replace("'Old title'", "\"New title\"")
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("source.md")).unwrap(),
            source.replace("Old title", "New title")
        );
        assert!(!dir.path().join("New title.md").exists());
    }

    #[test]
    fn retitle_collision_uses_safe_path_and_rolls_back_title_on_failure() {
        let (dir, workspace) = setup(&[
            ("note.md", "---\ntitle: Old title\n---\nbody\n"),
            ("other.md", "---\ntitle: New title\n---\n"),
            ("source.md", "[[Old title]]\n"),
        ]);
        let plan = RenamePlan::prepare_title(&workspace, path("note.md"), "New title".into()).unwrap();
        let result = plan.execute_with(|p| {
            if p.as_str() == "source.md" {
                Err(RenameError::Invalid("simulated failure".into()))
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(RenameError::Commit { .. })));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.md")).unwrap(),
            "---\ntitle: Old title\n---\nbody\n"
        );
        RenamePlan::prepare_title(&workspace, path("note.md"), "New title".into())
            .unwrap()
            .execute()
            .unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("source.md")).unwrap(), "[[note]]\n");
    }

    #[test]
    fn move_note_rebases_incoming_outgoing_and_attachment_paths() {
        let original = "\u{feff}[[peer]] [peer](peer.md#part) ![image](A.assets/x%20y.png)\r\n![[A.assets/x y.png|240]]\n";
        let (dir, workspace) = setup(&[
            ("old/A.md", original),
            ("old/peer.md", "old peer\n"),
            ("dest/peer.md", "different peer\n"),
            (
                "source.md",
                "[note](old/A.md#part \"title\") ![image](old/A.assets/x%20y.png) [[old/A#part|alias]]\n",
            ),
        ]);
        std::fs::create_dir(dir.path().join("old/A.assets")).unwrap();
        std::fs::write(dir.path().join("old/A.assets/x y.png"), b"image").unwrap();
        RenamePlan::prepare(&workspace, path("old/A.md"), path("dest/B.md")).unwrap().execute().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("dest/B.md")).unwrap(),
            "\u{feff}[[old/peer]] [peer](../old/peer.md#part) ![image](B.assets/x%20y.png)\r\n![[B.assets/x y.png|240]]\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("source.md")).unwrap(),
            "[note](dest/B.md#part \"title\") ![image](dest/B.assets/x%20y.png) [[dest/B#part|alias]]\n"
        );
        assert!(dir.path().join("dest/B.assets/x y.png").is_file());
        assert!(!dir.path().join("old/A.md").exists());
    }

    #[test]
    fn move_directory_preserves_internal_paths_and_rebases_external_paths() {
        let (dir, workspace) = setup(&[
            ("group/a.md", "[b](b.md) [outside](../outside.md) [[group/b]]\n"),
            ("group/b.md", "body\n"),
            ("outside.md", "[a](group/a.md) [[group/b]]\n"),
        ]);
        std::fs::create_dir_all(dir.path().join("dest")).unwrap();
        std::fs::create_dir_all(dir.path().join("group/empty")).unwrap();
        std::fs::write(dir.path().join("group/blob.bin"), b"unchanged").unwrap();
        RenamePlan::prepare(&workspace, path("group"), path("dest/moved")).unwrap().execute().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("dest/moved/a.md")).unwrap(),
            "[b](b.md) [outside](../../outside.md) [[dest/moved/b]]\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("outside.md")).unwrap(),
            "[a](dest/moved/a.md) [[dest/moved/b]]\n"
        );
        assert_eq!(std::fs::read(dir.path().join("dest/moved/blob.bin")).unwrap(), b"unchanged");
        assert!(dir.path().join("dest/moved/empty").is_dir());
        assert!(!dir.path().join("group").exists());
    }

    #[test]
    fn rename_markdown_links_preserve_labels_titles_and_unrelated_bytes() {
        let source = "\u{feff}[中文](old.md#标题 \"留着\") ![图片](old.assets/photo.png)\r\n[ref][n]\n\n[n]: <old.md#part> 'title'\r\n\n`[no](old.md)` [remote](https://example.com/old.md) [missing](missing.md)\n";
        let (dir, workspace) = setup(&[("old.md", "body\n"), ("source.md", source)]);
        std::fs::create_dir(dir.path().join("old.assets")).unwrap();
        std::fs::write(dir.path().join("old.assets/photo.png"), b"photo").unwrap();
        RenamePlan::prepare(&workspace, path("old.md"), path("new.md")).unwrap().execute().unwrap();
        let expected = source
            .replace("(old.md#", "(new.md#")
            .replace("(old.assets/", "(new.assets/")
            .replace("<old.md#", "<new.md#");
        assert_eq!(std::fs::read(dir.path().join("source.md")).unwrap(), expected.as_bytes());
    }

    #[test]
    fn directory_move_rolls_back_all_rewrites_and_preserves_external_changes() {
        let (dir, workspace) =
            setup(&[("group/a.md", "[b](../b.md)\n"), ("b.md", "[[group/a]]\n"), ("c.md", "[[group/a]]\n")]);
        let plan = RenamePlan::prepare(&workspace, path("group"), path("moved")).unwrap();
        let result = plan.execute_with(|p| {
            if p.as_str() == "c.md" {
                std::fs::write(dir.path().join("b.md"), "external\n").unwrap();
                return Err(RenameError::Invalid("simulated failure".into()));
            }
            Ok(())
        });
        assert!(matches!(result, Err(RenameError::Commit { .. })));
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "external\n");
        assert!(dir.path().join("group/a.md").is_file());
        assert!(!dir.path().join("moved").exists());
    }

    #[test]
    fn rename_rewrites_only_resolved_targets_and_preserves_original_bytes() {
        let source = "\u{feff}---\r\ncustom: '留着'\r\n---\r\n\r\n中文 [[ old #标题 | 别名 ]]、[[old.md#^块]]\r\n\n| 列 |\r\n| --- |\r\n| [[old\\|表格别名]] |\r\n\r\n![[old#标题]]\n`[[old]]` \\[[old]] [[missing]] [[#标题]]\n\n```\n[[old]]\n```\n\n$$\n[[old]]\n$$\n";
        let (dir, workspace) = setup(&[
            ("notes/old.md", "# 内容\n\n自己 [[old]]\n"),
            ("notes/source.md", source),
            ("else/source.md", "[[notes/old]] [[notes/old.md|alias]]\n"),
            ("else/old.md", "另一个旧名字\n"),
            ("else/local.md", "[[old]]\n"),
            ("else/new.md", "另一个新名字\n"),
            ("third/source.md", "[[old]] 歧义不要改\n"),
        ]);
        std::fs::create_dir(dir.path().join("notes/old.assets")).unwrap();
        std::fs::write(dir.path().join("notes/old.assets/image.png"), b"image").unwrap();
        let plan = RenamePlan::prepare(&workspace, path("notes/old.md"), path("notes/new.md")).unwrap();
        assert_eq!(plan.other_files_changed(), 2);
        let report = plan.execute().unwrap();
        assert_eq!(report.updated.len(), 3);
        let expected = source
            .replace("[[ old #", "[[ new #")
            .replace("[[old.md#", "[[new.md#")
            .replace("[[old\\|", "[[new\\|")
            .replace("![[old#", "![[new#");
        assert_eq!(std::fs::read(dir.path().join("notes/source.md")).unwrap(), expected.as_bytes());
        assert_eq!(report.links_changed, 7);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("else/source.md")).unwrap(),
            "[[notes/new]] [[notes/new.md|alias]]\n"
        );
        assert_eq!(std::fs::read_to_string(dir.path().join("else/local.md")).unwrap(), "[[old]]\n");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("third/source.md")).unwrap(),
            "[[old]] 歧义不要改\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("notes/new.md")).unwrap(),
            "# 内容\n\n自己 [[new]]\n"
        );
        assert!(!workspace.exists(&path("notes/old.md")));
        assert_eq!(std::fs::read(dir.path().join("notes/new.assets/image.png")).unwrap(), b"image");
        assert!(!dir.path().join("notes/old.assets").exists());
    }

    #[test]
    fn rename_preserves_attachment_embeds_and_disambiguates_note_extensions() {
        for extension in ["png", "PDF"] {
            let source = format!(
                "![[photo.{extension}|400]] ![[photo.{extension}.md#标题]] [[photo.{extension}]] ![[old#标题]]\n"
            );
            let original = format!("photo.{extension}.md");
            let renamed = format!("new.{extension}.md");
            let (dir, workspace) = setup(&[(original.as_str(), "# 标题\n"), ("source.md", &source)]);
            std::fs::write(dir.path().join(format!("photo.{extension}")), b"attachment").unwrap();
            let report =
                RenamePlan::prepare(&workspace, path(&original), path("old.md")).unwrap().execute().unwrap();
            assert_eq!(report.links_changed, 2);
            assert_eq!(
                std::fs::read_to_string(dir.path().join("source.md")).unwrap(),
                format!("![[photo.{extension}|400]] ![[old.md#标题]] [[old]] ![[old#标题]]\n")
            );
            RenamePlan::prepare(&workspace, path("old.md"), path(&renamed)).unwrap().execute().unwrap();
            assert_eq!(
                std::fs::read_to_string(dir.path().join("source.md")).unwrap(),
                format!(
                    "![[photo.{extension}|400]] ![[{renamed}#标题]] [[new.{extension}]] ![[{renamed}#标题]]\n"
                )
            );
            assert_eq!(std::fs::read(dir.path().join(format!("photo.{extension}"))).unwrap(), b"attachment");
        }
    }

    #[test]
    fn rename_preserves_front_matter_aliases_and_ignores_body_title() {
        let original = "\u{feff}---\r\naliases: [old, '雪 山']\r\ncustom: untouched\r\n---\r\n\r\nbody\r\n";
        let source = "\u{feff}[[old]] [[雪 山]] [[old.md]]\r\n";
        let (dir, workspace) = setup(&[("old.md", original), ("source.md", source)]);
        let report =
            RenamePlan::prepare(&workspace, path("old.md"), path("new.md")).unwrap().execute().unwrap();
        assert_eq!(report.links_changed, 1);
        assert_eq!(
            std::fs::read(dir.path().join("source.md")).unwrap(),
            source.replace("[[old.md]]", "[[new.md]]").as_bytes()
        );
        assert_eq!(std::fs::read(dir.path().join("new.md")).unwrap(), original.as_bytes());

        let (dir, workspace) = setup(&[("old.md", "body\n\ntitle: old\n"), ("source.md", "[[old]]\n")]);
        RenamePlan::prepare(&workspace, path("old.md"), path("new.md")).unwrap().execute().unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("source.md")).unwrap(), "[[new]]\n");
    }

    #[test]
    fn rename_preserves_title_links_and_qualifies_new_name_collisions() {
        let (dir, workspace) = setup(&[
            ("notes/old.md", "---\ntitle: 稳定标题\n---\n正文\n"),
            ("else/new.md", "另一个新名字\n"),
            ("else/source.md", "[[old]] [[稳定标题]]\n"),
        ]);
        RenamePlan::prepare(&workspace, path("notes/old.md"), path("notes/new.md"))
            .unwrap()
            .execute()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("else/source.md")).unwrap(),
            "[[notes/new]] [[稳定标题]]\n"
        );
    }

    #[test]
    fn rename_escapes_new_target_and_rejects_unrepresentable_names() {
        let (dir, workspace) = setup(&[("old.md", "正文\n"), ("source.md", "[[old#标题|别名]]\n")]);
        assert!(RenamePlan::prepare(&workspace, path("old.md"), path("a|b.md")).is_err());
        assert!(workspace.exists(&path("old.md")));
        RenamePlan::prepare(&workspace, path("old.md"), path("新#名字.md")).unwrap().execute().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("source.md")).unwrap(),
            "[[新\\#名字#标题|别名]]\n"
        );
    }

    #[test]
    fn rename_aborts_on_stale_sources_namespace_and_destination() {
        let (dir, workspace) = setup(&[("old.md", "正文\n"), ("source.md", "[[old]]\n")]);
        let plan = RenamePlan::prepare(&workspace, path("old.md"), path("new.md")).unwrap();
        let stamp = std::fs::metadata(dir.path().join("source.md")).unwrap().modified().unwrap();
        std::fs::write(dir.path().join("source.md"), "[[外]]\n").unwrap(); // 同字节长度
        std::fs::File::open(dir.path().join("source.md")).unwrap().set_modified(stamp).unwrap();
        assert!(matches!(plan.execute(), Err(RenameError::Changed(_))));
        assert!(workspace.exists(&path("old.md")));
        assert!(!workspace.exists(&path("new.md")));
        assert_eq!(std::fs::read_to_string(dir.path().join("source.md")).unwrap(), "[[外]]\n");

        let plan = RenamePlan::prepare(&workspace, path("old.md"), path("new.md")).unwrap();
        std::fs::write(dir.path().join("added.md"), "新文件\n").unwrap();
        assert!(matches!(plan.execute(), Err(RenameError::Changed(_))));
        let plan = RenamePlan::prepare(&workspace, path("old.md"), path("new.md")).unwrap();
        std::fs::write(dir.path().join("new.md"), "不能覆盖\n").unwrap();
        assert!(plan.execute().is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join("new.md")).unwrap(), "不能覆盖\n");
    }

    #[test]
    fn rename_write_failure_rolls_back_note_assets_and_already_written_links() {
        let (dir, workspace) = setup(&[("a.md", "[[a]]\n"), ("b.md", "[[a|B]]\n"), ("c.md", "[[a#C]]\n")]);
        std::fs::create_dir(dir.path().join("a.assets")).unwrap();
        std::fs::write(dir.path().join("a.assets/item"), b"asset").unwrap();
        let plan = RenamePlan::prepare(&workspace, path("a.md"), path("z.md")).unwrap();
        let result = plan.execute_with(|p| {
            if p.as_str() == "c.md" {
                return Err(RenameError::Invalid("模拟写盘失败".into()));
            }
            Ok(())
        });
        let Err(RenameError::Commit { recovery, rollback, .. }) = result else { panic!("expected failure") };
        assert_eq!(rollback, "已撤回本次改动");
        assert!(recovery.join("manifest.toml").is_file());
        assert_eq!(std::fs::read(recovery.join("0.md")).unwrap(), b"[[a]]\n");
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "[[a]]\n");
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "[[a|B]]\n");
        assert_eq!(std::fs::read_to_string(dir.path().join("c.md")).unwrap(), "[[a#C]]\n");
        assert!(!workspace.exists(&path("z.md")));
        assert_eq!(std::fs::read(dir.path().join("a.assets/item")).unwrap(), b"asset");
    }

    #[test]
    fn rename_rollback_never_overwrites_new_external_content() {
        let (dir, workspace) = setup(&[("a.md", "正文\n"), ("b.md", "[[a]]\n"), ("c.md", "[[a]]\n")]);
        let plan = RenamePlan::prepare(&workspace, path("a.md"), path("z.md")).unwrap();
        let result = plan.execute_with(|p| {
            if p.as_str() == "c.md" {
                std::fs::write(dir.path().join("b.md"), "外部写入，不可覆盖\n").unwrap();
                return Err(RenameError::Invalid("模拟失败".into()));
            }
            Ok(())
        });
        let Err(RenameError::Commit { recovery, rollback, .. }) = result else { panic!("expected failure") };
        assert!(rollback.contains("b.md"));
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "外部写入，不可覆盖\n");
        assert_eq!(std::fs::read(recovery.join("1.md")).unwrap(), b"[[a]]\n");
        assert!(workspace.exists(&path("a.md")));
    }

    #[test]
    fn rename_refuses_attachment_collision_before_moving_the_note() {
        let (dir, workspace) = setup(&[("a.md", "正文\n")]);
        std::fs::create_dir(dir.path().join("a.assets")).unwrap();
        std::fs::create_dir(dir.path().join("b.assets")).unwrap();
        assert!(workspace.rename(&path("a.md"), &path("b.md")).is_err());
        assert!(workspace.exists(&path("a.md")));
        assert!(!workspace.exists(&path("b.md")));
        assert!(dir.path().join("a.assets").exists());
    }

    #[test]
    fn attachment_rename_preserves_binary_and_rewrites_both_link_forms() {
        let original = "![[old.png]] [image](a.assets/old.png#part)\n";
        let (dir, workspace) = setup(&[("a.md", original)]);
        std::fs::create_dir(dir.path().join("a.assets")).unwrap();
        std::fs::write(dir.path().join("a.assets/old.png"), [0, 255, 128, 9]).unwrap();
        let report =
            RenamePlan::prepare_attachment(&workspace, path("a.assets/old.png"), path("a.assets/new.png"))
                .unwrap()
                .execute()
                .unwrap();
        assert_eq!(report.updated, [path("a.md")]);
        assert_eq!(std::fs::read(dir.path().join("a.assets/new.png")).unwrap(), [0, 255, 128, 9]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            original.replace("old.png", "new.png")
        );
        assert!(!workspace.exists(&path("a.assets/old.png")));
    }

    #[test]
    fn attachment_rename_rejects_changed_source_and_rolls_back_write_failure() {
        let (dir, workspace) = setup(&[("a.md", "![[old.png]]\n"), ("b.md", "[image](old.png)\n")]);
        std::fs::write(dir.path().join("old.png"), b"original").unwrap();
        let plan = RenamePlan::prepare_attachment(&workspace, path("old.png"), path("new.png")).unwrap();
        std::fs::write(dir.path().join("old.png"), b"external change").unwrap();
        assert!(matches!(plan.execute(), Err(RenameError::Changed(_))));
        assert!(!workspace.exists(&path("new.png")));
        let plan = RenamePlan::prepare_attachment(&workspace, path("old.png"), path("new.png")).unwrap();
        let result = plan.execute_with(|path| {
            if path.as_str() == "b.md" {
                Err(RenameError::Invalid("injected failure".into()))
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(RenameError::Commit { .. })));
        assert!(workspace.exists(&path("old.png")));
        assert!(!workspace.exists(&path("new.png")));
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "![[old.png]]\n");
    }
}
