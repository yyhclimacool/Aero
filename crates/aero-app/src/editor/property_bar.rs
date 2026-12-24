//! 属性条（`ui_design.md` 5.1）：front matter 的顶层属性以 chips 列出，改值只动那一处。
//!
//! 只改能无损改写的形状：单行标量就地改，列表与映射只读（去源码里改）。
//! 改动走 `aero_core::front_matter`，注释、未知键与原样排版都留在原处。

use aero_core::front_matter::{Property, Value};
use gpui_kit::base::input::InputState;
use gpui_kit::component::input::Input;

use super::*;
use crate::actions::{CancelPropertyEdit, CommitPropertyEdit};

/// 属性条里正在改的那条属性。
pub(super) struct PropertyEdit {
    /// 正在改的键；`None` = 新增一条（键名在输入框里）
    key: Option<String>,
    key_input: Option<Entity<InputState>>,
    value_input: Entity<InputState>,
    error: Option<String>,
}

impl Editor {
    /// 点属性 chip / 「+ 属性」：展开编辑行，焦点交给输入框。列表与映射只读，点不出输入框。
    pub(super) fn start_property_edit(
        &mut self,
        key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = key.as_deref().and_then(|key| {
            aero_core::front_matter::properties(&self.doc).into_iter().find(|property| property.key == key)
        });
        let text = match current.as_ref().map(|property| &property.value) {
            Some(Value::Scalar { text, .. }) => text.clone(),
            None if key.is_none() => String::new(),
            _ => return,
        };
        self.exit_edit(cx);
        self.selection = None;
        self.selected_node = None;
        let key_input = key.is_none().then(|| cx.new(|cx| InputState::new(window, cx).placeholder("键名")));
        let value_input = cx.new(|cx| InputState::new(window, cx).placeholder("值"));
        value_input.update(cx, |state, cx| {
            state.set_value(text.clone(), window, cx);
            state.set_selected_range(0..text.len(), cx);
        });
        let target = key_input.clone().unwrap_or_else(|| value_input.clone());
        target.update(cx, |state, cx| state.focus(window, cx));
        self.property_edit = Some(PropertyEdit { key, key_input, value_input, error: None });
        cx.notify();
    }

    /// ⏎：把输入框里的键值写进 front matter，只动那一处；没改就只是收起。
    pub(super) fn commit_property_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.property_edit.as_ref() else { return };
        let existing = edit.key.clone();
        let key = existing.clone().unwrap_or_else(|| {
            edit.key_input.as_ref().map(|input| input.read(cx).value().trim().to_owned()).unwrap_or_default()
        });
        let value = edit.value_input.read(cx).value().trim().to_owned();
        if key.is_empty() {
            self.property_error("键名不能为空", cx);
            return;
        }
        self.ensure_current_parse();
        let unchanged = existing.is_some()
            && aero_core::front_matter::properties(&self.doc).iter().any(|property| {
                property.key == key && matches!(&property.value, Value::Scalar { text, .. } if *text == value)
            });
        if unchanged {
            self.cancel_property_edit(window, cx);
            return;
        }
        match aero_core::front_matter::set(&self.doc, &key, &value) {
            Ok(edits) => self.apply_property_edits(edits, window, cx),
            Err(message) => self.property_error(&message, cx),
        }
    }

    /// 「删除」：删掉正在改的这条记录（连同它的续行）。
    pub(super) fn remove_property(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.property_edit.as_ref().and_then(|edit| edit.key.clone()) else { return };
        self.ensure_current_parse();
        match aero_core::front_matter::remove(&self.doc, &key) {
            Ok(edits) => self.apply_property_edits(edits, window, cx),
            Err(message) => self.property_error(&message, cx),
        }
    }

    /// Esc：收起编辑行，不改文档。
    pub(super) fn cancel_property_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.property_edit.take().is_none() {
            return;
        }
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn apply_property_edits(&mut self, edits: Vec<Edit>, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.doc.edit_group(edits) {
            log::error!("property edit rejected: {err}");
            self.property_error("这条属性改不了", cx);
            return;
        }
        self.property_edit = None;
        self.after_doc_change(cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn property_error(&mut self, message: &str, cx: &mut Context<Self>) {
        if let Some(edit) = self.property_edit.as_mut() {
            edit.error = Some(message.to_owned());
        }
        cx.notify();
    }

    pub(super) fn on_commit_property_edit(
        &mut self,
        _: &CommitPropertyEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_property_edit(window, cx);
    }

    pub(super) fn on_cancel_property_edit(
        &mut self,
        _: &CancelPropertyEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_property_edit(window, cx);
    }

    /// 属性条画在正文滚动容器之外：焦点在它里面时，编辑器的动作链够不着。
    pub(super) fn render_properties(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has_front_matter =
            self.doc.blocks().roots.first().is_some_and(|block| block.kind == BlockKind::FrontMatter);
        if !has_front_matter && self.property_edit.is_none() {
            return None;
        }
        let chips: Vec<AnyElement> = aero_core::front_matter::properties(&self.doc)
            .iter()
            .flat_map(|property| self.property_chips(property, cx))
            .collect();
        let theme = cx.theme();
        Some(
            v_flex()
                .id("property-bar")
                .debug_selector(|| "property-bar".into())
                .key_context("PropertyBar")
                .on_action(cx.listener(Self::on_commit_property_edit))
                .on_action(cx.listener(Self::on_cancel_property_edit))
                .flex_none()
                .w_full()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.border)
                .child(h_flex().w_full().flex_wrap().gap_1().items_center().children(chips).child(
                    div().id("property-add").debug_selector(|| "property-add".into()).child(
                        Button::new("property-add-button").ghost().xsmall().label("+ 属性").on_click(
                            cx.listener(|this, _, window, cx| this.start_property_edit(None, window, cx)),
                        ),
                    ),
                ))
                .children(self.property_edit_row(cx))
                .into_any_element(),
        )
    }

    /// 一条属性的 chips：`tags` / `tag` 展开成可点的标签，其余是一条键值 chip。
    fn property_chips(&self, property: &Property, cx: &Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let text = match &property.value {
            Value::Scalar { text, .. } => text.clone(),
            Value::List(items) => items.join(", "),
            Value::Other => String::new(),
        };
        if matches!(property.key.as_str(), "tags" | "tag") {
            return aero_core::index::tags_from_text(&text)
                .into_iter()
                .map(|tag| {
                    let selector = format!("property-tag:{tag}");
                    let emitted = tag.clone();
                    div()
                        .debug_selector(move || selector.clone())
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(4.))
                        .text_xs()
                        .text_color(theme.link)
                        .cursor_pointer()
                        .child(format!("#{tag}"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                cx.emit(EditorEvent::TagClicked { tag: emitted.clone() });
                            }),
                        )
                        .into_any_element()
                })
                .collect();
        }
        let editable = matches!(property.value, Value::Scalar { .. });
        let label = match &property.value {
            Value::Other => format!("{}：…", property.key),
            _ => format!("{}：{}", property.key, text),
        };
        let selector = format!("property-chip:{}", property.key);
        let key = property.key.clone();
        vec![
            div()
                .debug_selector(move || selector.clone())
                .px_1p5()
                .py_0p5()
                .rounded(px(4.))
                .bg(theme.muted)
                .text_xs()
                .text_color(if editable { theme.foreground } else { theme.muted_foreground })
                .child(label)
                .when(editable, |chip| {
                    chip.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.start_property_edit(Some(key.clone()), window, cx);
                        }),
                    )
                })
                .into_any_element(),
        ]
    }

    fn property_edit_row(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let edit = self.property_edit.as_ref()?;
        let theme = cx.theme();
        Some(
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .children(edit.key_input.as_ref().map(|input| {
                    div()
                        .id("property-key-input")
                        .debug_selector(|| "property-key-input".into())
                        .w(px(140.))
                        .child(Input::new(input).xsmall())
                }))
                .child(
                    div()
                        .id("property-value-input")
                        .debug_selector(|| "property-value-input".into())
                        .flex_1()
                        .min_w(px(0.))
                        .child(Input::new(&edit.value_input).xsmall()),
                )
                .when(edit.key.is_some(), |row| {
                    row.child(
                        div().id("property-remove").debug_selector(|| "property-remove".into()).child(
                            Button::new("property-remove-button").ghost().xsmall().label("删除").on_click(
                                cx.listener(|this, _, window, cx| this.remove_property(window, cx)),
                            ),
                        ),
                    )
                })
                .when_some(edit.error.clone(), |row, message| {
                    row.child(div().text_xs().text_color(theme.danger).child(message))
                })
                .into_any_element(),
        )
    }
}
