//! 文档内查找与替换（`ui_design.md` 5.8）。
//!
//! 匹配基于源码文本（所以 `[[` 这类语法也搜得到），忽略大小写。命中按源码字节区间记，
//! 跳转时定位到所在编辑单位；可见文字按源区间高亮，当前命中加深，隐藏语法仍可按块定位。

use std::collections::HashSet;
use std::ops::Range;

use aero_core::{BlockId, Edit};
use gpui_kit::base::input::{InputEvent, InputState};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};

use super::*;
use crate::actions::{CloseFind, FindNext, FindPrev, OpenFind, OpenFindReplace};

/// 源码里所有匹配区间（字节区间），忽略大小写；查询为空时没有匹配。
pub(super) fn matches(source: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    // 逐字符小写化并记下每个小写字节对应的源码偏移：小写化会改变长度（İ → i̇），
    // 不能直接拿小写串的下标当源码下标。
    let mut lower = String::with_capacity(source.len());
    let mut offsets = Vec::with_capacity(source.len() + 1);
    let mut ends = Vec::with_capacity(source.len());
    for (at, ch) in source.char_indices() {
        for folded in ch.to_lowercase() {
            for _ in 0..folded.len_utf8() {
                offsets.push(at);
                ends.push(at + ch.len_utf8());
            }
            lower.push(folded);
        }
    }
    offsets.push(source.len());
    let needle = query.to_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle) {
        let at = from + found;
        let range = offsets[at]..ends[at + needle.len() - 1];
        if out.last() != Some(&range) {
            out.push(range);
        }
        from = at + needle.len().max(1);
    }
    out
}

impl Find {
    /// 这一块里有没有命中（块级高亮用）。
    pub(super) fn hits(&self, id: BlockId) -> bool {
        self.units.contains(&id)
    }
}

pub(super) struct Find {
    query: Entity<InputState>,
    replace: Entity<InputState>,
    show_replace: bool,
    matches: Vec<Range<usize>>,
    /// 当前命中；还没跳过时不选
    current: Option<usize>,
    /// 命中所在的编辑单位（块级高亮用）
    units: HashSet<BlockId>,
    _query: Subscription,
    _replace: Subscription,
}

impl Editor {
    pub(super) fn find_highlights(
        &self,
        range: &Range<usize>,
        cx: &App,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let Some(find) = &self.find else { return Vec::new() };
        let start = find.matches.partition_point(|found| found.end <= range.start);
        find.matches
            .iter()
            .enumerate()
            .skip(start)
            .take_while(|(_, found)| found.start < range.end)
            .filter_map(|(index, found)| {
                let clipped = found.start.max(range.start)..found.end.min(range.end);
                (clipped.start < clipped.end).then(|| {
                    (
                        clipped.start - range.start..clipped.end - range.start,
                        HighlightStyle {
                            background_color: Some(
                                cx.theme().warning.opacity(if find.current == Some(index) {
                                    0.55
                                } else {
                                    0.25
                                }),
                            ),
                            ..Default::default()
                        },
                    )
                })
            })
            .collect()
    }

    /// ⌘F：编辑区顶部弹出查找条，焦点交给查询框；`replace` 为真时带上替换行。
    pub fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = self.find.as_mut() {
            find.show_replace |= replace;
            let query = find.query.clone();
            query.update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
            return;
        }
        let query = cx.new(|cx| InputState::new(window, cx));
        let replace_input = cx.new(|cx| InputState::new(window, cx));
        let query_subscription = cx.subscribe_in(&query, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh_find(cx);
                cx.notify();
            }
        });
        let replace_subscription = cx.subscribe_in(&replace_input, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        query.update(cx, |state, cx| state.focus(window, cx));
        self.find = Some(Find {
            query,
            replace: replace_input,
            show_replace: replace,
            matches: Vec::new(),
            current: None,
            units: HashSet::new(),
            _query: query_subscription,
            _replace: replace_subscription,
        });
        cx.notify();
    }

    /// 收起查找条，焦点还给编辑器。
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_none() {
            return;
        }
        self.refresh_markup(cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// 查询框里的字（`set_value` 不发 `Change`，所以这里自己刷新）。
    #[cfg(test)]
    pub fn set_find_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_ref() else { return };
        let input = find.query.clone();
        input.update(cx, |state, cx| state.set_value(query, window, cx));
        self.refresh_find(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub fn set_replace_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_ref() else { return };
        let input = find.replace.clone();
        input.update(cx, |state, cx| state.set_value(text, window, cx));
        cx.notify();
    }

    /// 命中条数。
    #[cfg(test)]
    pub fn find_count(&self) -> usize {
        self.find.as_ref().map_or(0, |find| find.matches.len())
    }

    /// ⏎：下一条，到头绕回；还没选过时从第一条开始。
    pub fn find_next(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_mut() else { return };
        if find.matches.is_empty() {
            return;
        }
        find.current = Some(match find.current {
            Some(at) => (at + 1) % find.matches.len(),
            None => 0,
        });
        self.find_reveal(cx);
    }

    /// ⇧⏎：上一条，到头绕回；还没选过时从最后一条开始。
    pub fn find_prev(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_mut() else { return };
        if find.matches.is_empty() {
            return;
        }
        find.current = Some(match find.current {
            Some(at) => (at + find.matches.len() - 1) % find.matches.len(),
            None => find.matches.len() - 1,
        });
        self.find_reveal(cx);
    }

    /// 替换当前命中（还没选过时替换第一条）。
    pub fn replace_current(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_ref() else { return };
        let Some(range) = find.matches.get(find.current.unwrap_or(0)).cloned() else { return };
        let text = find.replace.read(cx).value().to_string();
        self.find_apply(vec![Edit::replace(range, text)], cx);
    }

    /// 替换全部命中（一个撤销组）。
    pub fn replace_all(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_ref() else { return };
        let text = find.replace.read(cx).value().to_string();
        // 从后往前替换：前面的偏移不受后面替换的影响
        let edits = find
            .matches
            .iter()
            .rev()
            .map(|range| Edit::replace(range.clone(), text.clone()))
            .collect::<Vec<_>>();
        self.find_apply(edits, cx);
    }

    fn find_apply(&mut self, edits: Vec<Edit>, cx: &mut Context<Self>) {
        if edits.is_empty() {
            return;
        }
        self.ensure_current_parse();
        if let Err(err) = self.doc.edit_group(edits) {
            log::error!("find replace rejected: {err}");
            return;
        }
        // 源码改了：正在编辑的控件区间已失效
        self.focused = None;
        self.after_doc_change(cx);
    }

    /// 按查询框里的字重算命中（查询变了、文档变了都走这里）。
    pub(super) fn refresh_find(&mut self, cx: &mut Context<Self>) {
        let Some(query) = self.find.as_ref().map(|find| find.query.read(cx).value().to_string()) else {
            return;
        };
        let source = self.doc.to_string();
        let found = matches(&source, &query);
        let units = found.iter().filter_map(|range| self.find_unit(range.start)).collect();
        let Some(find) = self.find.as_mut() else { return };
        find.matches = found;
        find.units = units;
        find.current = find.current.filter(|&at| at < find.matches.len());
        self.refresh_markup(cx);
    }

    /// 源码偏移所在的编辑单位：优先包含它的单位，其次是它前面最近的一个（块间空行里的命中）。
    fn find_unit(&self, at: usize) -> Option<BlockId> {
        self.units
            .iter()
            .find(|unit| unit.range.start <= at && at < unit.range.end)
            .or_else(|| self.units.iter().rev().find(|unit| unit.range.start <= at))
            .or_else(|| self.units.first())
            .map(|unit| unit.id)
    }

    /// 定位到当前命中所在的块。
    fn find_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(range) =
            self.find.as_ref().and_then(|find| find.current.and_then(|at| find.matches.get(at)).cloned())
        else {
            return;
        };
        if let Some(id) = self.find_unit(range.start) {
            self.reveal_block(id, cx);
        }
        self.refresh_markup(cx);
    }

    pub(super) fn on_open_find(&mut self, _: &OpenFind, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(false, window, cx);
    }

    pub(super) fn on_open_find_replace(
        &mut self,
        _: &OpenFindReplace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_find(true, window, cx);
    }

    pub(super) fn on_close_find(&mut self, _: &CloseFind, window: &mut Window, cx: &mut Context<Self>) {
        self.close_find(window, cx);
    }

    pub(super) fn on_find_next(&mut self, _: &FindNext, _: &mut Window, cx: &mut Context<Self>) {
        self.find_next(cx);
    }

    pub(super) fn on_find_prev(&mut self, _: &FindPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.find_prev(cx);
    }

    pub(super) fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let theme = cx.theme();
        let count = find.matches.len();
        let label = match (count, find.current) {
            (0, _) => "无匹配".to_owned(),
            (_, Some(at)) => format!("{}/{}", at + 1, count),
            (_, None) => format!("{count} 处"),
        };
        let icon = |name: gpui_kit::assets::IconName| {
            Icon::new(name).size(px(14.)).text_color(theme.muted_foreground)
        };
        Some(
            v_flex()
                .id("find-bar")
                .debug_selector(|| "find-bar".into())
                .key_context("FindBar")
                // 查找条在正文滚动容器之外：焦点在它里面时，动作到不了编辑器本体那一条链
                .on_action(cx.listener(Self::on_open_find))
                .on_action(cx.listener(Self::on_open_find_replace))
                .on_action(cx.listener(Self::on_close_find))
                .on_action(cx.listener(Self::on_find_next))
                .on_action(cx.listener(Self::on_find_prev))
                .flex_none()
                .w_full()
                .gap_1()
                .px_3()
                .py_2()
                .bg(theme.popover)
                .border_b_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(icon(gpui_kit::assets::IconName::Search))
                        .child(div().flex_1().min_w_0().child(Input::new(&find.query).xsmall()))
                        .child(div().flex_none().text_xs().text_color(theme.muted_foreground).child(label))
                        .child(
                            div().id("find-prev").debug_selector(|| "find-prev".into()).child(
                                Button::new("find-prev-button")
                                    .ghost()
                                    .xsmall()
                                    .icon(gpui_kit::assets::IconName::ChevronUp)
                                    .on_click(cx.listener(|this, _, _, cx| this.find_prev(cx))),
                            ),
                        )
                        .child(
                            div().id("find-next").debug_selector(|| "find-next".into()).child(
                                Button::new("find-next-button")
                                    .ghost()
                                    .xsmall()
                                    .icon(gpui_kit::assets::IconName::ChevronDown)
                                    .on_click(cx.listener(|this, _, _, cx| this.find_next(cx))),
                            ),
                        )
                        .child(
                            div().id("find-close").debug_selector(|| "find-close".into()).child(
                                Button::new("find-close-button")
                                    .ghost()
                                    .xsmall()
                                    .icon(gpui_kit::assets::IconName::Close)
                                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                            ),
                        ),
                )
                .when(find.show_replace, |el| {
                    el.child(
                        h_flex()
                            .id("find-replace")
                            .debug_selector(|| "find-replace".into())
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(icon(gpui_kit::assets::IconName::Replace))
                            .child(
                                div()
                                    .id("find-replace-input")
                                    .debug_selector(|| "find-replace-input".into())
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&find.replace).xsmall()),
                            )
                            .child(
                                div()
                                    .id("find-replace-one")
                                    .debug_selector(|| "find-replace-one".into())
                                    .child(
                                        Button::new("find-replace-one-button")
                                            .ghost()
                                            .xsmall()
                                            .label("替换")
                                            .on_click(cx.listener(|this, _, _, cx| this.replace_current(cx))),
                                    ),
                            )
                            .child(
                                div()
                                    .id("find-replace-all")
                                    .debug_selector(|| "find-replace-all".into())
                                    .child(
                                        Button::new("find-replace-all-button")
                                            .ghost()
                                            .xsmall()
                                            .label("全部替换")
                                            .on_click(cx.listener(|this, _, _, cx| this.replace_all(cx))),
                                    ),
                            ),
                    )
                })
                .into_any_element(),
        )
    }
}
