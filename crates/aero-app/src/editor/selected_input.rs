//! Route the first input in block selection to its actual text editor.

use super::*;

const SELECT_ALL_WINDOW: Duration = Duration::from_millis(800);

#[derive(Clone, Copy)]
pub(super) enum SelectAllProgress {
    Block { id: BlockId, at: Instant },
    Document { at: Instant },
}

impl SelectAllProgress {
    fn at(self) -> Instant {
        match self {
            Self::Block { at, .. } | Self::Document { at } => at,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct TextSelection {
    pub anchor: usize,
    pub head: usize,
}

impl TextSelection {
    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

impl Editor {
    pub(super) fn on_select_all(
        &mut self,
        _: &gpui_kit::base::input::SelectAll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editing =
            self.focused.as_ref().is_some_and(|focused| focused.textarea.focus_handle(cx).is_focused(window));
        if (!editing && !self.focus_handle.is_focused(window)) || self.input_composing(window, cx) {
            cx.propagate();
            return;
        }

        let now = Instant::now();
        if let Some(progress) =
            self.select_all_progress.filter(|progress| now.duration_since(progress.at()) <= SELECT_ALL_WINDOW)
        {
            match progress {
                SelectAllProgress::Block { id, .. }
                    if self.selection.is_some_and(|selection| {
                        selection.anchor == selection.head
                            && self.units.get(selection.head).is_some_and(|unit| unit.id == id)
                    }) =>
                {
                    let last = self.units.len() - 1;
                    self.select_blocks(0, last, window, cx);
                    self.select_all_progress = Some(SelectAllProgress::Document { at: now });
                    cx.stop_propagation();
                    return;
                }
                SelectAllProgress::Document { .. }
                    if self.selection.is_some_and(|selection| {
                        selection.first() == 0 && selection.last() + 1 == self.units.len()
                    }) =>
                {
                    self.select_all_progress = Some(SelectAllProgress::Document { at: now });
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        let current = self
            .focused
            .as_ref()
            .and_then(|focused| focused.id)
            .and_then(|id| self.unit_index(id))
            .or_else(|| self.focused_unit())
            .or_else(|| self.selection.map(|selection| selection.head))
            .or_else(|| {
                self.text_selection.and_then(|selection| {
                    self.units.iter().position(|unit| {
                        unit.range.start <= selection.head && selection.head <= unit.range.end
                    })
                })
            });
        let Some(current) = current else {
            self.select_all_progress = None;
            cx.propagate();
            return;
        };
        let id = self.units[current].id;
        self.select_blocks(current, current, window, cx);
        self.select_all_progress = Some(SelectAllProgress::Block { id, at: now });
        cx.stop_propagation();
    }

    pub(super) fn text_position_at(&self, position: Point<Pixels>, cx: &App) -> Option<usize> {
        let id = self.unit_under_pointer(position)?;
        let unit = &self.units[self.unit_index(id)?];
        let parts = unit.selection_parts(&self.doc);
        let presenter = parts
            .iter()
            .filter_map(|(key, range)| self.presenters.get(key).filter(|p| p.range == *range))
            .min_by(|a, b| {
                let distance = |p: &presenter::Presenter| {
                    let bounds = p.textarea.read(cx).input_bounds();
                    f32::from((position.x - position.x.clamp(bounds.left(), bounds.right())).abs())
                        + f32::from((position.y - position.y.clamp(bounds.top(), bounds.bottom())).abs())
                };
                distance(a).total_cmp(&distance(b))
            })?;
        let input = presenter.textarea.read(cx);
        let bounds = input.input_bounds();
        let point = point(
            position.x.clamp(bounds.left(), bounds.right()),
            position.y.clamp(bounds.top(), bounds.bottom()),
        );
        input.offset_for_point(point).map(|offset| presenter.range.start + offset)
    }

    pub(super) fn clear_text_selection(&mut self, cx: &mut Context<Self>) {
        if self.text_selection.take().is_none() {
            return;
        }
        for presenter in self.presenters.values() {
            presenter.textarea.update(cx, |input, cx| {
                input.set_selection_focus(None, cx);
                input.set_selected_range(0..0, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn sync_text_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.text_selection else { return };
        let range = selection.range();
        let focus = self.focus_handle.clone();
        for presenter in self.presenters.values() {
            let start = range.start.max(presenter.range.start);
            let end = range.end.min(presenter.range.end);
            presenter.textarea.update(cx, |input, cx| {
                if start < end {
                    input.set_selected_range_with_direction(
                        start - presenter.range.start..end - presenter.range.start,
                        selection.head < selection.anchor,
                        cx,
                    );
                    input.set_selection_focus(Some(focus.clone()), cx);
                } else {
                    input.set_selected_range(0..0, cx);
                    input.set_selection_focus(None, cx);
                }
            });
        }
    }

    pub(super) fn extend_text_selection(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (anchor, head) = if let Some(selection) = self.text_selection {
            (selection.anchor, selection.head)
        } else {
            let Some(focused) = &self.focused else { return false };
            if self.presenter_for(focused.id, &focused.range).is_none() {
                return false;
            }
            let input = focused.textarea.read(cx);
            let range = input.selected_range();
            let anchor = if input.is_selection_reversed() { range.end } else { range.start };
            (focused.range.start + anchor, focused.range.start + input.cursor())
        };
        let Some(index) =
            self.units.iter().position(|unit| unit.range.start <= head && head <= unit.range.end)
        else {
            return false;
        };
        let Some((key, range)) = self.units[index]
            .selection_parts(&self.doc)
            .into_iter()
            .find(|(_, range)| range.start <= head && head <= range.end)
        else {
            return false;
        };
        let Some(presenter) = self.presenters.get(&key) else { return false };
        if presenter.range != range {
            return false;
        }
        let input = presenter.textarea.clone();
        let bounds = input.read(cx).input_bounds();
        let local = head - presenter.range.start;
        let utf16 = input.read(cx).value()[..local].encode_utf16().count();
        let Some(caret) =
            input.update(cx, |input, cx| input.bounds_for_range(utf16..utf16, bounds, window, cx))
        else {
            return false;
        };
        let y = if delta < 0 {
            caret.top() - caret.size.height / 2.
        } else {
            caret.bottom() + caret.size.height / 2.
        };
        let within = y >= bounds.top() && y < bounds.bottom();
        if within && self.text_selection.is_none() {
            cx.propagate();
            return true;
        }
        let target = if within {
            Some(presenter)
        } else {
            let adjacent = index.checked_add_signed(delta).filter(|index| *index < self.units.len());
            self.units[index]
                .selection_parts(&self.doc)
                .into_iter()
                .chain(adjacent.into_iter().flat_map(|index| self.units[index].selection_parts(&self.doc)))
                .filter_map(|(candidate, range)| {
                    self.presenters.get(&candidate).filter(|p| candidate != key && p.range == range)
                })
                .filter(|p| {
                    let b = p.textarea.read(cx).input_bounds();
                    if delta < 0 { b.top() < bounds.top() - px(1.) } else { b.top() > bounds.top() + px(1.) }
                })
                .min_by(|a, b| {
                    let distance = |p: &presenter::Presenter| {
                        let b = p.textarea.read(cx).input_bounds();
                        f32::from((b.top() - bounds.top()).abs()) * 10000.
                            + f32::from((caret.left() - caret.left().clamp(b.left(), b.right())).abs())
                    };
                    distance(a).total_cmp(&distance(b))
                })
        };
        let Some(target) = target else {
            return self.text_selection.is_some()
                || index.checked_add_signed(delta).is_none_or(|index| index >= self.units.len());
        };
        let target_bounds = target.textarea.read(cx).input_bounds();
        let y = if within {
            y
        } else if delta < 0 {
            target_bounds.bottom() - caret.size.height / 2.
        } else {
            target_bounds.top() + caret.size.height / 2.
        };
        let position = point(caret.left().clamp(target_bounds.left(), target_bounds.right()), y);
        let Some(end) =
            target.textarea.read(cx).offset_for_point(position).map(|offset| target.range.start + offset)
        else {
            return false;
        };
        self.select_text_range(anchor, end, window, cx);
        true
    }

    pub(super) fn select_text_range(
        &mut self,
        anchor: usize,
        head: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = self
            .presenters
            .iter()
            .find(|(_, p)| {
                p.range.start <= anchor
                    && anchor <= p.range.end
                    && p.range.start <= head
                    && head <= p.range.end
            })
            .map(|(key, p)| (*key, p.range.start));
        if let Some((key, start)) = owner {
            self.clear_text_selection(cx);
            let p = self.presenters.get(&key).expect("selection presenter");
            let (range, newline) = (p.range.clone(), p.enter_newline);
            self.focus_range(range, Some(key.id), newline, head - start, window, cx);
            if let Some(focused) = &self.focused {
                let start = focused.range.start;
                focused.textarea.update(cx, |input, cx| {
                    input.set_selected_range_with_direction(
                        anchor.min(head) - start..anchor.max(head) - start,
                        head < anchor,
                        cx,
                    )
                });
            }
            return;
        }
        self.exit_edit(cx);
        self.selection = None;
        self.selected_node = None;
        self.selected_image = None;
        self.text_selection = Some(TextSelection { anchor, head });
        self.sync_text_selection(cx);
        self.focus_handle.focus(window, cx);
    }

    pub(super) fn copy_selected_text(&self, cx: &mut Context<Self>) -> bool {
        let Some(selection) = self.text_selection else { return false };
        let range = selection.range();
        let mut previous = None;
        let mut copied = String::new();
        for (key, body) in self.units.iter().flat_map(|unit| unit.selection_parts(&self.doc)) {
            let selected = (|| {
                let start = range.start.max(body.start);
                let end = range.end.min(body.end);
                if start >= end {
                    return None;
                }
                let prose = self
                    .doc
                    .blocks()
                    .find(key.content_id())
                    .is_none_or(|block| !matches!(block.kind, BlockKind::CodeFence { .. }));
                if !prose
                    || key.part == presenter::Part::CalloutBody
                    || matches!(key.part, presenter::Part::Nested(..))
                {
                    let mut selected = self.doc.slice(start..end).to_string();
                    let source = self.doc.slice(body.clone()).to_string();
                    let mut prefix = aero_core::containers::continuation(&self.doc, key.content_id());
                    if key.part == presenter::Part::CalloutBody {
                        prefix.push_str("> ");
                    }
                    for hidden in aero_core::containers::prefix_ranges(&source, &prefix).into_iter().rev() {
                        let from = (body.start + hidden.start).max(start);
                        let to = (body.start + hidden.end).min(end);
                        if from < to {
                            selected.replace_range(from - start..to - start, "");
                        }
                    }
                    return Some(selected);
                }
                let source = self.doc.slice(body.clone()).to_string();
                let (left, _) =
                    aero_core::inline_format::split_preserving_whitespace(&source, end - body.start);
                let (_, selected) = aero_core::inline_format::split_preserving_whitespace(
                    &left,
                    (start - body.start).min(left.len()),
                );
                Some(selected)
            })();
            let Some(selected) = selected else { continue };
            if let Some(prev) = previous {
                let separator = match (prev, key) {
                    (
                        presenter::Key { id, part: presenter::Part::Cell(row, _) },
                        presenter::Key { id: next, part: presenter::Part::Cell(next_row, _) },
                    ) if id == next => {
                        if row == next_row {
                            "\t"
                        } else {
                            "\n"
                        }
                    }
                    (presenter::Key { id, .. }, presenter::Key { id: next, .. }) if id == next => "\n",
                    _ => "\n\n",
                };
                copied.push_str(separator);
            }
            copied.push_str(&selected);
            previous = Some(key);
        }
        cx.write_to_clipboard(ClipboardItem::new_string(copied));
        true
    }

    pub(super) fn replace_selected_text(
        &mut self,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(selection) = self.text_selection else { return false };
        if self.io.suspended || self.input_composing(window, cx) {
            return true;
        }
        self.ensure_current_parse();
        let paragraph_break = replacement == "\n"
            && self
                .units
                .iter()
                .find(|unit| {
                    unit.range.start <= selection.range().start && selection.range().start <= unit.range.end
                })
                .is_some_and(Unit::is_text);
        let Some(mut plan) = ops::replace_text_range(
            &self.doc,
            &self.units,
            selection.range(),
            if paragraph_break { "" } else { replacement },
        ) else {
            return true;
        };
        if paragraph_break {
            let mut next = self.doc.clone();
            if next.edit(plan.edit).is_err() {
                return true;
            }
            next.reparse();
            let units = units::units(&next);
            let index = units::unit_at(&units, plan.focus_offset);
            let unit = index.map(|index| &units[index]);
            let range = unit.map_or(plan.focus_offset..plan.focus_offset, |unit| unit.range.clone());
            let split = ops::split(&next, unit, &range, plan.focus_offset.saturating_sub(range.start));
            if next.edit(split.edit).is_err() {
                return true;
            }
            let Some(edit) = text_ops::minimal_edit(0, &self.doc.to_string(), &next.to_string()) else {
                return true;
            };
            plan = Plan { edit, focus_offset: split.focus_offset };
        }
        self.clear_text_selection(cx);
        self.last_edit_at = None;
        self.structural_edit(plan.edit, plan.focus_offset, window, cx);
        true
    }

    pub(super) fn selected_edit_unit(&self, cx: &App) -> Option<usize> {
        let editable = |unit: &units::Unit| {
            !matches!(unit.kind, BlockKind::ThematicBreak | BlockKind::MathBlock)
                && !self.keeps_rendered_image(unit.id, cx)
                && !self.unit_is_pdf_embed(unit.id)
                && !(self.hides_markers(cx)
                    && !self.block_shows_source(unit.id)
                    && preview::is_note_embed(self.doc.slice(unit.range.clone()).to_string().trim()))
        };
        if let Some(id) = self.selected_node {
            let range = self.doc.range_of(self.doc.blocks().find(id)?);
            let from = self.units.partition_point(|unit| unit.range.start < range.start);
            self.units[from..]
                .iter()
                .take_while(|unit| unit.range.start <= range.end)
                .position(|unit| {
                    (unit.id == id
                        || aero_core::containers::ancestors(&self.doc, unit.id).iter().any(|b| b.id == id))
                        && editable(unit)
                })
                .map(|index| from + index)
        } else {
            let index = self.selection?.head;
            self.units.get(index).filter(|unit| editable(unit)).map(|_| index)
        }
    }

    pub(super) fn selected_input(&self, cx: &Context<Self>) -> impl IntoElement {
        let editor = cx.entity();
        let focus = self.focus_handle.clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, editor), cx);
            },
        )
        .absolute()
        .top_0()
        .left_0()
    }

    fn begin_selected_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TextareaState>> {
        if self.io.suspended || self.block_menu.is_some() || self.color_menu.is_some() {
            return None;
        }
        if self.focused.is_none() {
            self.ensure_current_parse();
            if let Some(selection) = self.text_selection {
                let range = selection.range();
                let ix = self
                    .units
                    .iter()
                    .position(|unit| unit.range.start <= range.start && range.start <= unit.range.end)?;
                let start = self.units[ix].range.start;
                self.focus_unit(ix, range.start - start, window, cx);
                if let Some(focused) = &self.focused {
                    let start = focused.range.start;
                    let end = focused.range.end;
                    focused.textarea.update(cx, |input, cx| {
                        input.set_selected_range(range.start - start..end - start, cx)
                    });
                }
                self.text_selection = Some(selection);
                self.sync_text_selection(cx);
            } else {
                let ix = self.selected_edit_unit(cx)?;
                self.focus_unit(ix, self.units[ix].range.len(), window, cx);
            }
        }
        self.focused.as_ref().map(|f| f.textarea.clone())
    }
}

impl EntityInputHandler for Editor {
    fn accepts_text_input(&self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        !self.io.suspended
            && self.block_menu.is_none()
            && self.color_menu.is_none()
            && (self.focused.is_some()
                || self.text_selection.is_some()
                || self.selected_edit_unit(cx).is_some())
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.focused.is_none()
            && let Some(selection) = self.text_selection
        {
            let text: Vec<u16> = self.doc.slice(selection.range()).to_string().encode_utf16().collect();
            let mut start = range.start.min(text.len());
            let mut end = range.end.min(text.len()).max(start);
            if text.get(start).is_some_and(|value| (0xdc00..0xe000).contains(value)) {
                start = start.saturating_sub(1);
            }
            if text.get(end).is_some_and(|value| (0xdc00..0xe000).contains(value)) {
                end += 1;
            }
            *adjusted = Some(start..end);
            return String::from_utf16(&text[start..end]).ok();
        }
        let input = self.focused.as_ref()?.textarea.clone();
        input.update(cx, |ta, cx| ta.text_for_range(range, adjusted, window, cx))
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if let Some(input) = self.focused.as_ref().map(|f| f.textarea.clone()) {
            return input.update(cx, |ta, cx| ta.selected_text_range(ignore_disabled_input, window, cx));
        }
        if let Some(selection) = self.text_selection {
            let length = self.doc.slice(selection.range()).to_string().encode_utf16().count();
            return Some(UTF16Selection { range: 0..length, reversed: selection.head < selection.anchor });
        }
        self.selected_edit_unit(cx).map(|_| UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Range<usize>> {
        let input = self.focused.as_ref()?.textarea.clone();
        input.update(cx, |ta, cx| ta.marked_text_range(window, cx))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.focused.as_ref().map(|f| f.textarea.clone()) {
            input.update(cx, |ta, cx| ta.unmark_text(window, cx));
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_selection.is_some()
            && let Some(input) = self.focused.as_ref().map(|focused| focused.textarea.clone())
        {
            input.update(cx, |input, cx| input.replace_text_in_range(range, text, window, cx));
            return;
        }
        if self.replace_selected_text(text, window, cx) {
            return;
        }
        let range = self.focused.is_some().then_some(range).flatten();
        if (!text.is_empty() || self.focused.is_some())
            && let Some(input) = self.begin_selected_input(window, cx)
        {
            input.update(cx, |ta, cx| ta.replace_text_in_range(range, text, window, cx));
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.focused.is_some().then_some(range).flatten();
        if (!text.is_empty() || self.focused.is_some())
            && let Some(input) = self.begin_selected_input(window, cx)
        {
            input.update(cx, |ta, cx| ta.replace_and_mark_text_in_range(range, text, selection, window, cx));
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if let Some(input) = self.focused.as_ref().map(|f| f.textarea.clone()) {
            let bounds = input.read(cx).input_bounds();
            return input.update(cx, |ta, cx| ta.bounds_for_range(range, bounds, window, cx));
        }
        if let Some(selection) = self.text_selection {
            let at = selection.range().start;
            let presenter = self.presenters.values().find(|p| p.range.start <= at && at <= p.range.end)?;
            let input = presenter.textarea.clone();
            let local = self.doc.slice(presenter.range.start..at).to_string().encode_utf16().count();
            let bounds = input.read(cx).input_bounds();
            return input.update(cx, |input, cx| input.bounds_for_range(local..local, bounds, window, cx));
        }
        let id = self.units[self.selected_edit_unit(cx)?].id;
        Some(self.unit_bounds.iter().find(|(block, _)| *block == id).map_or(bounds, |(_, bounds)| *bounds))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let input = self.focused.as_ref()?.textarea.clone();
        input.update(cx, |ta, cx| ta.character_index_for_point(point, window, cx))
    }
}
