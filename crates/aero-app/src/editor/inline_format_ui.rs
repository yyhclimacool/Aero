use super::*;

impl Editor {
    pub(super) fn on_format_inline(
        &mut self,
        action: &FormatInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (self.text_selection.is_none() && !self.editing_with_keyboard(window, cx))
            || !self.format_inline(action.0, window, cx)
        {
            cx.propagate();
        }
    }

    /// 给选中的文字加 / 去一种行内格式。返回是否由编辑器处理（否则这次按键交还给文本控件）。
    pub(super) fn format_inline(
        &mut self,
        format: aero_core::inline_format::Format,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(selection) = self.text_selection {
            if self.io.suspended || self.input_composing(window, cx) {
                return true;
            }
            self.ensure_current_parse();
            let range = selection.range();
            let source = self.doc.to_string();
            let mut edits = Vec::new();
            for (key, body) in self.units.iter().flat_map(|unit| unit.selection_parts(&self.doc)) {
                if self
                    .doc
                    .blocks()
                    .find(key.content_id())
                    .is_some_and(|block| matches!(block.kind, BlockKind::CodeFence { .. }))
                {
                    continue;
                }
                let start = range.start.max(body.start);
                let end = range.end.min(body.end);
                if start >= end {
                    continue;
                }
                if let Some(plan) = aero_core::inline_format::plan(&source, start..end, format) {
                    edits.push(plan.edit);
                }
            }
            edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
            let mut anchor = selection.anchor;
            let mut head = selection.head;
            for edit in &edits {
                let shift = |at: usize| {
                    if at >= edit.range.end {
                        at.saturating_add_signed(edit.delta())
                    } else if at > edit.range.start {
                        edit.range.start + edit.text.len()
                    } else {
                        at
                    }
                };
                anchor = shift(anchor);
                head = shift(head);
            }
            if edits.is_empty() || self.doc.edit_group(edits).is_err() {
                return true;
            }
            self.last_edit_at = None;
            self.after_doc_change(cx);
            self.select_text_range(anchor, head, window, cx);
            self.refresh_toolbar(cx);
            return true;
        }
        if self.focused.is_none() {
            return false;
        }
        let f = self.focused.as_ref().expect("已确认在编辑态");
        let selected = f.textarea.read(cx).selected_range();
        let selected = f.range.start + selected.start..f.range.start + selected.end;
        let Some(plan) = aero_core::inline_format::plan(&self.doc.to_string(), selected, format) else {
            return true;
        };
        self.slash = None;
        self.wiki = None;
        self.tag_menu = None;
        self.last_edit_at = None;
        self.structural_edit(plan.edit, plan.selection.end, window, cx);
        if let Some(f) = &self.focused
            && plan.selection.start >= f.range.start
            && plan.selection.end <= f.range.end
        {
            let selected = plan.selection.start - f.range.start..plan.selection.end - f.range.start;
            f.textarea.update(cx, |ta, cx| ta.set_selected_range(selected, cx));
        }
        if self.toolbar.is_some() {
            self.refresh_toolbar(cx);
        }
        cx.notify();
        true
    }
}
