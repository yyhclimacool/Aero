//! 标题跳转（`ui_design.md` 9 / 14）：`⌘⇧O` 列出当前笔记的标题，子序列模糊匹配，⏎ 定位。

use gpui_kit::base::input::{InputEvent, InputState};
use gpui_kit::component::input::Input;

use super::*;
use crate::actions::{
    CloseHeadingJump, ConfirmHeadingJump, HeadingJumpNext, HeadingJumpPrev, OpenHeadingJump,
};

pub(super) struct HeadingJump {
    input: Entity<InputState>,
    _subscription: Subscription,
    /// `(级别, 文本, 块 id)`，文档顺序
    headings: Vec<(u8, String, BlockId)>,
    /// 过滤后的标题下标
    matches: Vec<usize>,
    selected: usize,
}

impl Editor {
    /// `⌘⇧O`：弹出标题列表，焦点交给查询框。
    pub fn open_heading_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let headings = self.headings();
        let matches = (0..headings.len()).collect();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("跳转到标题"));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_heading_jump(cx);
                cx.notify();
            }
        });
        self.heading_jump = Some(HeadingJump {
            input: input.clone(),
            _subscription: subscription,
            headings,
            matches,
            selected: 0,
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// 查询框里的字（`set_value` 不发 `Change`，所以这里自己过滤）。
    #[cfg(test)]
    pub fn set_heading_jump_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.heading_jump.as_ref() else { return };
        let input = menu.input.clone();
        input.update(cx, |state, cx| state.set_value(query, window, cx));
        self.filter_heading_jump(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub fn heading_jump_rows(&self) -> Vec<String> {
        self.heading_jump
            .as_ref()
            .map(|menu| menu.matches.iter().map(|&i| menu.headings[i].1.clone()).collect())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn heading_jump_open(&self) -> bool {
        self.heading_jump.is_some()
    }

    fn filter_heading_jump(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.heading_jump.as_mut() else { return };
        let query = menu.input.read(cx).value().to_string();
        if query.trim().is_empty() {
            menu.matches = (0..menu.headings.len()).collect();
        } else {
            let mut scored: Vec<(i32, usize)> = menu
                .headings
                .iter()
                .enumerate()
                .filter_map(|(i, (_, text, _))| {
                    crate::quick_open::fuzzy_score(&query, text).map(|score| (score, i))
                })
                .collect();
            // 分数高的在前，同分保持文档顺序
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            menu.matches = scored.into_iter().map(|(_, i)| i).collect();
        }
        menu.selected = 0;
    }

    /// ⏎：定位到选中的标题并收起；没有匹配时什么都不动。
    pub fn confirm_heading_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.heading_jump.as_ref() else { return };
        let Some(&index) = menu.matches.get(menu.selected) else { return };
        let id = menu.headings[index].2;
        self.heading_jump = None;
        self.reveal_block_id(id, cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// ↑ / ↓：在过滤后的标题里上下移动，到头绕回。
    fn move_heading_jump(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(menu) = self.heading_jump.as_mut()
            && !menu.matches.is_empty()
        {
            menu.selected = (menu.selected as isize + delta).rem_euclid(menu.matches.len() as isize) as usize;
        }
        cx.notify();
    }

    /// Esc：收起浮层，焦点还给编辑器。
    pub fn close_heading_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.heading_jump.take().is_none() {
            return;
        }
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub(super) fn on_open_heading_jump(
        &mut self,
        _: &OpenHeadingJump,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_heading_jump(window, cx);
    }

    pub(super) fn render_heading_jump(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.heading_jump.as_ref()?;
        let theme = cx.theme().clone();
        let rows = menu.matches.iter().take(80).enumerate().map(|(row, &index)| {
            let (level, text, _) = &menu.headings[index];
            div()
                .id(("heading-jump-row", row))
                .debug_selector(move || format!("heading-jump-row-{row}"))
                .w_full()
                .py_1()
                .pr_2()
                .pl(px(8. + (f32::from(*level) - 1.) * 14.))
                .text_sm()
                .rounded(px(4.))
                .when(row == menu.selected, |el| el.bg(theme.list_active))
                .hover(|el| el.bg(theme.list_hover))
                .child(text.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        if let Some(menu) = this.heading_jump.as_mut() {
                            menu.selected = row;
                        }
                        this.confirm_heading_jump(window, cx);
                    }),
                )
        });
        Some(
            deferred(
                anchored().position(point(px(260.), px(100.))).snap_to_window_with_margin(px(8.)).child(
                    v_flex()
                        .id("heading-jump")
                        .debug_selector(|| "heading-jump".into())
                        .key_context("HeadingJump")
                        .occlude()
                        .w(px(420.))
                        .p_2()
                        .gap_2()
                        .bg(theme.popover)
                        .text_color(theme.popover_foreground)
                        .border_1()
                        .border_color(theme.border)
                        .rounded(px(8.))
                        .shadow_lg()
                        .on_action(
                            cx.listener(|this, _: &HeadingJumpPrev, _, cx| this.move_heading_jump(-1, cx)),
                        )
                        .on_action(
                            cx.listener(|this, _: &HeadingJumpNext, _, cx| this.move_heading_jump(1, cx)),
                        )
                        .on_action(cx.listener(|this, _: &ConfirmHeadingJump, window, cx| {
                            this.confirm_heading_jump(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &CloseHeadingJump, window, cx| {
                            this.close_heading_jump(window, cx);
                        }))
                        .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                            this.close_heading_jump(window, cx);
                        }))
                        .child(Input::new(&menu.input))
                        .when(menu.headings.is_empty(), |el| {
                            el.child(
                                div().text_sm().text_color(theme.muted_foreground).child("这篇笔记没有标题"),
                            )
                        })
                        .when(!menu.headings.is_empty() && menu.matches.is_empty(), |el| {
                            el.child(
                                div().text_sm().text_color(theme.muted_foreground).child("没有匹配的标题"),
                            )
                        })
                        .child(
                            v_flex()
                                .id("heading-jump-rows")
                                .max_h(px(320.))
                                .overflow_y_scroll()
                                .children(rows),
                        ),
                ),
            )
            .into_any_element(),
        )
    }
}
