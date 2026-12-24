//! 属性条在草稿中编辑结构化值，提交后由核心层局部写回。

use aero_core::front_matter::{InputValue, Property, Value};
use gpui_kit::base::Selectable as _;
use gpui_kit::base::input::InputState;
use gpui_kit::component::input::Input;

use super::*;
use crate::actions::{CancelPropertyEdit, CommitPropertyEdit};

pub(super) struct PropertyEdit {
    key: Option<String>,
    key_input: Option<Entity<InputState>>,
    value: DraftValue,
    before: Option<String>,
    error: Option<String>,
}

enum DraftValue {
    Scalar(Entity<InputState>),
    List(Vec<DraftValue>),
    Mapping(Vec<(Entity<InputState>, DraftValue)>),
}

impl DraftValue {
    fn new(value: &InputValue, window: &mut Window, cx: &mut Context<Editor>) -> Self {
        match value {
            InputValue::Scalar(text) => Self::Scalar(Self::input(text, "值", window, cx)),
            InputValue::List(items) => {
                Self::List(items.iter().map(|value| Self::new(value, window, cx)).collect())
            }
            InputValue::Mapping(entries) => Self::Mapping(
                entries
                    .iter()
                    .map(|(key, value)| (Self::input(key, "键名", window, cx), Self::new(value, window, cx)))
                    .collect(),
            ),
        }
    }

    fn input(
        text: &str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Entity<InputState> {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        input.update(cx, |input, cx| {
            input.set_value(text.to_owned(), window, cx);
            input.set_selected_range(0..text.len(), cx);
        });
        input
    }

    fn value(&self, cx: &App) -> InputValue {
        match self {
            Self::Scalar(input) => InputValue::Scalar(input.read(cx).value().to_string()),
            Self::List(items) => InputValue::List(items.iter().map(|item| item.value(cx)).collect()),
            Self::Mapping(entries) => InputValue::Mapping(
                entries
                    .iter()
                    .map(|(key, value)| (key.read(cx).value().trim().to_owned(), value.value(cx)))
                    .collect(),
            ),
        }
    }

    fn at_mut(&mut self, path: &[usize]) -> Option<&mut Self> {
        let Some((&index, rest)) = path.split_first() else { return Some(self) };
        match self {
            Self::List(items) => items.get_mut(index)?.at_mut(rest),
            Self::Mapping(entries) => entries.get_mut(index)?.1.at_mut(rest),
            Self::Scalar(_) => None,
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut Context<Editor>) {
        match self {
            Self::Scalar(input) => input.update(cx, |input, cx| input.focus(window, cx)),
            Self::List(items) => {
                if let Some(item) = items.first() {
                    item.focus(window, cx);
                }
            }
            Self::Mapping(entries) => {
                if let Some((key, _)) = entries.first() {
                    key.update(cx, |input, cx| input.focus(window, cx));
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PropertyType {
    Scalar,
    List,
    Mapping,
}

impl PropertyType {
    fn label(self) -> &'static str {
        match self {
            Self::Scalar => "文本",
            Self::List => "列表",
            Self::Mapping => "映射",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Scalar => "text",
            Self::List => "list",
            Self::Mapping => "map",
        }
    }

    fn empty(self) -> InputValue {
        match self {
            Self::Scalar => InputValue::Scalar(String::new()),
            Self::List => InputValue::List(Vec::new()),
            Self::Mapping => InputValue::Mapping(Vec::new()),
        }
    }

    fn of(value: &DraftValue) -> Self {
        match value {
            DraftValue::Scalar(_) => Self::Scalar,
            DraftValue::List(_) => Self::List,
            DraftValue::Mapping(_) => Self::Mapping,
        }
    }
}

impl Editor {
    pub(super) fn start_property_edit(
        &mut self,
        key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_current_parse();
        let current = key.as_deref().and_then(|key| {
            aero_core::front_matter::properties(&self.doc).into_iter().find(|property| property.key == key)
        });
        let value = match current.as_ref() {
            Some(property) if property.key != "aero" => match property.value.input() {
                Some(value) => value,
                None => return,
            },
            None if key.is_none() => InputValue::Scalar(String::new()),
            _ => return,
        };
        let before = current.as_ref().map(|property| self.doc.slice(property.range.clone()).to_string());
        self.exit_edit(cx);
        self.selection = None;
        self.selected_node = None;
        let key_input = key.is_none().then(|| DraftValue::input("", "键名", window, cx));
        let value = DraftValue::new(&value, window, cx);
        if let Some(input) = &key_input {
            input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            value.focus(window, cx);
        }
        self.property_edit = Some(PropertyEdit { key, key_input, value, before, error: None });
        cx.notify();
    }

    fn property_is_current(&self) -> bool {
        let Some(edit) = &self.property_edit else { return false };
        let Some(key) = &edit.key else { return true };
        let found: Vec<_> =
            aero_core::front_matter::properties(&self.doc).into_iter().filter(|p| &p.key == key).collect();
        matches!(found.as_slice(), [property] if edit.before.as_deref() == Some(self.doc.slice(property.range.clone()).to_string().as_str()))
    }

    pub(super) fn commit_property_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_current_parse();
        if !self.property_is_current() {
            self.property_error("属性已在外部或另一视图中变化，请取消后重新打开", cx);
            return;
        }
        let Some(edit) = self.property_edit.as_ref() else { return };
        let key = edit.key.clone().unwrap_or_else(|| {
            edit.key_input.as_ref().map(|input| input.read(cx).value().trim().to_owned()).unwrap_or_default()
        });
        if key.is_empty() {
            self.property_error("键名不能为空", cx);
            return;
        }
        if edit.key.is_none() && aero_core::front_matter::properties(&self.doc).iter().any(|p| p.key == key) {
            self.property_error("这个属性已存在，请编辑已有属性", cx);
            return;
        }
        let value = edit.value.value(cx);
        match aero_core::front_matter::set_value(&self.doc, &key, &value) {
            Ok(edits) if edits.is_empty() => self.cancel_property_edit(window, cx),
            Ok(edits) => self.apply_property_edits(edits, window, cx),
            Err(message) => self.property_error(&message, cx),
        }
    }

    pub(super) fn remove_property(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_current_parse();
        if !self.property_is_current() {
            self.property_error("属性已变化，请取消后重新打开", cx);
            return;
        }
        let Some(key) = self.property_edit.as_ref().and_then(|edit| edit.key.clone()) else { return };
        match aero_core::front_matter::remove(&self.doc, &key) {
            Ok(edits) => self.apply_property_edits(edits, window, cx),
            Err(message) => self.property_error(&message, cx),
        }
    }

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
        if let Some(edit) = &mut self.property_edit {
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

    fn property_type(&mut self, kind: PropertyType, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.property_edit else { return };
        if PropertyType::of(&edit.value) == kind {
            return;
        }
        edit.value = DraftValue::new(&kind.empty(), window, cx);
        edit.value.focus(window, cx);
        edit.error = None;
        cx.notify();
    }

    fn add_property_item(
        &mut self,
        path: &[usize],
        kind: PropertyType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = DraftValue::new(&kind.empty(), window, cx);
        let key = DraftValue::input("", "键名", window, cx);
        let Some(edit) = &mut self.property_edit else { return };
        match edit.value.at_mut(path) {
            Some(DraftValue::List(items)) => {
                value.focus(window, cx);
                items.push(value);
            }
            Some(DraftValue::Mapping(entries)) => {
                key.update(cx, |input, cx| input.focus(window, cx));
                entries.push((key, value));
            }
            _ => return,
        }
        edit.error = None;
        cx.notify();
    }

    fn remove_property_item(&mut self, path: &[usize], cx: &mut Context<Self>) {
        let Some((&index, parent)) = path.split_last() else { return };
        let Some(edit) = &mut self.property_edit else { return };
        match edit.value.at_mut(parent) {
            Some(DraftValue::List(items)) if index < items.len() => {
                items.remove(index);
            }
            Some(DraftValue::Mapping(entries)) if index < entries.len() => {
                entries.remove(index);
            }
            _ => return,
        }
        edit.error = None;
        cx.notify();
    }

    pub(super) fn render_properties(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has_front_matter =
            self.doc.blocks().roots.first().is_some_and(|block| block.kind == BlockKind::FrontMatter);
        if !has_front_matter && self.property_edit.is_none() {
            if self.find.is_some() {
                return None;
            }
            return Some(
                div()
                    .absolute()
                    .top_1()
                    .left_3()
                    .id("property-add")
                    .debug_selector(|| "property-add".into())
                    .child(Button::new("property-add-button").ghost().xsmall().label("+ 属性").on_click(
                        cx.listener(|this, _, window, cx| this.start_property_edit(None, window, cx)),
                    ))
                    .into_any_element(),
            );
        }
        let chips: Vec<_> = aero_core::front_matter::properties(&self.doc)
            .iter()
            .flat_map(|property| self.property_chips(property, cx))
            .collect();
        Some(
            v_flex()
                .id("property-bar")
                .debug_selector(|| "property-bar".into())
                .key_context("PropertyBar")
                .on_action(cx.listener(Self::on_commit_property_edit))
                .on_action(cx.listener(Self::on_cancel_property_edit))
                .flex_none()
                .w_full()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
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

    fn property_chips(&self, property: &Property, cx: &Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let text = match &property.value {
            Value::Scalar { text, .. } => text.clone(),
            Value::List { items, .. } => items
                .iter()
                .filter_map(|value| match value {
                    Value::Scalar { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(", "),
            Value::Mapping { entries, .. } => format!("{} 个字段", entries.len()),
            Value::Other => "只读".into(),
        };
        let editable = property.value.input().is_some() && property.key != "aero";
        let selector = format!("property-chip:{}", property.key);
        let key = property.key.clone();
        let label = if matches!(property.key.as_str(), "tags" | "tag") {
            format!("{}：编辑", property.key)
        } else {
            format!("{}：{text}", property.key)
        };
        let mut chips = vec![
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
        ];
        if matches!(property.key.as_str(), "tags" | "tag") {
            chips.extend(aero_core::index::tags_from_text(&text).into_iter().map(|tag| {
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
            }));
        }
        chips
    }

    fn property_edit_row(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let edit = self.property_edit.as_ref()?;
        let selected = PropertyType::of(&edit.value);
        Some(
            v_flex()
                .gap_2()
                .w_full()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .children(edit.key_input.as_ref().map(|input| {
                            div()
                                .id("property-key-input")
                                .debug_selector(|| "property-key-input".into())
                                .w(px(140.))
                                .child(Input::new(input).xsmall())
                        }))
                        .children(
                            [PropertyType::Scalar, PropertyType::List, PropertyType::Mapping]
                                .into_iter()
                                .map(|kind| {
                                    let selector = format!("property-type-{}", kind.name());
                                    div().debug_selector(move || selector.clone()).child(
                                        Button::new(SharedString::from(format!(
                                            "property-type-{}",
                                            kind.name()
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .label(kind.label())
                                        .selected(kind == selected)
                                        .on_click(cx.listener(
                                            move |this, _, window, cx| this.property_type(kind, window, cx),
                                        )),
                                    )
                                }),
                        )
                        .child(Button::new("property-save").xsmall().label("保存").on_click(
                            cx.listener(|this, _, window, cx| this.commit_property_edit(window, cx)),
                        ))
                        .child(Button::new("property-cancel").ghost().xsmall().label("取消").on_click(
                            cx.listener(|this, _, window, cx| this.cancel_property_edit(window, cx)),
                        ))
                        .when(edit.key.is_some(), |row| {
                            row.child(
                                div()
                                    .id("property-remove")
                                    .debug_selector(|| "property-remove".into())
                                    .child(
                                        Button::new("property-remove-button")
                                            .ghost()
                                            .xsmall()
                                            .label("删除属性")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.remove_property(window, cx)
                                            })),
                                    ),
                            )
                        }),
                )
                .child(
                    v_flex()
                        .id("property-edit-values")
                        .w_full()
                        .max_h(px(260.))
                        .overflow_y_scroll()
                        .child(self.property_value(&edit.value, Vec::new(), cx)),
                )
                .when_some(edit.error.clone(), |row, message| {
                    row.child(div().text_xs().text_color(cx.theme().danger).child(message))
                })
                .into_any_element(),
        )
    }

    fn property_value(&self, value: &DraftValue, path: Vec<usize>, cx: &Context<Self>) -> AnyElement {
        let name = if path.is_empty() {
            "root".to_owned()
        } else {
            path.iter().map(usize::to_string).collect::<Vec<_>>().join(".")
        };
        match value {
            DraftValue::Scalar(input) => {
                let selector = if path.is_empty() {
                    "property-value-input".to_owned()
                } else {
                    format!("property-value:{name}")
                };
                div()
                    .debug_selector(move || selector.clone())
                    .w_full()
                    .min_w_0()
                    .child(Input::new(input).xsmall())
                    .into_any_element()
            }
            DraftValue::List(items) => v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .children(items.iter().enumerate().map(|(index, value)| {
                    let mut child = path.clone();
                    child.push(index);
                    let selector = format!(
                        "property-item-remove:{}",
                        child.iter().map(usize::to_string).collect::<Vec<_>>().join(".")
                    );
                    let remove = child.clone();
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{}.", index + 1)),
                        )
                        .child(div().flex_1().min_w_0().child(self.property_value(value, child, cx)))
                        .child(
                            div().debug_selector(move || selector.clone()).child(
                                Button::new(SharedString::from(format!("property-remove:{name}:{index}")))
                                    .ghost()
                                    .xsmall()
                                    .label("删除")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_property_item(&remove, cx)
                                    })),
                            ),
                        )
                }))
                .child(self.property_add_controls(path, cx))
                .into_any_element(),
            DraftValue::Mapping(entries) => v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .children(entries.iter().enumerate().map(|(index, (key, value))| {
                    let mut child = path.clone();
                    child.push(index);
                    let suffix = child.iter().map(usize::to_string).collect::<Vec<_>>().join(".");
                    let key_selector = format!("property-key:{suffix}");
                    let remove_selector = format!("property-item-remove:{suffix}");
                    let remove = child.clone();
                    v_flex()
                        .w_full()
                        .gap_1()
                        .pl_2()
                        .border_l_1()
                        .border_color(cx.theme().border)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .debug_selector(move || key_selector.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(key).xsmall()),
                                )
                                .child(
                                    div().debug_selector(move || remove_selector.clone()).child(
                                        Button::new(SharedString::from(format!(
                                            "property-remove:{name}:{index}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .label("删除")
                                        .on_click(cx.listener(
                                            move |this, _, _, cx| this.remove_property_item(&remove, cx),
                                        )),
                                    ),
                                ),
                        )
                        .child(self.property_value(value, child, cx))
                }))
                .child(self.property_add_controls(path, cx))
                .into_any_element(),
        }
    }

    fn property_add_controls(&self, path: Vec<usize>, cx: &Context<Self>) -> AnyElement {
        let name = if path.is_empty() {
            "root".to_owned()
        } else {
            path.iter().map(usize::to_string).collect::<Vec<_>>().join(".")
        };
        h_flex()
            .gap_1()
            .flex_wrap()
            .children([PropertyType::Scalar, PropertyType::List, PropertyType::Mapping].into_iter().map(
                |kind| {
                    let selector = format!("property-add-{}:{name}", kind.name());
                    let target = path.clone();
                    div().debug_selector(move || selector.clone()).child(
                        Button::new(SharedString::from(format!("property-add-{}:{name}", kind.name())))
                            .ghost()
                            .xsmall()
                            .label(format!("+ {}", kind.label()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.add_property_item(&target, kind, window, cx)
                            })),
                    )
                },
            ))
            .into_any_element()
    }
}
