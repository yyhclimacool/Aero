use super::*;

#[derive(Clone, Copy)]
pub(super) enum Format {
    Markdown,
    Html,
    Json,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Html => "html",
            Self::Json => "json",
        }
    }
}

impl WorkspaceView {
    pub(super) fn on_print_note(&mut self, _: &PrintNote, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open.as_ref().and_then(|open| open.editor()) else { return };
        let (path, source, _) = editor.read(cx).index_snapshot();
        match print_dialog(&source, path.stem()) {
            Ok(true) => {
                window.push_notification(Notification::info("打印任务已提交").title("打印 Markdown"), cx)
            }
            Ok(false) => {}
            Err(error) => window.push_notification(Notification::error(error).title("打印 Markdown"), cx),
        }
    }

    pub(super) fn export_note(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let Some(editor) = open.editor() else { return };
        let (path, source, _) = editor.read(cx).index_snapshot();
        let original = open.workspace.fs_path(&path);
        let suggested = format!("{}-导出.{}", path.stem(), format.extension());
        let directory = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| open.workspace.root().to_path_buf());
        let selected = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let result = match selected.await {
                Ok(Ok(Some(mut target))) => {
                    if target.extension().is_none() {
                        target.set_extension(format.extension());
                    }
                    Some(cx.background_spawn(async move {
                        if target == original || matches!((target.canonicalize(), original.canonicalize()), (Ok(target), Ok(original)) if target == original) {
                            return Err("导出不能覆盖当前笔记，请选择另一个路径。".to_owned());
                        }
                        let content = encode(&path, &source, format)?;
                        let parent = target.parent().ok_or("导出路径没有父目录")?;
                        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
                        use std::io::Write as _;
                        file.write_all(&content).map_err(|error| error.to_string())?;
                        file.persist(&target).map_err(|error| error.to_string())?;
                        Ok(target)
                    }).await)
                }
                Ok(Ok(None)) => None,
                _ => Some(Err("无法打开保存对话框。".into())),
            };
            let _ = this.update_in(cx, |_, window, cx| {
                match result {
                    Some(Ok(path)) => window.push_notification(Notification::info(format!("已导出到 {}", path.display())).title("导出笔记"), cx),
                    Some(Err(error)) => window.push_notification(Notification::error(error).title("导出笔记"), cx),
                    None => {}
                }
            });
        }).detach();
    }
}

fn print_dialog(source: &str, title: &str) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        use objc2::{MainThreadMarker, MainThreadOnly};
        use objc2_app_kit::{NSFont, NSPrintOperation, NSTextView};
        use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
        let main_thread = MainThreadMarker::new().ok_or("打印对话框必须在主线程打开")?;
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(540., 720.));
        let view = NSTextView::initWithFrame(NSTextView::alloc(main_thread), frame);
        view.setString(&NSString::from_str(source));
        view.setFont(NSFont::userFixedPitchFontOfSize(11.).as_deref());
        view.setHorizontallyResizable(false);
        view.setVerticallyResizable(true);
        // 初始 frame 会成为最小尺寸，阻止短文档缩到实际高度。
        view.setMinSize(NSSize::new(0., 0.));
        view.sizeToFit();
        log::debug!(
            "print layout: bytes={} frame={:?} minimum={:?}",
            source.len(),
            view.frame(),
            view.minSize()
        );
        let operation = NSPrintOperation::printOperationWithView(&view);
        operation.setJobTitle(Some(&NSString::from_str(title)));
        operation.setShowsPrintPanel(true);
        operation.setShowsProgressPanel(true);
        Ok(operation.runOperation())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (source, title);
        Err("原生打印目前仅支持 macOS".into())
    }
}

fn encode(path: &WorkspacePath, source: &str, format: Format) -> Result<Vec<u8>, String> {
    let doc = aero_core::Document::from_text(source);
    let title = doc.title_or(path.stem());
    let text = match format {
        Format::Markdown => source.to_owned(),
        Format::Html => {
            let title =
                title.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
            let body = crate::colors::paint_html(&aero_core::highlight::export_html(source), false);
            format!(
                "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>{title}</title></head><body>{body}</body></html>\n"
            )
        }
        Format::Json => {
            let blocks: Vec<_> = doc
                .blocks()
                .iter()
                .map(|(_, block)| {
                    serde_json::json!({
                        "kind": block.kind.tag(),
                        "text": doc.slice(doc.content_range(block)).to_string(),
                    })
                })
                .collect();
            serde_json::to_string_pretty(&serde_json::json!({
                "path": path.as_str(), "title": title, "markdown": source, "blocks": blocks,
            }))
            .map_err(|error| error.to_string())?
        }
    };
    Ok(text.into_bytes())
}
