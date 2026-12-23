use super::*;

struct MergeCheck {
    path: WorkspacePath,
    epoch: u64,
    version: u64,
}

struct Rebase {
    edits: Vec<Edit>,
    parsed: aero_core::ParseOutput,
    clean: bool,
}

impl Editor {
    pub(super) fn rebase_saved(
        &mut self,
        saved: io::Saved,
        operation: crate::diagnostics::Operation,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.doc.snapshot();
        let check = MergeCheck { path: self.path.clone(), epoch: self.io.epoch, version: snapshot.version() };
        let window = self.window;
        let workspace = self.workspace.clone();
        let conflict = self.conflict_path();
        self.io.writing = true;
        self.save_state = SaveState::Saving;
        cx.emit(EditorEvent::Changed);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let base = saved.merge_base.as_ref().expect("merged saves carry their original snapshot").clone();
            let disk = saved.text.clone();
            let rebased = cx
                .background_spawn(async move {
                    let base = String::from(&base);
                    let local = String::from(snapshot.text());
                    let disk = String::from(&disk);
                    aero_core::merge::merge(&base, &local, &disk).map(|merged| Rebase {
                        edits: aero_core::merge::edits(&local, &merged),
                        parsed: aero_core::parse(&merged),
                        clean: merged == disk,
                    })
                })
                .await;
            let mut proposal = Some(rebased);
            let delivered = window
                .and_then(|handle| {
                    handle
                        .update(cx, |_, window, cx| {
                            this.update(cx, |editor, cx| {
                                editor.receive_merge(
                                    &check,
                                    &saved,
                                    proposal.take().expect("one merge delivery"),
                                    Some(window),
                                    &operation,
                                    cx,
                                )
                            })
                        })
                        .ok()
                })
                .and_then(Result::ok);
            let backup = match delivered {
                Some(backup) => backup,
                None => match proposal.take() {
                    Some(proposal) => this
                        .update(cx, |editor, cx| {
                            editor.receive_merge(&check, &saved, proposal, None, &operation, cx)
                        })
                        .unwrap_or(false),
                    None => false,
                },
            };
            if !backup {
                return;
            }
            let bytes = saved.bytes();
            let copy = cx.background_spawn(async move { io::backup(&workspace, conflict, &bytes) }).await;
            let _ = this.update(cx, |editor, cx| {
                editor.io.writing = false;
                if editor.io.epoch != check.epoch || editor.path != check.path {
                    return;
                }
                match copy {
                    Ok(copy)
                        if !editor.io.pending_cuts.is_empty()
                            || editor.io.strict_save
                            || editor.io.suspended
                            || editor.io.pause_save =>
                    {
                        editor.io.strict_save = true;
                        editor.set_banner(Some(Banner::ProtectedConflict), cx);
                        editor.save_failed("合并期间文档进入事务保护，已保留编辑内容。".into(), cx);
                        cx.emit(EditorEvent::PathsTouched(vec![copy]));
                    }
                    Ok(copy) => {
                        editor.base = saved.text.clone();
                        editor.stamp = saved.stamp;
                        editor.doc.bom = saved.bom;
                        editor.doc.line_ending = saved.ending;
                        editor.dirty = true;
                        editor.save_state = SaveState::Dirty;
                        editor.set_banner(Some(Banner::Conflict { copy: copy.clone() }), cx);
                        editor.schedule_save(cx);
                        cx.emit(EditorEvent::PathsTouched(vec![copy]));
                    }
                    Err(error) => {
                        editor.io.strict_save = true;
                        editor.set_banner(Some(Banner::ProtectedConflict), cx);
                        editor.save_failed(format!("无法保留合并版本，已停止保存：{error}"), cx);
                    }
                }
                cx.emit(EditorEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    fn receive_merge(
        &mut self,
        check: &MergeCheck,
        saved: &io::Saved,
        proposal: Option<Rebase>,
        mut window: Option<&mut Window>,
        operation: &crate::diagnostics::Operation,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.io.epoch != check.epoch || self.path != check.path {
            self.io.writing = false;
            self.save_state = if self.dirty { SaveState::Dirty } else { SaveState::Clean };
            cx.emit(EditorEvent::Changed);
            cx.notify();
            return false;
        }
        if self.doc.version() != check.version
            || !self.io.pending_cuts.is_empty()
            || self.io.strict_save
            || self.io.suspended
            || self.io.pause_save
            || window.as_deref_mut().is_some_and(|window| self.input_composing(window, cx))
        {
            return true;
        }
        let Some(proposal) = proposal else { return true };
        self.apply_merge(saved, proposal, window, operation, cx);
        false
    }

    fn apply_merge(
        &mut self,
        saved: &io::Saved,
        proposal: Rebase,
        mut window: Option<&mut Window>,
        operation: &crate::diagnostics::Operation,
        cx: &mut Context<Self>,
    ) {
        let selected_blocks = self.selection.and_then(|selected| {
            Some((self.units.get(selected.anchor)?.id, self.units.get(selected.head)?.id))
        });
        let owner = self.focused.as_ref().and_then(|focused| {
            let id = focused.id?;
            let block = self.doc.blocks().find(id)?;
            let range = self.doc.range_of(block);
            if focused.range.start < range.start || focused.range.end > range.end {
                return None;
            }
            let hash = if self.doc.is_parse_stale() {
                aero_core::hash_bytes(self.doc.block_text(block).as_bytes())
            } else {
                block.hash
            };
            Some((id, hash, focused.range.start - range.start..focused.range.end - range.start))
        });
        let inherited = self.focused.as_ref().and_then(|focused| focused.empty_attrs.clone());
        let restore = window.as_deref_mut().and_then(|window| {
            self.focused.as_ref().and_then(|focused| {
                let focus = focused.textarea.focus_handle(cx);
                if !focus.is_focused(window) {
                    return None;
                }
                let selected = focused.textarea.read(cx).selected_range();
                let start = map_position(focused.range.start + selected.start, &proposal.edits);
                let end = map_position(focused.range.start + selected.end, &proposal.edits);
                Some((start..end, focus))
            })
        });
        let changed = !proposal.edits.is_empty();
        let old_focus = if changed { self.focused.take() } else { None };
        if changed {
            self.selection = None;
            self.wiki = None;
            self.tag_menu = None;
            self.slash = None;
            self.last_edit_at = None;
            self.doc.edit_group(proposal.edits).expect("merge edits match the checked snapshot");
        }
        self.doc.apply_parse(self.doc.version(), proposal.parsed);
        self.doc.bom = saved.bom;
        self.doc.line_ending = saved.ending;
        self.after_doc_change(cx);
        let mut kept = !changed;
        if let (Some(mut focused), Some((id, hash, relative))) = (old_focus, owner)
            && self.units.iter().any(|unit| unit.id == id)
            && let Some(block) = self.doc.blocks().find(id).filter(|block| block.hash == hash)
        {
            let start = self.doc.range_of(block).start;
            focused.range = start + relative.start..start + relative.end;
            self.focused = Some(focused);
            kept = true;
        }
        if !kept {
            self.presenters.clear();
        }
        if let Some((anchor, head)) = selected_blocks
            && let (Some(anchor), Some(head)) = (
                self.units.iter().position(|unit| unit.id == anchor),
                self.units.iter().position(|unit| unit.id == head),
            )
        {
            self.selection = Some(BlockSelection { anchor, head });
        }
        if !kept
            && let (Some((selected, focus)), Some(window)) = (restore, window)
            && focus.is_focused(window)
        {
            self.sync_presenters(window, cx);
            self.focus_at(selected.end, None, window, cx);
            if self.focused.as_ref().is_some_and(|focused| focused.empty_attrs.is_none()) {
                self.inherit_empty_style(inherited, cx);
            }
            if let Some(focused) = &self.focused
                && selected.start >= focused.range.start
                && selected.end <= focused.range.end
            {
                focused.textarea.update(cx, |state, cx| {
                    state.set_selected_range(
                        selected.start - focused.range.start..selected.end - focused.range.start,
                        cx,
                    )
                });
            }
        }
        self.base = saved.text.clone();
        self.stamp = saved.stamp;
        self.io.writing = false;
        self.dirty = !proposal.clean;
        self.update_local_link_names();
        if !self.has_source_conflict() {
            self.set_banner(Some(Banner::Merged), cx);
        }
        if proposal.clean {
            self.save_task = None;
            self.save_state = SaveState::Saved(Instant::now());
            cx.emit(EditorEvent::Saved(operation.clone()));
        } else {
            self.save_state = SaveState::Dirty;
            self.schedule_save(cx);
        }
        cx.emit(EditorEvent::Changed);
        cx.notify();
        self.check_external(cx);
    }
}

fn map_position(mut position: usize, edits: &[Edit]) -> usize {
    for edit in edits {
        if position >= edit.range.end {
            position = position.saturating_add_signed(edit.delta());
        } else if position >= edit.range.start {
            position = edit.range.start + edit.text.len();
        }
    }
    position
}
