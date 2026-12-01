//! Desktop MCP connection status and writes awaiting approval.

use super::*;
use crate::mcp::presence;
use crate::mcp::review::{self, Preview};
use gpui_kit::component::{Disableable as _, Sizable as _};

#[derive(Default)]
pub(super) struct Inbox {
    pub(super) visible: bool,
    workspace_id: Option<String>,
    files: Vec<PathBuf>,
    changes: Vec<Preview>,
    error: Option<String>,
    presence: Option<(String, presence::Counts)>,
}

impl WorkspaceView {
    pub(super) fn poll_mcp_status(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(snapshot) = this.update(cx, |view, _| {
                    view.open.as_ref().map(|open| {
                        let id = open.workspace.id().to_owned();
                        let files = (view.mcp_review.workspace_id.as_ref() == Some(&id))
                            .then(|| view.mcp_review.files.clone());
                        (id, view.data_dir.clone(), files)
                    })
                }) else {
                    break;
                };
                if let Some((id, data, previous)) = snapshot {
                    let workspace_id = id.clone();
                    let (presence, result) = cx
                        .background_spawn(async move {
                            let clients = presence::counts(&data, &workspace_id).ok();
                            let reviews = (|| {
                                let files =
                                    review::entries(&data, &workspace_id).map_err(|e| e.to_string())?;
                                if previous.as_ref() == Some(&files) {
                                    return Ok(None);
                                }
                                let changes = review::previews(&files)?;
                                Ok::<_, String>(Some((files, changes)))
                            })();
                            (clients.map(|counts| (workspace_id, counts)), reviews)
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        if view.open.as_ref().map(|open| open.workspace.id()) != Some(id.as_str()) {
                            return;
                        }
                        let inbox = &mut view.mcp_review;
                        let mut changed = inbox.presence != presence;
                        inbox.presence = presence;
                        match result {
                            Ok(Some((files, changes))) => {
                                inbox.workspace_id = Some(id);
                                inbox.files = files;
                                inbox.changes = changes;
                                inbox.error = None;
                                changed = true;
                            }
                            Ok(None) => {}
                            Err(error) if inbox.error.as_ref() != Some(&error) => {
                                inbox.workspace_id = None;
                                inbox.error = Some(error);
                                changed = true;
                            }
                            Err(_) => {}
                        }
                        if changed {
                            cx.notify();
                        }
                    });
                }
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            }
        })
        .detach();
    }

    fn show_mcp_review(&mut self, cx: &mut Context<Self>) {
        self.mcp_review.visible = true;
        self.panel_visible = true;
        self.save_layout();
        cx.notify();
    }

    fn pending_mcp_reviews(&self) -> &[Preview] {
        let id = self.open.as_ref().map(|open| open.workspace.id());
        if id == self.mcp_review.workspace_id.as_deref() { &self.mcp_review.changes } else { &[] }
    }

    pub(super) fn render_mcp_note_badge(
        &self,
        path: &WorkspacePath,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.pending_mcp_reviews().iter().any(|change| change.path == path.as_str()) {
            return None;
        }
        let color = cx.theme().warning;
        Some(
            div()
                .id("mcp-note-review")
                .flex_none()
                .rounded_sm()
                .px_1()
                .bg(color.opacity(0.12))
                .text_color(color)
                .cursor_pointer()
                .child("待审阅")
                .on_click(cx.listener(|view, _, _, cx| view.show_mcp_review(cx)))
                .into_any_element(),
        )
    }

    pub(super) fn render_mcp_status(
        &self,
        open: &WorkspaceSession,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = self.pending_mcp_reviews().len();
        let mut label =
            self.mcp_review.presence.as_ref().filter(|(id, _)| id == open.workspace.id()).map_or_else(
                || "MCP 在线 —".to_owned(),
                |(_, status)| {
                    let mut label = format!("MCP 在线 {}", status.clients);
                    if status.requests > 0 {
                        label.push_str(&format!(" · 处理中 {}", status.requests));
                    }
                    label
                },
            );
        if count > 0 {
            label.push_str(&format!(" · 待审阅 {count}"));
        }
        div()
            .id("mcp-review-status")
            .debug_selector(|| "mcp-review-status".into())
            .cursor_pointer()
            .when(count > 0, |el| el.text_color(cx.theme().foreground))
            .child(label)
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(
                    "在线数包括 stdio 和有会话的 HTTP 客户端。无会话 HTTP 显示正在处理的请求数。点击查看待审阅变更。",
                )
                .build(window, cx)
            })
            .on_click(cx.listener(|view, _, _, cx| view.show_mcp_review(cx)))
    }

    pub(super) fn render_mcp_review(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, removal, addition) =
            (theme.muted_foreground, theme.border, theme.danger, theme.success);
        let changes = self.pending_mcp_reviews();
        let ids: Vec<_> = changes.iter().map(|change| change.id.clone()).collect();
        let cards = changes
            .iter()
            .map(|change| {
                v_flex()
                    .flex_none()
                    .gap_2()
                    .w_full()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(change.path.clone()))
                    .child(div().text_xs().text_color(muted).child(change.client.clone()))
                    .when(!change.removed.is_empty(), |el| el.child(diff_text("−", &change.removed, removal)))
                    .when(!change.added.is_empty(), |el| el.child(diff_text("+", &change.added, addition)))
                    .child(self.review_buttons(&change.id, vec![change.id.clone()], cx))
            })
            .collect::<Vec<_>>();
        v_flex()
            .id("mcp-review-panel")
            .debug_selector(|| "mcp-review-panel".into())
            .size_full()
            .p_3()
            .gap_3()
            .overflow_y_scroll()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("待审阅变更"))
            .when_some(self.mcp_review.error.clone(), |el, error| {
                el.child(div().text_color(removal).text_sm().child(error))
            })
            .when(ids.len() > 1, |el| el.child(self.review_buttons("all", ids, cx)))
            .when(changes.is_empty(), |el| {
                el.child(div().text_sm().text_color(muted).child("暂无待审阅变更"))
            })
            .children(cards)
    }

    fn review_buttons(&self, row: &str, ids: Vec<String>, cx: &mut Context<Self>) -> impl IntoElement {
        let all = ids.len() > 1;
        let busy = self.session_busy() || self.file_guard.is_some();
        let apply_ids = ids.clone();
        h_flex()
            .gap_2()
            .child(
                Button::new(format!("mcp-apply-{row}"))
                    .small()
                    .primary()
                    .disabled(busy)
                    .label(if all { "全部应用" } else { "应用" })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.apply_mcp_reviews(apply_ids.clone(), window, cx)
                    })),
            )
            .child(
                Button::new(format!("mcp-reject-{row}"))
                    .small()
                    .outline()
                    .disabled(busy)
                    .label(if all { "全部拒绝" } else { "拒绝" })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.reject_mcp_reviews(ids.clone(), window, cx)
                    })),
            )
    }

    fn apply_mcp_reviews(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let journal = self.data_dir.join("transactions").join(open.workspace.id());
        self.request_operation(
            PendingOperation::File(files::Operation::ApplyMcpReview {
                ids,
                data: self.data_dir.clone(),
                journal,
            }),
            window,
            cx,
        );
    }

    fn reject_mcp_reviews(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let (data, workspace_id) = (self.data_dir.clone(), open.workspace.id().to_owned());
        cx.spawn_in(window, async move |view, cx| {
            let errors = cx
                .background_spawn(async move {
                    ids.iter()
                        .filter_map(|id| review::reject(&data, &workspace_id, id).err())
                        .collect::<Vec<_>>()
                })
                .await;
            if !errors.is_empty() {
                let _ = view.update_in(cx, |_, window, cx| {
                    window.push_notification(Notification::error(errors.join("\n")).title("MCP 审阅"), cx);
                });
            }
        })
        .detach();
    }
}

fn diff_text(prefix: &str, text: &str, color: Hsla) -> impl IntoElement {
    let lines = text.lines().map(|line| format!("{prefix} {line}")).collect::<Vec<_>>().join("\n");
    div().p_1().rounded_md().bg(color.opacity(0.10)).text_color(color).text_xs().child(lines)
}
