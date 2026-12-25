//! Session-wide transaction history. File bytes remain the source of truth;
//! records only connect document undo boundaries across tabs and windows.
use super::*;
use aero_core::transaction::{DirectoryChange, FileChange};
use std::collections::BTreeMap;

#[derive(Clone)]
struct Paths {
    directories: Vec<DirectoryChange>,
    moves: BTreeMap<WorkspacePath, WorkspacePath>,
}

#[derive(Default)]
struct History {
    records: std::collections::HashMap<(String, String), Vec<FileChange>>,
    latest: std::collections::HashMap<(String, WorkspacePath), (String, bool)>,
    paths: std::collections::HashMap<(String, String), Paths>,
}
impl Global for History {}

pub(crate) fn contains(workspace: &str, token: &str, cx: &App) -> bool {
    cx.try_global::<History>().is_some_and(|h| h.records.contains_key(&(workspace.into(), token.into())))
}

pub(super) fn record(
    workspace: &str,
    token: &str,
    changes: &[FileChange],
    direction: Option<bool>,
    cx: &mut App,
) {
    if !cx.has_global::<History>() {
        cx.set_global(History::default());
    }
    cx.update_global::<History, _>(|history, _| {
        if direction.is_none() {
            history.records.insert((workspace.into(), token.into()), changes.to_vec());
        }
        for change in changes {
            history
                .latest
                .insert((workspace.into(), change.path.clone()), (token.into(), direction != Some(false)));
        }
    });
}

pub(super) fn record_paths(
    workspace: &str,
    token: &str,
    directories: &[DirectoryChange],
    moves: &BTreeMap<WorkspacePath, WorkspacePath>,
    direction: Option<bool>,
    cx: &mut App,
) {
    if !cx.has_global::<History>() {
        cx.set_global(History::default());
    }
    if direction.is_none() {
        cx.update_global::<History, _>(|history, _| {
            history.paths.insert(
                (workspace.into(), token.into()),
                Paths { directories: directories.to_vec(), moves: moves.clone() },
            );
        });
    }
}

pub(crate) fn attach(workspace: &str, path: &WorkspacePath, doc: &mut aero_core::Document, cx: &App) {
    let Some(history) = cx.try_global::<History>() else { return };
    let Some((token, applied)) = history.latest.get(&(workspace.into(), path.clone())) else { return };
    let Some(changes) = history.records.get(&(workspace.into(), token.clone())) else { return };
    let Some(change) = changes.iter().find(|c| &c.path == path) else { return };
    let relocated = history.paths.get(&(workspace.into(), token.clone())).and_then(|paths| {
        let (from, to) =
            paths.moves.iter().find(|(from, to)| if *applied { *to == path } else { *from == path })?;
        Some(FileChange {
            path: path.clone(),
            before: changes.iter().find(|c| &c.path == from)?.before.clone(),
            after: changes.iter().find(|c| &c.path == to)?.after.clone(),
        })
    });
    let change = relocated.as_ref().unwrap_or(change);
    if (if *applied { &change.after } else { &change.before }).as_deref() == Some(doc.to_bytes().as_slice()) {
        let after = change
            .after
            .as_deref()
            .and_then(|b| aero_core::Document::from_bytes(b).ok())
            .unwrap_or_default()
            .to_string();
        let mut base = change
            .before
            .as_deref()
            .and_then(|b| aero_core::Document::from_bytes(b).ok())
            .unwrap_or_default();
        let _ = base.edit_transaction(vec![aero_core::Edit::replace(0..base.len(), after)], token);
        base.reparse();
        if !*applied {
            base.undo();
            base.reparse();
        }
        *doc = base;
    }
}

impl WorkspaceView {
    pub(super) fn request_history(
        &mut self,
        token: &str,
        redo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let Some(changes) = cx
            .try_global::<History>()
            .and_then(|h| h.records.get(&(open.workspace.id().into(), token.into())))
            .cloned()
        else {
            window.push_notification(Notification::warning("此关联操作的会话记录已不可用。"), cx);
            return;
        };
        for editor in Editor::live_editors(open.workspace.id(), cx) {
            let editor = editor.read(cx);
            if changes.iter().any(|c| &c.path == editor.path())
                && editor.history_transaction(redo) != Some(token)
            {
                let path = editor.path().clone();
                window.push_notification(
                    Notification::warning(format!(
                        "请先撤销「{}」中的后续编辑，再撤销关联操作。点击前往该文档。",
                        path.stem()
                    ))
                    .autohide(false)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_note(path.clone(), window, cx)),
                    ),
                    cx,
                );
                return;
            }
        }
        let paths = cx
            .try_global::<History>()
            .and_then(|h| h.paths.get(&(open.workspace.id().into(), token.into())))
            .cloned();
        let changes = if redo { changes } else { changes.iter().map(FileChange::reverse).collect() };
        let journal = self.data_dir.join("transactions").join(open.workspace.id());
        let operation = match paths {
            Some(paths) => files::Operation::PathTransaction {
                token: token.into(),
                changes,
                directories: if redo {
                    paths.directories
                } else {
                    paths.directories.iter().map(DirectoryChange::reverse).collect()
                },
                moves: if redo {
                    paths.moves
                } else {
                    paths.moves.into_iter().map(|(from, to)| (to, from)).collect()
                },
                direction: Some(redo),
                plan: None,
                journal,
            },
            None => files::Operation::Transaction {
                token: token.into(),
                changes,
                history_changes: None,
                direction: Some(redo),
                open: None,
                journal,
            },
        };
        self.request_operation(PendingOperation::File(operation), window, cx);
    }
}
