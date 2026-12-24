//! 搜索与隐私：所有偏好与下载操作交给 SemanticService，视图只观察状态。

use aero_embedding::{DOWNLOAD_BYTES, MODEL_ID, MODEL_NAME};
use gpui_kit::base::input::InputState;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::semantic::{ModelStatus, RemoteSearch, SearchPreferences, SemanticPhase, SemanticService};

pub(crate) fn view(
    service: Entity<SemanticService>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SearchSettings> {
    cx.new(|cx| SearchSettings::new(service, window, cx))
}

/// 独立实体观察服务，下载进度与开关不依赖对话框重新打开。
pub fn open(service: Entity<SemanticService>, window: &mut Window, cx: &mut App) {
    let view = view(service, window, cx);
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .title("搜索与隐私")
            .width(px(440.).min(window.viewport_size().width - px(32.)))
            .child(view.clone())
            .footer(
                Button::new("close-search-settings")
                    .label("完成")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
    });
}

pub(crate) struct SearchSettings {
    service: Entity<SemanticService>,
    endpoint: Entity<InputState>,
    model: Entity<InputState>,
    dimension: Entity<InputState>,
    key_env: Entity<InputState>,
    error: Option<String>,
    _subscription: Subscription,
}

impl SearchSettings {
    fn new(service: Entity<SemanticService>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&service, |_, _, cx| cx.notify());
        let remote = service.read(cx).preferences().remote.clone().unwrap_or_default();
        let endpoint = cx.new(|cx| InputState::new(window, cx).placeholder("完整 HTTPS Embedding 端点"));
        endpoint.update(cx, |input, cx| input.set_value(remote.endpoint, window, cx));
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("服务提供的模型名称"));
        model.update(cx, |input, cx| input.set_value(remote.model, window, cx));
        let key_env = cx.new(|cx| InputState::new(window, cx).placeholder("API 凭据环境变量名称，可留空"));
        key_env.update(cx, |input, cx| input.set_value(remote.key_env, window, cx));
        let dimension = cx.new(|cx| InputState::new(window, cx).placeholder("模型输出维度，1–4096"));
        dimension.update(cx, |input, cx| input.set_value(remote.dimension.to_string(), window, cx));
        Self { service, endpoint, model, dimension, key_env, error: None, _subscription: subscription }
    }

    fn apply_remote(&mut self, cx: &mut Context<Self>) {
        let Ok(dimension) = self.dimension.read(cx).value().trim().parse::<usize>() else {
            self.error = Some("向量维度须为 1–4096 的整数".into());
            cx.notify();
            return;
        };
        let remote = RemoteSearch {
            endpoint: self.endpoint.read(cx).value().trim().to_owned(),
            model: self.model.read(cx).value().trim().to_owned(),
            key_env: self.key_env.read(cx).value().trim().to_owned(),
            dimension,
            allow_uploads: false,
            workspace: String::new(),
        };
        if let Err(error) = remote.validate() {
            self.error = Some(error);
            cx.notify();
            return;
        }
        self.error = None;
        self.change_preferences(|preferences| preferences.remote = Some(remote), cx);
    }

    fn remote_panel(&self, preferences: &SearchPreferences, cx: &mut Context<Self>) -> AnyElement {
        let remote = preferences.remote.as_ref();
        let valid = remote.is_some_and(|remote| remote.validate().is_ok());
        let input = |id: &'static str, label: &'static str, state: &Entity<InputState>| {
            v_flex()
                .gap_1()
                .child(div().text_xs().child(label))
                .child(div().debug_selector(move || id.into()).child(Input::new(state).small()))
        };
        v_flex().w_full().gap_2()
            .child(input("remote-endpoint-input", "完整 API 端点", &self.endpoint))
            .child(input("remote-model-input", "模型名称 / 档位", &self.model))
            .child(input("remote-dimension-input", "向量维度", &self.dimension))
            .child(input("remote-key-env-input", "凭据环境变量名称（不是密钥，可留空）", &self.key_env))
            .child(div().debug_selector(|| "remote-apply-button".into()).child(
                Button::new("remote-apply").small().label("应用配置")
                    .on_click(cx.listener(|this, _, _, cx| this.apply_remote(cx)))))
            .when_some(self.error.clone(), |element, error| element.child(div().text_xs().text_color(cx.theme().danger).child(error)))
            .child(div().debug_selector(|| "allow-remote-uploads".into()).child(
                Switch::new("allow-remote-uploads").small().label("允许上传此 Workspace 的笔记片段与查询")
                    .checked(remote.is_some_and(|remote| remote.allow_uploads)).disabled(!valid)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        let workspace = this.service.read(cx).workspace_id().to_owned();
                        this.change_preferences(|preferences| {
                            if let Some(remote) = &mut preferences.remote && remote.validate().is_ok() {
                                remote.workspace = workspace;
                                remote.allow_uploads = *checked;
                            }
                        }, cx);
                    }))))
            .child(div().text_xs().text_color(cx.theme().muted_foreground)
                .child("默认关闭。配置变更会撤回上传许可，须再次明确授权。开启后服务方可见正文与查询，可能保留数据并产生费用；Aero 不附加文件路径。支持 OpenAI 兼容的 1–4096 维浮点向量，须与模型输出一致；维度变更会重建语义索引，不跟随重定向。"))
            .into_any_element()
    }

    fn change_preferences(&mut self, change: impl FnOnce(&mut SearchPreferences), cx: &mut Context<Self>) {
        self.service.update(cx, |service, cx| {
            let mut prefs = service.preferences().clone();
            change(&mut prefs);
            service.set_preferences(prefs, cx);
        });
    }
}

fn can_download(prefs: &SearchPreferences, model: &ModelStatus) -> bool {
    prefs.allow_model_downloads && matches!(model, ModelStatus::Missing | ModelStatus::Failed(_))
}

fn model_is_local(model: &ModelStatus) -> bool {
    matches!(model, ModelStatus::Ready | ModelStatus::Loading)
}

fn format_download_bytes(bytes: u64) -> String {
    let (scale, unit) = match bytes {
        0..=999 => return format!("{bytes} B"),
        1_000..=999_999 => (1_000., "KB"),
        1_000_000..=999_999_999 => (1_000_000., "MB"),
        _ => (1_000_000_000., "GB"),
    };
    format!("{:.1} {unit}", bytes as f64 / scale)
}

fn model_progress(model: &ModelStatus) -> String {
    match model {
        ModelStatus::Missing => "尚未下载本地模型".into(),
        ModelStatus::Downloading { downloaded, total } => {
            let size = format_download_bytes(*downloaded);
            if *total == 0 {
                format!("下载中：{size} · 总大小待确认")
            } else {
                let percent = ((*downloaded as f64 / *total as f64) * 100.).min(100.);
                let total = format_download_bytes(*total);
                format!("下载中：{size} / {total}（{percent:.0}%）")
            }
        }
        ModelStatus::Loading => "正在本地加载模型，全文搜索不受影响".into(),
        ModelStatus::Ready => "模型已就绪，可完全离线使用".into(),
        ModelStatus::Failed(error) => format!("模型失败：{error}"),
    }
}

fn index_progress(phase: &SemanticPhase) -> String {
    match phase {
        SemanticPhase::Disabled => "语义索引未开启".into(),
        SemanticPhase::WaitingForModel => "等待本地模型；全文搜索仍可用".into(),
        SemanticPhase::Paused => "语义索引已暂停".into(),
        SemanticPhase::WaitingForIdle => "等待输入空闲后继续索引".into(),
        SemanticPhase::Indexing { done, total } => format!("正在索引：{done} / {total} 篇"),
        SemanticPhase::Ready { notes, chunks } => format!("索引完成：{notes} 篇笔记 · {chunks} 个片段"),
        SemanticPhase::Failed(error) => format!("语义索引出错：{error}"),
    }
}

impl Render for SearchSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let service = self.service.read(cx);
        let prefs = service.preferences().clone();
        let status = service.status();
        let muted = cx.theme().muted_foreground;
        let downloading = matches!(status.model, ModelStatus::Downloading { .. });
        let model_local = model_is_local(&status.model);
        let download_enabled = can_download(&prefs, &status.model);
        let description = |text: String| div().w_full().min_w_0().text_xs().text_color(muted).child(text);

        v_flex().id("search-settings-panel").debug_selector(|| "search-settings-panel".into())
            .w_full().min_w_0().max_h((window.viewport_size().height * 0.65).max(px(160.)))
            .overflow_y_scroll().gap_3().text_sm()
            .child(description("全文始终可用；混合搜索先显示全文，再补充已启用模型的语义结果。".into()))
            .child(h_flex().gap_2()
                .child(div().debug_selector(|| "local-backend-button".into()).child(
                    Button::new("local-backend").small().label("本地（默认）")
                        .on_click(cx.listener(|this, _, _, cx| this.change_preferences(|preferences| preferences.remote = None, cx)))))
                .child(div().debug_selector(|| "remote-backend-button".into()).child(
                    Button::new("remote-backend").small().label("远程（需授权）")
                        .on_click(cx.listener(|this, _, _, cx| this.change_preferences(|preferences| {
                            if preferences.remote.is_none() { preferences.remote = Some(RemoteSearch::default()); }
                        }, cx))))))
            .when(prefs.remote.is_some(), |element| element.child(self.remote_panel(&prefs, cx)))
            .when(prefs.remote.is_none(), |element| element.child(v_flex().w_full().min_w_0().gap_1()
                .child(div().font_weight(FontWeight::MEDIUM).child("本地模型"))
                .child(div().child(MODEL_NAME))
                .child(description(format!("约 {:.0} MB · 384 维 · 仅 CPU", DOWNLOAD_BYTES as f64 / 1_000_000.)))
                .child(description("int8 · 单线程推理 · 每批 4 个片段 · 最长 256 tokens".into()))
                .child(description("运行时需数百 MB 内存；空闲 60 秒后卸载模型。".into()))))
            .when(prefs.remote.is_none(), |element| element.child(v_flex().w_full().min_w_0().gap_1()
                .child(h_flex().child(div().debug_selector(|| "allow-model-downloads".into()).child(
                    Switch::new("allow-model-downloads").small().label("允许模型下载")
                        .checked(prefs.allow_model_downloads)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.change_preferences(|prefs| prefs.allow_model_downloads = *checked, cx);
                        })),
                )))
                .child(description("默认关闭。仅下载 Hugging Face 上固定模型文件；下载时对方可见 IP 与模型名称。本地模式的笔记与查询不上传。关闭下载许可不影响已有本地模型离线使用。".into()))))
            .when(prefs.remote.is_none(), |element| element.child(v_flex().w_full().min_w_0().gap_1()
                .child(div().debug_selector(|| "model-progress".into()).w_full().min_w_0()
                    .text_xs().text_color(muted).child(model_progress(&status.model)))
                .when_some(match &status.model {
                    ModelStatus::Downloading { downloaded, total } => Some((*downloaded, *total)),
                    _ => None,
                }, |element, (downloaded, total)| element.child(
                    div().debug_selector(|| "model-download-progress".into()).w_full().py_1()
                        .child(Progress::new("model-download-progress-bar").small()
                            .value(if total == 0 { 0. } else { (downloaded as f64 / total as f64 * 100.).min(100.) as f32 })
                            .loading(total == 0)
                            .accessibility_label("模型下载进度")),
                ))
                .child(h_flex().gap_2().flex_wrap()
                    .when(!downloading && !model_local, |el| el.child(
                        div().debug_selector(|| "model-download".into()).child(
                            Button::new("model-download").small()
                                .label(if matches!(status.model, ModelStatus::Failed(_)) { "重试下载" } else { "下载模型" })
                                .disabled(!download_enabled)
                                .tooltip(format!("固定模型：{MODEL_ID}"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.service.update(cx, |service, cx| {
                                        if can_download(service.preferences(), &service.status().model) {
                                            service.download_model(cx);
                                        }
                                    });
                                })),
                        ),
                    ))
                    .when(downloading, |el| el.child(
                        div().debug_selector(|| "model-cancel".into()).child(
                            Button::new("model-cancel").small().label("取消下载")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.service.update(cx, |service, cx| service.cancel_download(cx));
                                })),
                        ),
                    )))
                .when(!prefs.allow_model_downloads && !model_local, |el| el.child(
                    description("下载已禁止；请先明确开启上方许可，再点击下载。".into()),
                ))))
            .when(prefs.remote.is_some(), |element| element.child(description(match &status.model {
                ModelStatus::Failed(error) => format!("远程配置 / 推理：{error}"),
                ModelStatus::Loading => "正在准备远程推理客户端".into(),
                _ => "远程模型已选择；许可关闭时不会上传，服务连通性由实际推理验证。".into(),
            })))
            .child(v_flex().w_full().min_w_0().gap_1()
                .child(h_flex().child(div().debug_selector(|| "semantic-enabled".into()).child(
                    Switch::new("semantic-enabled").small().label("启用语义搜索")
                        .checked(prefs.semantic_enabled)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.change_preferences(|prefs| prefs.semantic_enabled = *checked, cx);
                        })),
                )))
                .child(description(if prefs.remote.is_some() { "开启语义搜索不等于授权上传。明确开启上传许可后，笔记片段与查询发送到所填端点，向量仍缓存在本机。" } else { "默认关闭。开启后在本机建立语义索引；没有模型时仍只显示全文结果，不会自动授权下载。" }.into())))
            .child(v_flex().w_full().min_w_0().gap_1()
                .child(div().font_weight(FontWeight::MEDIUM).child("后台语义索引"))
                .child(description(if prefs.remote.is_some() && status.phase == SemanticPhase::WaitingForModel { "等待远程授权或有效配置；全文搜索仍可用".into() } else { index_progress(&status.phase) }))
                .child(h_flex().child(div().debug_selector(|| "semantic-pause".into()).child(
                    Button::new("semantic-pause").small()
                        .label(if prefs.indexing_paused { "恢复索引" } else { "暂停索引" })
                        .disabled(!prefs.semantic_enabled)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.change_preferences(|prefs| prefs.indexing_paused = !prefs.indexing_paused, cx);
                        })),
                )))
                .child(description("等待输入空闲，低占用分批处理；输入时暂停后台索引。超大文件可能跳过。手动暂停不影响全文搜索。".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::{can_download, index_progress, model_progress};

    #[gpui_kit::test]
    fn remote_settings_require_explicit_configuration_and_keep_uploads_disabled(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;
        cx.update(gpui_kit::init);
        let notes = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let workspace = std::sync::Arc::new(aero_core::Workspace::open(notes.path()).unwrap());
        let (view, _) = cx.add_window_view(|window, cx| {
            let service =
                cx.new(|cx| crate::semantic::SemanticService::new(workspace, data.path().into(), cx));
            super::SearchSettings::new(service, window, cx)
        });
        let cx = &mut gpui_kit::VisualTestContext::from_window(cx.windows()[0], cx);
        cx.run_until_parked();
        let at = cx.debug_bounds("remote-backend-button").expect("必须显式选择远程模式").center();
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
        for (field, text) in
            [("remote-endpoint-input", "https://example.com/embeddings"), ("remote-model-input", "tier-a")]
        {
            let at = cx.debug_bounds(field).unwrap().center();
            cx.simulate_click(at, Default::default());
            cx.simulate_input(text);
        }
        let at = cx.debug_bounds("remote-dimension-input").unwrap().center();
        cx.simulate_click(at, Default::default());
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("768");
        let at = cx.debug_bounds("remote-apply-button").unwrap().center();
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let remote = view.read(cx).service.read(cx).preferences().remote.clone().unwrap();
            assert_eq!(remote.endpoint, "https://example.com/embeddings");
            assert_eq!(remote.model, "tier-a");
            assert_eq!(remote.dimension, 768);
            assert!(!remote.allow_uploads, "填写端点不能自动授权上传");
            assert!(!view.read(cx).service.read(cx).preferences().semantic_enabled);
        });
        let at = cx.debug_bounds("allow-remote-uploads").unwrap().center();
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(view.read(cx).service.read(cx).preferences().remote.as_ref().unwrap().allow_uploads)
        });
        for invalid in ["0", "4097", "768.5", ""] {
            let at = cx.debug_bounds("remote-dimension-input").unwrap().center();
            cx.simulate_click(at, Default::default());
            cx.simulate_keystrokes("cmd-a");
            cx.simulate_input(invalid);
            let at = cx.debug_bounds("remote-apply-button").unwrap().center();
            cx.simulate_click(at, Default::default());
            cx.run_until_parked();
            cx.update(|_, cx| {
                let remote = view.read(cx).service.read(cx).preferences().remote.as_ref().unwrap();
                assert_eq!(
                    remote.dimension, 768,
                    "invalid input {invalid:?} must not overwrite configuration"
                );
                assert!(remote.allow_uploads);
                assert!(view.read(cx).error.is_some());
            });
        }
        let at = cx.debug_bounds("remote-dimension-input").unwrap().center();
        cx.simulate_click(at, Default::default());
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("1536");
        let at = cx.debug_bounds("remote-apply-button").unwrap().center();
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let remote = view.read(cx).service.read(cx).preferences().remote.as_ref().unwrap();
            assert_eq!(remote.dimension, 1536);
            assert!(!remote.allow_uploads, "dimension change requires fresh consent");
            assert!(view.read(cx).error.is_none());
        });
        cx.update(|_, cx| view.read(cx).service.clone().update(cx, |service, _| service.close_blocking()));
        let saved = crate::semantic::SearchPreferences::load(data.path());
        let remote = saved.remote.unwrap();
        assert_eq!(remote.dimension, 1536);
        assert!(!remote.allow_uploads);
    }
    use crate::semantic::{ModelStatus, SearchPreferences, SemanticPhase};

    #[test]
    fn privacy_defaults_disallow_download_and_semantics() {
        let prefs = SearchPreferences::default();
        assert!(!prefs.allow_model_downloads);
        assert!(!prefs.semantic_enabled);
        assert!(!can_download(&prefs, &ModelStatus::Missing));
        assert!(!can_download(&prefs, &ModelStatus::Failed("offline".into())));
    }

    #[test]
    fn download_requires_consent_and_a_missing_or_failed_model() {
        let prefs = SearchPreferences { allow_model_downloads: true, ..Default::default() };
        assert!(can_download(&prefs, &ModelStatus::Missing));
        assert!(can_download(&prefs, &ModelStatus::Failed("retry".into())));
        for model in
            [ModelStatus::Ready, ModelStatus::Loading, ModelStatus::Downloading { downloaded: 1, total: 2 }]
        {
            assert!(!can_download(&prefs, &model));
        }
    }

    #[test]
    fn loading_model_uses_offline_ui_without_download_controls() {
        // This is the render predicate for both the download button and permission prompt.
        for model in [ModelStatus::Loading, ModelStatus::Ready] {
            assert!(super::model_is_local(&model), "local loading must hide download controls: {model:?}");
            for allow_model_downloads in [false, true] {
                let prefs = SearchPreferences { allow_model_downloads, ..Default::default() };
                assert!(!can_download(&prefs, &model));
            }
        }
        for model in [ModelStatus::Missing, ModelStatus::Failed("retry".into())] {
            assert!(!super::model_is_local(&model), "missing models still need the download UI");
        }
        let loading = model_progress(&ModelStatus::Loading);
        assert!(loading.contains("本地加载"), "{loading}");
        assert!(!loading.contains("下载"), "{loading}");
    }

    #[test]
    fn download_progress_uses_readable_decimal_units() {
        for (downloaded, total, expected) in [
            (123, 456, "下载中：123 B / 456 B（27%）"),
            (123_000, 456_000, "下载中：123.0 KB / 456.0 KB（27%）"),
            (85_762_243, 135_137_323, "下载中：85.8 MB / 135.1 MB（63%）"),
            (1_500_000_000, 2_000_000_000, "下载中：1.5 GB / 2.0 GB（75%）"),
        ] {
            assert_eq!(
                model_progress(&ModelStatus::Downloading { downloaded, total }),
                expected,
                "downloaded {downloaded}, total {total}"
            );
        }
    }

    #[test]
    fn download_progress_handles_unknown_totals_and_caps_the_percentage() {
        for (downloaded, total, expected) in [
            (0, 0, "下载中：0 B · 总大小待确认"),
            (2_500_000, 0, "下载中：2.5 MB · 总大小待确认"),
            (0, 1_000_000, "下载中：0 B / 1.0 MB（0%）"),
            (1_000_000, 1_000_000, "下载中：1.0 MB / 1.0 MB（100%）"),
            (1_100_000, 1_000_000, "下载中：1.1 MB / 1.0 MB（100%）"),
        ] {
            assert_eq!(
                model_progress(&ModelStatus::Downloading { downloaded, total }),
                expected,
                "downloaded {downloaded}, total {total}"
            );
        }
    }

    #[test]
    fn progress_reports_completed_notes_and_model_states() {
        assert!(model_progress(&ModelStatus::Ready).contains("离线"));
        assert!(model_progress(&ModelStatus::Failed("disk full".into())).contains("disk full"));
        assert!(index_progress(&SemanticPhase::Indexing { done: 4, total: 9 }).contains("4 / 9"));
        let ready = index_progress(&SemanticPhase::Ready { notes: 8, chunks: 17 });
        assert!(ready.contains("8 篇") && ready.contains("17"), "{ready}");
        assert!(index_progress(&SemanticPhase::WaitingForIdle).contains("空闲"));
    }
}
