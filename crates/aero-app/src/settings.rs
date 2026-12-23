//! `⌘,` 设置：左侧分组，右侧是已经能改的偏好。
//! 搜索与隐私仍由 [`crate::search_settings`] 管，这里只把它嵌进来。

use std::rc::Rc;

use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::base::input::{InputEvent, InputState};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::paths::{LinkPreviewMode, ThemePreference};
use crate::search_settings::{self, SearchSettings};
use crate::workspace::WorkspaceView;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Editor,
    Appearance,
    Shortcuts,
    Search,
    Diagnostics,
    About,
}

pub fn open(workspace: Entity<WorkspaceView>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| Settings::new(workspace, window, cx));
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .title("设置")
            .width(px(680.).min(window.viewport_size().width - px(32.)))
            .child(view.clone())
            .footer(
                Button::new("close-settings").label("完成").on_click(|_, window, cx| window.close_dialog(cx)),
            )
    });
}

pub fn open_about(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, |dialog, _, _| {
        dialog
            .title("关于 Aero")
            .width(px(360.))
            .child(info_panel(
                "about-panel",
                vec![format!("Aero {}", env!("CARGO_PKG_VERSION")), "本地 Markdown 笔记。".into()],
            ))
            .footer(Button::new("close-about").label("好").on_click(|_, window, cx| window.close_dialog(cx)))
    });
}

pub fn open_updates(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, |dialog, _, _| {
        dialog
            .title("检查更新")
            .width(px(420.))
            .child(info_panel(
                "update-panel",
                vec![
                    format!("当前版本 {}", env!("CARGO_PKG_VERSION")),
                    "这个构建没有配置更新源，不会联网检查。换版本时替换应用程序即可。".into(),
                ],
            ))
            .footer(
                Button::new("close-updates").label("好").on_click(|_, window, cx| window.close_dialog(cx)),
            )
    });
}

fn info_panel(id: &'static str, lines: Vec<String>) -> impl IntoElement {
    v_flex()
        .id(id)
        .debug_selector(move || id.into())
        .gap_2()
        .text_sm()
        .children(lines.into_iter().map(|line| div().child(line)))
}

struct Settings {
    workspace: Entity<WorkspaceView>,
    section: Section,
    search: Option<(EntityId, Entity<SearchSettings>)>,
    font_input: Entity<InputState>,
    _font_subscription: Subscription,
    recording: Option<&'static str>,
    keybinding_error: String,
    _recorder: Subscription,
    _subscription: Subscription,
    _tick: Task<()>,
    exporting: bool,
    diagnostic_status: String,
}

impl Settings {
    fn new(workspace: Entity<WorkspaceView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&workspace, |_, _, cx| cx.notify());
        let font_input = cx.new(|cx| InputState::new(window, cx).placeholder("默认字体"));
        let font_subscription = cx.subscribe_in(&font_input, window, |_, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        // 录制键位：先于所有动作与事件拿到按键，录制期间按下的键不触发任何功能
        let this = cx.entity().downgrade();
        let recorder = cx.intercept_keystrokes(move |event, _, cx| {
            let Some(settings) = this.upgrade() else {
                return;
            };
            let Some(id) = settings.read(cx).recording else {
                return;
            };
            cx.stop_propagation();
            let keystroke = &event.keystroke;
            if keystroke.is_modifier_key() || keystroke.key.is_empty() {
                return;
            }
            let keystrokes = crate::actions::unparse_keystroke(keystroke);
            settings.update(cx, |settings, cx| {
                settings.recording = None;
                settings.keybinding_error = if keystrokes == "escape" {
                    String::new()
                } else {
                    settings
                        .workspace
                        .update(cx, |workspace, cx| workspace.set_keybinding(id, &keystrokes, cx))
                        .err()
                        .unwrap_or_default()
                };
                cx.notify();
            });
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                if this
                    .update(cx, |this, cx| {
                        if this.section == Section::Diagnostics {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            workspace,
            section: Section::Editor,
            search: None,
            font_input,
            _font_subscription: font_subscription,
            recording: None,
            keybinding_error: String::new(),
            _recorder: recorder,
            _subscription: subscription,
            _tick: tick,
            exporting: false,
            diagnostic_status: String::new(),
        }
    }

    fn export_diagnostics(&mut self, _: &ClickEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.exporting {
            return;
        }
        let desktop =
            std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default().join("Desktop");
        let suggested = format!("Aero-诊断-{}.aerodiag.json", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        let selected = cx.prompt_for_new_path(&desktop, Some(&suggested));
        self.exporting = true;
        self.diagnostic_status = "请选择保存位置…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match selected.await {
                Ok(Ok(Some(path))) => {
                    Some(cx.background_spawn(async move { crate::diagnostics::export(&path) }).await)
                }
                Ok(Ok(None)) => None,
                _ => Some(Err("无法打开保存对话框。")),
            };
            let _ = this.update(cx, |this, cx| {
                this.exporting = false;
                this.diagnostic_status = match result {
                    Some(Ok(())) => "诊断包已导出。请检查内容，再决定是否提交。".into(),
                    Some(Err(error)) => error.into(),
                    None => String::new(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn diagnostics_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let remaining = crate::diagnostics::detail_remaining();
        let status = if remaining > 0 {
            format!("详细诊断将在 {} 分 {} 秒后关闭。", remaining / 60, remaining % 60)
        } else {
            "普通诊断已开启，记录操作、错误和慢任务。".into()
        };
        let health = match crate::diagnostics::health() {
            None => "本次运行无法写入诊断记录，请检查日志目录权限或磁盘空间。".to_owned(),
            Some((dropped, errors)) if dropped > 0 || errors > 0 => {
                format!("记录状态：{} 条未写入，{} 次写入失败。", dropped, errors)
            }
            _ => "".to_owned(),
        };
        v_flex()
            .id("settings-diagnostics")
            .debug_selector(|| "settings-diagnostics".into())
            .gap_3()
            .text_sm()
            .child(div().font_weight(FontWeight::MEDIUM).child("日志与诊断"))
            .child(
                "记录只保存在本机，不自动上传。保留最近 7 天，历史记录总量最多 50 MB；正在运行的会话受保护。",
            )
            .child("记录操作顺序、状态与耗时，不记录笔记正文、标题、路径、搜索词或剪贴板。")
            .child(
                div().debug_selector(|| "diagnostics-detail".into()).child(
                    Switch::new("diagnostics-detail")
                        .label("详细诊断（15 分钟）")
                        .checked(remaining > 0)
                        .on_click(cx.listener(|_, checked: &bool, _, cx| {
                            crate::diagnostics::set_detail(*checked);
                            cx.notify();
                        })),
                ),
            )
            .child(status)
            .child(health)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("diagnostics-open")
                            .label("打开日志目录")
                            .on_click(|_, _, cx| cx.reveal_path(&crate::diagnostics::log_directory())),
                    )
                    .child(
                        Button::new("diagnostics-export")
                            .label(if self.exporting { "正在导出…" } else { "导出诊断包…" })
                            .on_click(cx.listener(Self::export_diagnostics)),
                    ),
            )
            .child("导出包包含本地记录、应用异常报告和版本信息。系统崩溃报告需另行提供；诊断包不会自动提交。")
            .child(self.diagnostic_status.clone())
            .into_any_element()
    }

    fn shortcuts_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let overrides = self.workspace.read(cx).keybindings().clone();
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let danger = cx.theme().danger;
        let rows = crate::actions::shortcuts().iter().map(|shortcut| {
            let id = shortcut.id;
            let keystrokes = if self.recording == Some(id) {
                "按下新键位…".to_string()
            } else {
                crate::actions::shortcut_display(id, &overrides, cx)
            };
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w(px(0.)).text_sm().child(shortcut.label))
                .child(div().min_w(px(88.)).text_sm().text_color(muted).child(keystrokes))
                .child(shortcut_button(cx, id, "record", "录制", border))
                .child(shortcut_button(cx, id, "reset", "默认", border))
                .into_any_element()
        });
        v_flex()
            .id("settings-shortcuts")
            .debug_selector(|| "settings-shortcuts".into())
            .w_full()
            .gap_2()
            .child(div().font_weight(FontWeight::MEDIUM).child("快捷键"))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("点「录制」后按下新键位，Esc 取消。键位要带 ⌘、⌃ 或 ⌥，不能和别的快捷键重复。"),
            )
            .children(rows)
            .when(!self.keybinding_error.is_empty(), |el| {
                el.child(
                    div()
                        .id("settings-shortcut-error")
                        .debug_selector(|| "settings-shortcut-error".into())
                        .text_sm()
                        .text_color(danger)
                        .child(self.keybinding_error.clone()),
                )
            })
            .child(
                div().text_xs().text_color(muted).child("编辑器内部的键位（方向键、⏎、⇥、块菜单）不能改。"),
            )
            .into_any_element()
    }

    fn search_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<SearchSettings>> {
        let service = self.workspace.read(cx).semantic_service()?;
        let id = service.entity_id();
        if self.search.as_ref().is_none_or(|(bound, _)| *bound != id) {
            self.search = Some((id, search_settings::view(service, window, cx)));
        }
        self.search.as_ref().map(|(_, view)| view.clone())
    }

    fn nav(
        &self,
        id: &'static str,
        label: &'static str,
        section: Section,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.section == section;
        let hover = cx.theme().list_hover;
        let active = cx.theme().accent.opacity(0.16);
        div()
            .id(id)
            .debug_selector(move || id.into())
            .w_full()
            .px_3()
            .py(px(6.))
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .when(selected, move |el| el.bg(active))
            .hover(move |style| style.bg(hover))
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.section = section;
                cx.notify();
            }))
            .into_any_element()
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.clone();
        let focus_source = workspace.read(cx).focus_shows_source();
        let preview = workspace.read(cx).link_preview();
        let appearance = workspace.read(cx).appearance();
        let muted = cx.theme().muted_foreground;
        let sidebar = cx.theme().sidebar;
        let border = cx.theme().border;
        let search = if self.section == Section::Search { self.search_view(window, cx) } else { None };
        let diagnostics =
            if self.section == Section::Diagnostics { Some(self.diagnostics_section(cx)) } else { None };
        let shortcuts =
            if self.section == Section::Shortcuts { Some(self.shortcuts_section(cx)) } else { None };
        let height = px(420.).min(window.viewport_size().height * 0.7);

        h_flex()
            .id("settings-panel")
            .debug_selector(|| "settings-panel".into())
            .w_full()
            .h(height)
            .child(
                v_flex()
                    .w(px(160.))
                    .h_full()
                    .p_2()
                    .gap_1()
                    .bg(sidebar)
                    .border_r_1()
                    .border_color(border)
                    .child(self.nav("settings-nav-editor", "编辑器", Section::Editor, cx))
                    .child(self.nav("settings-nav-appearance", "外观", Section::Appearance, cx))
                    .child(self.nav("settings-nav-shortcuts", "快捷键", Section::Shortcuts, cx))
                    .child(self.nav("settings-nav-search", "搜索与隐私", Section::Search, cx))
                    .child(self.nav("settings-nav-diagnostics", "日志与诊断", Section::Diagnostics, cx))
                    .child(self.nav("settings-nav-about", "关于", Section::About, cx)),
            )
            .child(
                v_flex()
                    .id("settings-body")
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .p_4()
                    .gap_3()
                    .overflow_y_scroll()
                    .when(self.section == Section::Editor, |el| {
                        let border = cx.theme().border;
                        let accent = cx.theme().accent;
                        el.child(editor_section(focus_source, preview, muted, border, accent, workspace))
                    })
                    .when(self.section == Section::Appearance, |el| {
                        let border = cx.theme().border;
                        let accent = cx.theme().accent;
                        let fonts = cx.text_system().all_font_names();
                        let query = self.font_input.read(cx).value().to_string();
                        el.child(appearance_section(
                            appearance,
                            self.font_input.clone(),
                            query,
                            fonts,
                            muted,
                            border,
                            accent,
                            self.workspace.clone(),
                        ))
                    })
                    .when(self.section == Section::Search, |el| el.child(search_section(search, muted)))
                    .children(shortcuts)
                    .children(diagnostics)
                    .when(self.section == Section::About, |el| el.child(about_section())),
            )
    }
}

/// 快捷键行里的按钮：`录制` 开始录新键位，`默认` 恢复默认键位。
fn shortcut_button(
    cx: &mut Context<Settings>,
    id: &'static str,
    kind: &'static str,
    label: &'static str,
    border: Hsla,
) -> AnyElement {
    let selector = format!("settings-shortcut-{kind}-{id}");
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .px_2()
        .py(px(3.))
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .border_1()
        .border_color(border)
        .child(label)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.keybinding_error.clear();
            if kind == "record" {
                this.recording = Some(id);
            } else {
                this.recording = None;
                this.workspace.update(cx, |workspace, cx| workspace.reset_keybinding(id, cx));
            }
            cx.notify();
        }))
        .into_any_element()
}

fn editor_section(
    focus_source: bool,
    preview: LinkPreviewMode,
    muted: Hsla,
    border: Hsla,
    accent: Hsla,
    workspace: Entity<WorkspaceView>,
) -> AnyElement {
    let preview_button = |id: &'static str, label: &'static str, mode: LinkPreviewMode| {
        let workspace = workspace.clone();
        let on = preview == mode;
        div()
            .id(id)
            .debug_selector(move || id.into())
            .px_2()
            .py(px(4.))
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .border_1()
            .border_color(if on { accent } else { border })
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                workspace.update(cx, |workspace, cx| workspace.set_link_preview(mode, window, cx));
            })
    };
    v_flex()
        .id("settings-editor")
        .debug_selector(|| "settings-editor".into())
        .w_full()
        .gap_4()
        .child(div().font_weight(FontWeight::MEDIUM).child("编辑器"))
        .child(
            div().debug_selector(|| "settings-focus-source".into()).child(
                Switch::new("settings-focus-source")
                    .small()
                    .label("聚焦时显示源码")
                    .checked(focus_source)
                    .on_click({
                        let workspace = workspace.clone();
                        move |checked: &bool, _, cx| {
                            let on = *checked;
                            workspace.update(cx, |workspace, cx| workspace.set_focus_shows_source(on, cx));
                        }
                    }),
            ),
        )
        .child(div().text_xs().text_color(muted).child("关掉时，点进段落仍隐藏 Markdown 标记。"))
        .child(div().font_weight(FontWeight::MEDIUM).child("链接预览"))
        .child(
            h_flex()
                .gap_2()
                .child(preview_button("settings-preview-hover", "悬停", LinkPreviewMode::Hover))
                .child(preview_button("settings-preview-command", "按住 ⌘", LinkPreviewMode::Command))
                .child(preview_button("settings-preview-off", "关闭", LinkPreviewMode::Off)),
        )
        .into_any_element()
}

type StepHandler = Rc<dyn Fn(f32, &mut App)>;

/// 步进器：`−` / `+` 两个按钮夹着当前值。
fn stepper(
    dec_id: &'static str,
    inc_id: &'static str,
    value_id: &'static str,
    value: String,
    border: Hsla,
    on_step: StepHandler,
) -> AnyElement {
    let button = move |id: &'static str, label: &'static str, delta: f32| {
        let on_step = on_step.clone();
        div()
            .id(id)
            .debug_selector(move || id.into())
            .w(px(24.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .border_1()
            .border_color(border)
            .text_sm()
            .cursor_pointer()
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                on_step(delta, cx);
            })
    };
    h_flex()
        .gap_2()
        .items_center()
        .child(button(dec_id, "−", -1.))
        .child(
            div().id(value_id).debug_selector(move || value_id.into()).min_w(px(56.)).text_sm().child(value),
        )
        .child(button(inc_id, "+", 1.))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn appearance_section(
    appearance: crate::appearance::Appearance,
    font_input: Entity<InputState>,
    query: String,
    fonts: Vec<String>,
    muted: Hsla,
    border: Hsla,
    accent: Hsla,
    workspace: Entity<WorkspaceView>,
) -> AnyElement {
    let theme_button = |id: &'static str, label: &'static str, preference: ThemePreference| {
        let workspace = workspace.clone();
        let on = appearance.theme == preference;
        div()
            .id(id)
            .debug_selector(move || id.into())
            .px_2()
            .py(px(4.))
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .border_1()
            .border_color(if on { accent } else { border })
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                workspace.update(cx, |workspace, cx| workspace.set_theme(preference, window, cx));
            })
    };
    let font_size = appearance.body_font_size;
    let column_width = appearance.column_width;
    let size_step = {
        let workspace = workspace.clone();
        Rc::new(move |delta: f32, cx: &mut App| {
            workspace.update(cx, |workspace, cx| workspace.set_body_font_size(font_size + delta, cx));
        }) as Rc<dyn Fn(f32, &mut App)>
    };
    let width_step = {
        let workspace = workspace.clone();
        Rc::new(move |delta: f32, cx: &mut App| {
            workspace.update(cx, |workspace, cx| workspace.set_column_width(column_width + delta * 40., cx));
        }) as Rc<dyn Fn(f32, &mut App)>
    };
    let needle = query.trim().to_lowercase();
    let options: Vec<String> = fonts
        .into_iter()
        .filter(|name| needle.is_empty() || name.to_lowercase().contains(&needle))
        .take(6)
        .collect();
    let current_font = appearance
        .body_font_family
        .clone()
        .map(|family| family.to_string())
        .unwrap_or_else(|| "默认（跟随主题）".into());
    let apply_input = font_input.clone();
    let apply_workspace = workspace.clone();
    let reset_input = font_input.clone();
    let reset_workspace = workspace.clone();
    v_flex()
        .id("settings-appearance")
        .debug_selector(|| "settings-appearance".into())
        .w_full()
        .gap_4()
        .child(div().font_weight(FontWeight::MEDIUM).child("主题"))
        .child(
            h_flex()
                .gap_2()
                .child(theme_button("settings-theme-system", "跟随系统", ThemePreference::System))
                .child(theme_button("settings-theme-light", "浅色", ThemePreference::Light))
                .child(theme_button("settings-theme-dark", "深色", ThemePreference::Dark)),
        )
        .child(div().text_xs().text_color(muted).child("跟随系统时，系统外观一变就跟着换。"))
        .child(div().font_weight(FontWeight::MEDIUM).child("正文字体"))
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .id("settings-font-family-input")
                        .debug_selector(|| "settings-font-family-input".into())
                        .w(px(220.))
                        .child(Input::new(&font_input).small()),
                )
                .child(div().debug_selector(|| "settings-font-apply".into()).child(
                    Button::new("settings-font-apply-button").label("应用").on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let name = apply_input.read(cx).value().to_string();
                        apply_workspace
                            .update(cx, |workspace, cx| workspace.set_body_font_family(Some(name), cx));
                    }),
                ))
                .child(div().debug_selector(|| "settings-font-reset".into()).child(
                    Button::new("settings-font-reset-button").label("默认").on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        reset_input.update(cx, |input, cx| input.set_value("", window, cx));
                        reset_workspace.update(cx, |workspace, cx| workspace.set_body_font_family(None, cx));
                    }),
                )),
        )
        .child(div().text_xs().text_color(muted).child(format!("当前：{current_font}")))
        .children(options.into_iter().enumerate().map(|(ix, name)| {
            let workspace = workspace.clone();
            let input = font_input.clone();
            let chosen = name.clone();
            div()
                .id(SharedString::from(format!("settings-font-option-{ix}")))
                .debug_selector(move || format!("settings-font-option-{ix}"))
                .px_2()
                .py(px(3.))
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .hover(|style| style.bg(muted.opacity(0.12)))
                .child(name)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    input.update(cx, |input, cx| input.set_value(chosen.clone(), window, cx));
                    workspace
                        .update(cx, |workspace, cx| workspace.set_body_font_family(Some(chosen.clone()), cx));
                })
                .into_any_element()
        }))
        .child(div().font_weight(FontWeight::MEDIUM).child("正文字号"))
        .child(stepper(
            "settings-font-size-dec",
            "settings-font-size-inc",
            "settings-font-size-value",
            format!("{font_size:.0} px"),
            border,
            size_step,
        ))
        .child(div().font_weight(FontWeight::MEDIUM).child("正文列宽"))
        .child(stepper(
            "settings-column-width-dec",
            "settings-column-width-inc",
            "settings-column-width-value",
            format!("{column_width:.0} px"),
            border,
            width_step,
        ))
        .into_any_element()
}

fn search_section(search: Option<Entity<SearchSettings>>, muted: Hsla) -> AnyElement {
    let missing = search.is_none();
    v_flex()
        .id("settings-search")
        .debug_selector(|| "settings-search".into())
        .w_full()
        .gap_3()
        .child(div().font_weight(FontWeight::MEDIUM).child("搜索与隐私"))
        .children(search)
        .when(missing, |el| {
            el.child(div().text_sm().text_color(muted).child("请先打开一个 Workspace，再设置搜索与隐私。"))
        })
        .into_any_element()
}

fn about_section() -> impl IntoElement {
    v_flex()
        .id("settings-about")
        .debug_selector(|| "settings-about".into())
        .gap_2()
        .text_sm()
        .child(div().font_weight(FontWeight::MEDIUM).child("关于"))
        .child(format!("Aero {}", env!("CARGO_PKG_VERSION")))
        .child("本地 Markdown 笔记。菜单里的「检查更新」不会联网。")
}
