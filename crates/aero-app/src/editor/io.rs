use super::*;

#[derive(Default)]
pub(super) struct IoState {
    pub epoch: u64,
    pub checking: Option<Task<()>>,
    pub check_generation: u64,
    pub writing: bool,
    pub pending: Option<WriteJob>,
    pub suspended: bool,
    pub pending_cuts: Vec<String>,
    pub strict_save: bool,
    pub pause_save: bool,
    pub remove_after_save: Option<WorkspacePath>,
}

#[derive(Clone)]
pub(super) struct Saved {
    pub stamp: FileStamp,
    pub text: aero_core::Rope,
    pub bom: bool,
    pub ending: aero_core::LineEnding,
    pub merge_base: Option<aero_core::Rope>,
}

impl Saved {
    pub(super) fn bytes(&self) -> Vec<u8> {
        aero_core::SourceText::encode(&String::from(&self.text), self.bom, self.ending)
    }
}

#[derive(Clone)]
pub(super) struct SaveOutcome {
    pub result: Result<Option<Saved>, String>,
    pub conflict: Option<WorkspacePath>,
    pub protected_conflict: bool,
}

// Accepted writes start immediately, independently of GPUI polling a future. Native
// termination can therefore wait for them even after the executor stops polling.
#[derive(Clone)]
pub(super) struct WriteJob {
    path: WorkspacePath,
    epoch: u64,
    version: u64,
    result: std::sync::Arc<(std::sync::Mutex<Option<SaveOutcome>>, std::sync::Condvar)>,
}

impl WriteJob {
    pub(super) fn spawn(
        path: WorkspacePath,
        epoch: u64,
        version: u64,
        work: impl FnOnce() -> SaveOutcome + Send + 'static,
    ) -> Self {
        let result = std::sync::Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new()));
        let output = result.clone();
        let operation = crate::diagnostics::Operation::new(
            "save_write",
            crate::diagnostics::Facts { epoch, version, ..Default::default() },
        );
        let queued = std::time::Instant::now();
        let failed = operation.clone();
        let started = std::thread::Builder::new().name("aero-save".into()).spawn(move || {
            operation.stage(
                "running",
                crate::diagnostics::Facts {
                    queue_us: queued.elapsed().as_micros() as u64,
                    ..Default::default()
                },
            );
            let outcome = operation
                .scope(|| std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)))
                .unwrap_or_else(|_| SaveOutcome {
                    result: Err("保存线程意外终止".into()),
                    conflict: None,
                    protected_conflict: false,
                });
            if outcome.conflict.is_some() {
                operation.stage("conflict", Default::default());
            }
            operation.finish(if outcome.result.is_ok() {
                crate::diagnostics::Outcome::Ok
            } else {
                crate::diagnostics::Outcome::Failed
            });
            *output.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(outcome);
            output.1.notify_all();
        });
        if let Err(error) = started {
            failed.finish(crate::diagnostics::Outcome::Failed);
            *result.0.lock().unwrap() = Some(SaveOutcome {
                result: Err(error.to_string()),
                conflict: None,
                protected_conflict: false,
            });
        }
        Self { path, epoch, version, result }
    }

    pub(super) fn wait(&self) -> SaveOutcome {
        let mut result = self.result.0.lock().unwrap_or_else(|p| p.into_inner());
        while result.is_none() {
            result = self.result.1.wait(result).unwrap_or_else(|p| p.into_inner());
        }
        result.as_ref().unwrap().clone()
    }
}

#[derive(Clone, Copy)]
pub(super) enum SaveIntent {
    Edit,
    Snapshot,
}

#[derive(Clone)]
pub(super) struct SaveRequest {
    pub workspace: std::sync::Arc<Workspace>,
    pub path: WorkspacePath,
    pub known: FileStamp,
    pub base: aero_core::Rope,
    pub intent: SaveIntent,
    pub conflict_base: WorkspacePath,
    pub snapshot: aero_core::Snapshot,
    pub bom: bool,
    pub ending: aero_core::LineEnding,
    pub epoch: u64,
    pub missing_file: MissingFile,
    pub pending_cut: Option<(Document, Vec<String>)>,
    pub strict: bool,
}

/// Automatic saves respect a deletion. An explicit save may recreate the file.
#[derive(Clone, Copy)]
pub(super) enum MissingFile {
    Skip,
    Recreate,
}

impl SaveRequest {
    fn content(&self) -> Result<(aero_core::Rope, bool, aero_core::LineEnding), String> {
        match &self.pending_cut {
            Some((doc, tokens)) => {
                let doc = restore_pending_cuts(doc, tokens)?;
                Ok((doc.text().clone(), doc.bom, doc.line_ending))
            }
            None => Ok((self.snapshot.text().clone(), self.bom, self.ending)),
        }
    }

    pub(super) fn save(self) -> SaveOutcome {
        let mut conflict = None;
        let mut protected_conflict = false;
        let result = (|| {
            crate::diagnostics::stage_current("disk_check", Default::default());
            let (disk, known) = match self.workspace.read_bytes(&self.path) {
                Ok(value) => value,
                Err(WorkspaceError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                    if matches!(self.missing_file, MissingFile::Skip) {
                        return Ok(None);
                    }
                    let (text, bom, ending) = self.content()?;
                    let bytes = aero_core::SourceText::encode(&String::from(&text), bom, ending);
                    let stamp =
                        self.workspace.create_bytes(&self.path, &bytes).map_err(|error| error.to_string())?;
                    return Ok(Some(Saved { stamp, text, bom, ending, merge_base: None }));
                }
                Err(error) => return Err(format!("无法校验磁盘版本，已停止保存：{error}")),
            };
            if self.strict && known.hash != self.known.hash {
                protected_conflict = true;
                return Err(format!("文件版本冲突：{}，已保留编辑内容", self.path));
            }
            let (mut text, mut bom, mut ending) = self.content()?;
            let mut merge_base = None;
            if known.hash != self.known.hash {
                let merged = if matches!(self.intent, SaveIntent::Edit) {
                    let base = String::from(&self.base);
                    let local = String::from(&text);
                    aero_core::SourceText::decode(&disk).ok().and_then(|remote| {
                        let base_id = aero_core::identity::read(&Document::from_text(&base)).ok()?.id;
                        let remote_id =
                            aero_core::identity::read(&Document::from_text(&remote.text)).ok()?.id;
                        if matches!((&base_id, &remote_id), (Some(base), Some(remote)) if base != remote) {
                            return None;
                        }
                        let merged = aero_core::merge::merge(&base, &local, &remote.text)?;
                        Some((merged, remote.bom, remote.line_ending))
                    })
                } else {
                    None
                };
                if let Some((merged, remote_bom, remote_ending)) = merged {
                    merge_base = Some(text.clone());
                    text = aero_core::Rope::from_str(&merged);
                    bom = remote_bom;
                    ending = remote_ending;
                } else {
                    conflict = Some(
                        backup(&self.workspace, self.conflict_base.clone(), &disk)
                            .map_err(|error| format!("无法保存冲突副本，已停止保存：{error}"))?,
                    );
                }
            }
            let bytes = aero_core::SourceText::encode(&String::from(&text), bom, ending);
            let stamp = if bytes == disk {
                known
            } else {
                aero_core::transaction::check_writable(&self.workspace, &self.path)?;
                crate::diagnostics::stage_current(
                    "write_begin",
                    crate::diagnostics::Facts { bytes: bytes.len() as u64, ..Default::default() },
                );
                let stamp = self.workspace.replace_bytes(&self.path, &disk, &bytes).map_err(|error| {
                    protected_conflict = matches!(error, WorkspaceError::VersionConflict(_));
                    error.to_string()
                })?;
                crate::diagnostics::stage_current("write_done", Default::default());
                stamp
            };
            Ok(Some(Saved { stamp, text, bom, ending, merge_base }))
        })();
        SaveOutcome { result, conflict, protected_conflict }
    }

    pub(super) fn finish(
        mut self,
        previous: Option<WriteJob>,
        dirty: bool,
        remove: Option<WorkspacePath>,
    ) -> SaveGuard {
        SaveGuard(WriteJob::spawn(self.path.clone(), self.epoch, self.snapshot.version(), move || {
            let mut conflict = None;
            if let Some(previous) = previous {
                let outcome = previous.wait();
                if previous.path == self.path && previous.epoch == self.epoch {
                    match &outcome.result {
                        Ok(Some(saved)) => {
                            if previous.version == self.snapshot.version() {
                                return outcome;
                            }
                            if let Some(base) = &saved.merge_base
                                && matches!(self.intent, SaveIntent::Edit)
                            {
                                let (local, _, _) = match self.content() {
                                    Ok(content) => content,
                                    Err(error) => {
                                        return SaveOutcome {
                                            result: Err(error),
                                            conflict: outcome.conflict,
                                            protected_conflict: false,
                                        };
                                    }
                                };
                                if let Some(merged) = aero_core::merge::merge(
                                    &String::from(base),
                                    &String::from(&local),
                                    &String::from(&saved.text),
                                ) {
                                    self.snapshot = Document::from_text(&merged).snapshot();
                                    self.pending_cut = None;
                                    self.bom = saved.bom;
                                    self.ending = saved.ending;
                                } else {
                                    conflict = match backup(
                                        &self.workspace,
                                        self.conflict_base.clone(),
                                        &saved.bytes(),
                                    ) {
                                        Ok(copy) => Some(copy),
                                        Err(error) => {
                                            return SaveOutcome {
                                                result: Err(error.to_string()),
                                                conflict: outcome.conflict,
                                                protected_conflict: false,
                                            };
                                        }
                                    };
                                }
                            }
                            self.known = saved.stamp;
                            self.base = saved.text.clone();
                        }
                        Ok(None) => {}
                        // Do not retry a failed write/backup during irrevocable native shutdown.
                        Err(_) => return outcome,
                    }
                    conflict = conflict.or(outcome.conflict);
                }
            }
            if !dirty {
                return SaveOutcome { result: Ok(None), conflict, protected_conflict: false };
            }
            let workspace = self.workspace.clone();
            let mut outcome = self.save();
            if outcome.conflict.is_none() {
                outcome.conflict = conflict;
            }
            if matches!(outcome.result, Ok(Some(_)))
                && let Some(path) = remove
                && let Err(error) = std::fs::remove_file(workspace.fs_path(&path))
            {
                log::warn!("remove conflict copy: {error}");
            }
            outcome
        }))
    }
}

pub(crate) struct SaveGuard(WriteJob);

impl SaveGuard {
    pub(super) fn wait(&self) -> SaveOutcome {
        self.0.wait()
    }
    pub(super) fn job(&self) -> WriteJob {
        self.0.clone()
    }
}

impl Drop for SaveGuard {
    fn drop(&mut self) {
        let outcome = self.wait();
        if let Err(error) = outcome.result {
            log::error!("save during native termination: {error}");
        }
    }
}

pub(super) fn disk_state(
    workspace: &Workspace,
    path: &WorkspacePath,
    known: FileStamp,
) -> Result<(Disk, FileStamp), WorkspaceError> {
    let (mtime, size) = match workspace.stat(path) {
        Ok(stamp) => stamp,
        Err(WorkspaceError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Disk::Missing, known));
        }
        Err(error) => return Err(error),
    };
    if mtime == known.mtime && size == known.size {
        return Ok((Disk::Unchanged, known));
    }
    let (bytes, stamp) = workspace.read_bytes(path)?;
    if stamp.hash == known.hash { Ok((Disk::Unchanged, stamp)) } else { Ok((Disk::Changed(bytes), stamp)) }
}

pub(super) fn backup(
    workspace: &Workspace,
    base: WorkspacePath,
    bytes: &[u8],
) -> Result<WorkspacePath, WorkspaceError> {
    for attempt in 0..1000 {
        let path = if attempt == 0 {
            base.clone()
        } else {
            WorkspacePath::new(&format!("{}-{attempt}.md", base.as_str().trim_end_matches(".md")))?
        };
        match workspace.create_bytes(&path, bytes) {
            Ok(_) => return Ok(path),
            Err(WorkspaceError::Io { source, .. }) if source.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(WorkspaceError::AlreadyExists(base.to_string()))
}

#[cfg(test)]
mod tests {
    use super::{MissingFile, SaveOutcome, SaveRequest, WriteJob};
    use aero_core::{Document, Edit, Workspace, WorkspacePath};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    fn request() -> (tempfile::TempDir, SaveRequest) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), b"base\n").unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let path = WorkspacePath::new("a.md").unwrap();
        let (mut doc, known) = workspace.read(&path).unwrap();
        doc.edit(Edit::insert(0, "first ")).unwrap();
        let request = SaveRequest {
            workspace,
            path,
            known,
            base: aero_core::Rope::from_str("base\n"),
            intent: super::SaveIntent::Edit,
            conflict_base: WorkspacePath::new("a.conflict-test.md").unwrap(),
            snapshot: doc.snapshot(),
            bom: true,
            ending: aero_core::LineEnding::CrLf,
            epoch: 7,
            missing_file: MissingFile::Skip,
            pending_cut: None,
            strict: false,
        };
        (dir, request)
    }

    #[test]
    fn character_level_save_merges_same_line_and_preserves_remote_encoding() {
        let (dir, mut request) = request();
        let base = "first middle last\n";
        request.known = request.workspace.write_bytes(&request.path, base.as_bytes()).unwrap();
        request.base = aero_core::Rope::from_str(base);
        request.snapshot = Document::from_text("FIRST middle last\n").snapshot();
        std::fs::write(dir.path().join("a.md"), "\u{feff}first middle LAST\r\n").unwrap();
        let outcome = request.save();
        assert!(outcome.conflict.is_none());
        assert!(!outcome.protected_conflict);
        assert!(outcome.result.unwrap().unwrap().merge_base.is_some());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "\u{feff}FIRST middle LAST\r\n"
        );
        assert!(!dir.path().join("a.conflict-test.md").exists());
    }

    #[test]
    fn merged_save_preserves_the_remote_bom_and_line_endings() {
        let (dir, mut request) = request();
        let base = "first\n\nmiddle\n\nlast\n";
        request.known = request.workspace.write_bytes(&request.path, base.as_bytes()).unwrap();
        request.base = aero_core::Rope::from_str(base);
        request.snapshot = Document::from_text("first local\n\nmiddle\n\nlast\n").snapshot();
        std::fs::write(dir.path().join("a.md"), "\u{feff}first\r\n\r\nmiddle\r\n\r\nlast remote\r\n")
            .unwrap();
        let outcome = request.save();
        assert!(outcome.conflict.is_none());
        let saved = outcome.result.unwrap().unwrap();
        assert!(saved.merge_base.is_some());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "\u{feff}first local\r\n\r\nmiddle\r\n\r\nlast remote\r\n"
        );
    }

    #[test]
    fn managed_identity_changes_are_not_automatically_merged() {
        let (dir, mut request) = request();
        let old = aero_core::identity::new_document_id();
        let new = aero_core::identity::new_document_id();
        let base = format!("---\naero:\n  id: {old}\n---\n\nbody\n");
        let remote = format!("---\naero:\n  id: {new}\n---\n\nbody\n");
        request.known = request.workspace.write_bytes(&request.path, base.as_bytes()).unwrap();
        request.base = aero_core::Rope::from_str(&base);
        request.snapshot = Document::from_text(&base.replace("body", "body local")).snapshot();
        std::fs::write(dir.path().join("a.md"), &remote).unwrap();
        let outcome = request.save();
        let copy = outcome.conflict.expect("身份变化必须保留磁盘副本");
        assert!(outcome.result.unwrap().unwrap().merge_base.is_none());
        assert_eq!(std::fs::read_to_string(dir.path().join(copy.as_str())).unwrap(), remote);
    }

    #[test]
    fn strict_save_refuses_even_disjoint_external_changes() {
        let (dir, mut request) = request();
        let base = "first\n\nlast\n";
        request.known = request.workspace.write_bytes(&request.path, base.as_bytes()).unwrap();
        request.base = aero_core::Rope::from_str(base);
        request.snapshot = Document::from_text("first local\n\nlast\n").snapshot();
        request.strict = true;
        let remote = "first\n\nlast remote\n";
        std::fs::write(dir.path().join("a.md"), remote).unwrap();
        let outcome = request.save();
        assert!(outcome.result.is_err());
        assert!(outcome.protected_conflict);
        assert!(outcome.conflict.is_none());
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), remote);
    }

    #[test]
    fn native_barrier_rebases_newer_input_on_a_pending_merged_save() {
        let (dir, mut first) = request();
        let base = "first\n\nmiddle\n\nlast\n";
        let local = "first local\n\nmiddle\n\nlast\n";
        first.known = first.workspace.write_bytes(&first.path, base.as_bytes()).unwrap();
        first.base = aero_core::Rope::from_str(base);
        first.snapshot = Document::from_text(local).snapshot();
        let mut newest = first.clone();
        let mut doc = Document::from_text(local);
        doc.edit(Edit::insert(local.find("last").unwrap() + 4, " newest")).unwrap();
        newest.snapshot = doc.snapshot();
        let remote = "first\n\nmiddle remote\n\nlast\n";
        std::fs::write(dir.path().join("a.md"), remote).unwrap();
        let (release, gate) = mpsc::channel();
        let pending = WriteJob::spawn(first.path.clone(), first.epoch, first.snapshot.version(), move || {
            gate.recv().unwrap();
            first.save()
        });
        let guard = newest.finish(Some(pending), true, None);
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), remote);
        release.send(()).unwrap();
        let outcome = guard.wait();
        assert!(outcome.result.unwrap().is_some());
        assert!(outcome.conflict.is_none());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "first local\n\nmiddle remote\n\nlast newest\n"
        );
    }

    #[test]
    fn native_barrier_rebases_same_line_changes_and_newer_input() {
        let (dir, mut first) = request();
        let base = "first middle last\n";
        let local = "FIRST middle last\n";
        first.known = first.workspace.write_bytes(&first.path, base.as_bytes()).unwrap();
        first.base = aero_core::Rope::from_str(base);
        first.snapshot = Document::from_text(local).snapshot();
        let mut newest = first.clone();
        let mut doc = Document::from_text(local);
        doc.edit(Edit::insert(local.find("last").unwrap() + 4, " newest")).unwrap();
        newest.snapshot = doc.snapshot();
        std::fs::write(dir.path().join("a.md"), "first MIDDLE last\n").unwrap();
        let (release, gate) = mpsc::channel();
        let pending = WriteJob::spawn(first.path.clone(), first.epoch, first.snapshot.version(), move || {
            gate.recv().unwrap();
            first.save()
        });
        let guard = newest.finish(Some(pending), true, None);
        release.send(()).unwrap();
        let outcome = guard.wait();
        assert!(outcome.result.unwrap().is_some());
        assert!(outcome.conflict.is_none());
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "FIRST MIDDLE last newest\n");
    }

    #[test]
    fn native_barrier_waits_pending_write_then_persists_newest_snapshot() {
        let (dir, first) = request();
        let mut newest = first.clone();
        let mut doc = Document::from_bytes(b"first base\n").unwrap();
        doc.edit(Edit::insert(0, "newest ")).unwrap();
        doc.edit(Edit::insert(0, "latest ")).unwrap();
        newest.snapshot = doc.snapshot();
        let (release, gate) = mpsc::channel();
        let pending = WriteJob::spawn(first.path.clone(), first.epoch, first.snapshot.version(), move || {
            gate.recv().unwrap();
            first.save()
        });
        let guard = newest.finish(Some(pending), true, None);
        assert_eq!(std::fs::read(dir.path().join("a.md")).unwrap(), b"base\n");
        release.send(()).unwrap();
        assert!(guard.wait().result.unwrap().is_some());
        assert_eq!(
            std::fs::read(dir.path().join("a.md")).unwrap(),
            b"\xef\xbb\xbflatest newest first base\r\n"
        );
        assert!(
            !dir.path().join("a.conflict-test.md").exists(),
            "our pending write is not an external conflict"
        );
    }

    #[test]
    fn pending_cut_save_and_native_barrier_keep_the_restorable_source_on_disk() {
        let (dir, mut request) = request();
        let original = "movable\n\nsecond\n\nremaining\n\n";
        request.known = request.workspace.write_bytes(&request.path, original.as_bytes()).unwrap();
        let mut doc = Document::from_text(original);
        doc.edit_transaction(vec![Edit::delete(0..9)], "cut").unwrap();
        doc.edit_transaction(vec![Edit::delete(0..8)], "second-cut").unwrap();
        doc.edit(Edit::insert(9, " edited")).unwrap();
        request.snapshot = doc.snapshot();
        request.pending_cut = Some((doc, vec!["cut".into(), "second-cut".into()]));
        request.strict = true;
        let expected = "movable\n\nsecond\n\nremaining edited\n\n";
        let outcome = request.clone().save();
        request.known = outcome.result.unwrap().unwrap().stamp;
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), expected);
        assert!(request.finish(None, true, None).wait().result.unwrap().is_some());
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), expected);
    }

    #[test]
    fn native_barrier_failed_backup_never_overwrites_disk() {
        let (dir, mut request) = request();
        std::fs::write(dir.path().join("a.md"), b"external version\n").unwrap();
        request.conflict_base = WorkspacePath::new(&format!("{}.md", "x".repeat(256))).unwrap();
        let guard = request.finish(None, true, None);
        assert!(guard.wait().result.is_err());
        assert_eq!(std::fs::read(dir.path().join("a.md")).unwrap(), b"external version\n");
    }

    #[test]
    fn native_barrier_drop_waits_even_without_polling_async_wait() {
        let (dir, request) = request();
        let (release, gate) = mpsc::channel();
        let pending = WriteJob::spawn(request.path.clone(), request.epoch, 0, move || {
            gate.recv().unwrap();
            SaveOutcome { result: Ok(None), conflict: None, protected_conflict: false }
        });
        let guard = request.finish(Some(pending), true, None);
        let (dropping, entered) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            dropping.send(()).unwrap();
            drop(guard);
            done.send(()).unwrap();
        });
        entered.recv().unwrap();
        assert!(finished.recv_timeout(Duration::from_millis(30)).is_err(), "Drop must wait for accepted I/O");
        release.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
        thread.join().unwrap();
        assert_eq!(std::fs::read(dir.path().join("a.md")).unwrap(), b"\xef\xbb\xbffirst base\r\n");
    }

    #[gpui_kit::test]
    fn native_barrier_captures_new_input_before_accepted_save_is_polled(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let (dir, request) = request();
        let (doc, stamp) = request.workspace.read(&request.path).unwrap();
        cx.update(gpui_kit::init);
        let editor = cx.new(|cx| super::Editor::new(request.workspace, request.path, doc, stamp, cx));
        let (guard, wait) = editor.update(cx, |e, cx| {
            e.doc.edit(Edit::insert(0, "first ")).unwrap();
            e.after_doc_change(cx);
            e.save_now(cx);
            e.doc.edit(Edit::insert(0, "newest ")).unwrap();
            e.after_doc_change(cx);
            e.native_save_barrier(cx)
        });
        drop(wait);
        drop(guard);
        assert_eq!(std::fs::read(dir.path().join("a.md")).unwrap(), b"newest first base\n");
        assert_eq!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().contains("conflict"))
                .count(),
            0
        );
    }

    #[gpui_kit::test]
    fn suspension_cancels_checks_and_blocks_save_restore_and_disk_choice(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let (dir, request) = request();
        let (doc, stamp) = request.workspace.read(&request.path).unwrap();
        cx.update(gpui_kit::init);
        let editor = cx.new(|cx| super::Editor::new(request.workspace, request.path, doc, stamp, cx));
        editor.update(cx, |e, cx| {
            e.check_external(cx);
            assert!(e.suspend_io(cx));
            assert!(e.io.checking.is_none());
            std::fs::rename(dir.path().join("a.md"), dir.path().join("new.md")).unwrap();
            e.check_external(cx);
            assert!(e.io.checking.is_none());
            e.set_banner(Some(super::Banner::Deleted), cx);
            e.restore_deleted(cx);
            assert!(!e.io.writing);
            e.dirty = true;
            e.save_now(cx);
            assert!(!e.io.writing);
            assert!(e.flush_sync().is_err());
            let copy = WorkspacePath::new("copy.md").unwrap();
            e.workspace.create_bytes(&copy, b"other\n").unwrap();
            e.set_banner(Some(super::Banner::Conflict { copy }), cx);
            e.take_disk_version(cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| editor.read(cx).doc.to_string()), "base\n");
        assert!(!dir.path().join("a.md").exists());
        editor.update(cx, |e, cx| {
            e.set_path(WorkspacePath::new("new.md").unwrap(), cx);
            e.resume_io(cx);
            assert!(!e.io.suspended);
            e.save_now(cx);
        });
        cx.run_until_parked();
        assert!(!dir.path().join("a.md").exists());
    }

    #[test]
    fn native_barrier_does_not_recreate_missing_file() {
        let (dir, request) = request();
        std::fs::remove_file(dir.path().join("a.md")).unwrap();
        let guard = request.finish(None, true, None);
        assert!(guard.wait().result.unwrap().is_none());
        assert!(!dir.path().join("a.md").exists());
    }
}
