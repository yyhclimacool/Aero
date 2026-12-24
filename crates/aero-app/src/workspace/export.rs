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
        let workspace = self.open.as_ref().unwrap().workspace.clone();
        let text_system = cx.text_system().clone();
        cx.spawn_in(window, async move |this, cx| {
            let title = path.stem().to_owned();
            let result = cx
                .background_spawn(async move { print_markup(&workspace, &path, &source, text_system) })
                .await;
            let _ = this.update_in(cx, |_, window, cx| {
                match result.and_then(|html| print_dialog(&html, &title)) {
                    Ok(true) => {
                        window.push_notification(Notification::info("打印任务已提交").title("打印笔记"), cx)
                    }
                    Ok(false) => {}
                    Err(error) => window.push_notification(Notification::error(error).title("打印笔记"), cx),
                }
            });
        })
        .detach();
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

pub(super) fn print_markup(
    workspace: &Workspace,
    path: &WorkspacePath,
    source: &str,
    text_system: Arc<TextSystem>,
) -> Result<String, String> {
    use base64::Engine as _;
    let doc = aero_core::Document::from_text(source);
    let mut clean = source.to_owned();
    let mut hidden: Vec<_> = doc
        .blocks()
        .iter()
        .filter_map(|(_, block)| {
            let range = doc.range_of(block);
            if matches!(block.kind, aero_core::BlockKind::Marker | aero_core::BlockKind::FrontMatter) {
                Some(range)
            } else {
                let content = doc.content_range(block);
                (content.end < range.end).then_some(content.end..range.end)
            }
        })
        .collect();
    hidden.sort_by_key(|range| std::cmp::Reverse(range.start));
    for range in hidden {
        if range.end <= clean.len() {
            clean.replace_range(range, "");
        }
    }
    let parsed = aero_core::Document::from_text(&clean);
    let mut media = std::collections::HashMap::new();
    let mut replacements = Vec::new();
    let prefix = format!("aero-print-{}", uuid::Uuid::new_v4());
    let mut budget: usize = 16 * 1024 * 1024;
    let mut add = |range: std::ops::Range<usize>,
                   source: crate::render::Source,
                   bytes: &[u8],
                   label: &str|
     -> Result<(), String> {
        if media.len() >= 128 {
            return Err("打印富内容超过 128 项".into());
        }
        let math = matches!(source, crate::render::Source::Formula { .. });
        let png = crate::render::print_media(source, bytes, text_system.clone())?;
        if png.len() > budget {
            return Err("打印图片超过 16 MiB 预算".into());
        }
        budget -= png.len();
        let width = if math {
            (image::load_from_memory(&png).map_err(|_| "无法读取公式尺寸")?.width() / 2).clamp(1, 480)
        } else {
            480
        };
        let token = format!("{prefix}/{}.png", media.len());
        media.insert(
            token.clone(),
            format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)),
        );
        replacements.push(aero_core::Edit::replace(
            range,
            format!("![{label}](<{token}> \"aero-print-width:{width}\")"),
        ));
        Ok(())
    };
    for (_, block) in parsed.blocks().iter() {
        let range = parsed.content_range(block);
        let local = aero_core::containers::local_source(&parsed, block.id).unwrap_or_default();
        match &block.kind {
            aero_core::BlockKind::MathBlock => {
                let latex = local.trim().trim_start_matches("$$").trim_end_matches("$$").trim().to_owned();
                add(
                    range,
                    crate::render::Source::Formula { latex, display: true, color: 0x111111ff },
                    &[],
                    "公式",
                )?;
            }
            aero_core::BlockKind::CodeFence { .. }
                if aero_core::rich_content::mermaid_source(&local).is_some() =>
            {
                let source = aero_core::rich_content::mermaid_source(&local).expect("validated diagram");
                add(
                    range,
                    crate::render::Source::Diagram { source, dark: false, font: "sans-serif".into() },
                    &[],
                    "图表",
                )?;
            }
            aero_core::BlockKind::Paragraph if aero_core::rich_content::pdf_embed(&local).is_some() => {
                let pdf = aero_core::rich_content::pdf_embed(&local).expect("validated PDF");
                let page = pdf.page?;
                let asset = WorkspacePath::new(&pdf.target).map_err(|error| error.to_string())?;
                let absolute = workspace.fs_path(&asset).canonicalize().map_err(|_| "PDF 附件不存在")?;
                if !absolute.starts_with(workspace.root().canonicalize().map_err(|_| "Workspace 不可读")?)
                    || std::fs::metadata(&absolute).map_err(|_| "PDF 附件不可读")?.len() > 16 * 1024 * 1024
                {
                    return Err("PDF 附件超出打印范围或预算".into());
                }
                let (bytes, _) = workspace.read_bytes(&asset).map_err(|error| error.to_string())?;
                add(range, crate::render::Source::Pdf { path: asset, page }, &bytes, "PDF 页面")?;
            }
            _ => {}
        }
    }
    let mut formulas = aero_core::highlight::inline_formulas(&clean);
    formulas.retain(|formula| {
        !parsed.blocks().iter().any(|(_, block)| {
            let range = parsed.content_range(block);
            matches!(block.kind, aero_core::BlockKind::MathBlock)
                && range.start <= formula.range.start
                && formula.range.end <= range.end
        })
    });
    for formula in formulas {
        add(
            formula.range,
            crate::render::Source::Formula { latex: formula.latex, display: false, color: 0x111111ff },
            &[],
            "公式",
        )?;
    }
    replacements.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
    for edit in replacements {
        clean.replace_range(edit.range, &edit.text);
    }
    let html = aero_core::highlight::export_html(&clean);
    let body = aero_core::html::print_body(&html, |target| {
        if let Some(png) = media.get(target) {
            return Some(png.clone());
        }
        if target.contains(':') || target.starts_with('/') {
            return None;
        }
        let decoded = url::Url::parse("file:///").ok()?.join(target).ok()?.to_file_path().ok()?;
        let target = decoded.strip_prefix("/").ok()?.to_str()?;
        let parent = path.as_str().rsplit_once('/').map_or("", |(parent, _)| parent);
        let candidates = [format!("{parent}/{target}").trim_start_matches('/').to_owned(), target.to_owned()];
        for candidate in candidates {
            let Ok(asset) = WorkspacePath::new(&candidate) else { continue };
            let absolute = workspace.fs_path(&asset);
            let Ok(actual) = absolute.canonicalize() else { continue };
            let Ok(root) = workspace.root().canonicalize() else { continue };
            if !actual.starts_with(root) {
                continue;
            }
            let Ok(size) = std::fs::metadata(&actual).map(|meta| meta.len()) else { continue };
            if size > budget as u64 {
                continue;
            }
            let Ok((bytes, _)) = workspace.read_bytes(&asset) else { continue };
            budget = budget.saturating_sub(bytes.len());
            let Ok(png) = crate::render::print_image(asset, &bytes) else { continue };
            return Some(format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(png)
            ));
        }
        None
    })
    .map_err(|error| error.to_string())?;
    Ok(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>body{{font-family:Helvetica;font-size:12pt;color:#111}}h1{{font-size:24pt}}h2{{font-size:19pt}}h3{{font-size:16pt}}p{{margin-bottom:10pt;line-height:1.4}}pre{{font-family:Menlo;font-size:10pt;white-space:pre-wrap}}table{{border-collapse:collapse;width:100%}}th,td{{border:1px solid #999;padding:6pt}}blockquote{{margin-left:18pt;border-left:2px solid #999;padding-left:10pt}}img{{max-width:480pt}}h1,h2,h3,thead{{page-break-after:avoid}}tr,img{{page-break-inside:avoid}}</style></head><body>{body}</body></html>"
    ))
}

pub(super) enum PrintPart<'a> {
    Html(&'a str),
    Table(Vec<Vec<&'a str>>),
}

pub(super) fn print_parts(mut source: &str) -> Vec<PrintPart<'_>> {
    let mut out = Vec::new();
    while let Some(start) = source.find("<table>") {
        let Some(end) = source[start..].find("</table>").map(|end| start + end) else { break };
        if start > 0 {
            out.push(PrintPart::Html(&source[..start]));
        }
        let rows = source[start + 7..end]
            .split("<tr>")
            .skip(1)
            .filter_map(|row| row.split_once("</tr>").map(|(row, _)| row))
            .map(|mut row| {
                let mut cells = Vec::new();
                while let Some(at) = row.find("<th>").or_else(|| row.find("<td>")) {
                    let close = if row[at..].starts_with("<th>") { "</th>" } else { "</td>" };
                    let Some(end) = row[at + 4..].find(close).map(|end| at + 4 + end) else { break };
                    cells.push(&row[at + 4..end]);
                    row = &row[end + 5..];
                }
                cells
            })
            .collect();
        out.push(PrintPart::Table(rows));
        source = &source[end + 8..];
    }
    if !source.is_empty() {
        out.push(PrintPart::Html(source));
    }
    out
}

#[cfg(target_os = "macos")]
fn attributed_print(
    source: &str,
) -> Result<objc2::rc::Retained<objc2_foundation::NSMutableAttributedString>, String> {
    use objc2::AnyThread as _;
    use objc2_app_kit::{
        NSAttributedStringAppKitDocumentFormats, NSColor, NSMutableParagraphStyle,
        NSParagraphStyleAttributeName, NSTextBlock, NSTextBlockDimension, NSTextBlockLayer,
        NSTextBlockValueType, NSTextTable, NSTextTableBlock, NSTextTableLayoutAlgorithm,
    };
    use objc2_foundation::{
        NSArray, NSAttributedString, NSData, NSMutableAttributedString, NSRange, NSString,
    };
    let result = NSMutableAttributedString::initWithString(
        NSMutableAttributedString::alloc(),
        &NSString::from_str(""),
    );
    let html = |html: &str| {
        let html = format!(
            "<html><head><meta charset=\"utf-8\"><style>body{{font-family:Helvetica;font-size:12pt}}pre,code{{font-family:Menlo;font-size:10pt}}</style></head><body>{html}</body></html>"
        );
        // SAFETY: Only generated, resource-isolated HTML is passed, without an attributes dictionary.
        unsafe {
            NSAttributedString::initWithHTML_documentAttributes(
                NSAttributedString::alloc(),
                &NSData::with_bytes(html.as_bytes()),
                None,
            )
        }
        .ok_or_else(|| "无法生成打印排版".to_owned())
    };
    for part in print_parts(source) {
        match part {
            PrintPart::Html(source) => {
                let part = html(source)?;
                result.appendAttributedString(&part);
            }
            PrintPart::Table(rows) => {
                let columns = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
                let table = NSTextTable::init(NSTextTable::alloc());
                table.setNumberOfColumns(columns);
                table.setLayoutAlgorithm(NSTextTableLayoutAlgorithm::FixedLayoutAlgorithm);
                table.setCollapsesBorders(true);
                table.setValue_type_forDimension(
                    510.,
                    NSTextBlockValueType::AbsoluteValueType,
                    NSTextBlockDimension::Width,
                );
                for (row, cells) in rows.iter().enumerate() {
                    for column in 0..columns {
                        let source = cells.get(column).copied().unwrap_or("");
                        let text = html(&format!(
                            "{}<br>",
                            if row == 0 { format!("<strong>{source}</strong>") } else { source.to_owned() }
                        ))?;
                        let text = NSMutableAttributedString::initWithAttributedString(
                            NSMutableAttributedString::alloc(),
                            &text,
                        );
                        if !text.string().to_string().ends_with('\n') {
                            text.appendAttributedString(&NSAttributedString::initWithString(
                                NSAttributedString::alloc(),
                                &NSString::from_str("\n"),
                            ));
                        }
                        let block =
                            NSTextTableBlock::initWithTable_startingRow_rowSpan_startingColumn_columnSpan(
                                NSTextTableBlock::alloc(),
                                &table,
                                row as isize,
                                1,
                                column as isize,
                                1,
                            );
                        block.setValue_type_forDimension(
                            510. / columns as f64 - 12.,
                            NSTextBlockValueType::AbsoluteValueType,
                            NSTextBlockDimension::Width,
                        );
                        block.setWidth_type_forLayer(
                            6.,
                            NSTextBlockValueType::AbsoluteValueType,
                            NSTextBlockLayer::Padding,
                        );
                        block.setWidth_type_forLayer(
                            0.5,
                            NSTextBlockValueType::AbsoluteValueType,
                            NSTextBlockLayer::Border,
                        );
                        block.setBorderColor(Some(&NSColor::grayColor()));
                        let paragraph = NSMutableParagraphStyle::init(NSMutableParagraphStyle::alloc());
                        let block_ref: &NSTextBlock = &block;
                        paragraph.setTextBlocks(&NSArray::from_slice(&[block_ref]));
                        // SAFETY: The attribute key expects NSParagraphStyle and the range spans this attributed text.
                        unsafe {
                            text.addAttribute_value_range(
                                NSParagraphStyleAttributeName,
                                &paragraph,
                                NSRange::new(0, text.length()),
                            );
                        }
                        result.appendAttributedString(&text);
                    }
                }
                result.appendAttributedString(&NSAttributedString::initWithString(
                    NSAttributedString::alloc(),
                    &NSString::from_str("\n"),
                ));
            }
        }
    }
    Ok(result)
}

fn print_dialog(source: &str, title: &str) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        use objc2::{AnyThread, MainThreadMarker, MainThreadOnly};
        use objc2_app_kit::{
            NSLayoutManager, NSPrintInfo, NSPrintOperation, NSTextContainer, NSTextStorage, NSTextView,
        };
        use objc2_foundation::{NSCopying, NSPoint, NSRect, NSSize, NSString};
        let main_thread = MainThreadMarker::new().ok_or("打印对话框必须在主线程打开")?;
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(540., 720.));
        let attributed = attributed_print(source)?;
        let storage = NSTextStorage::init(NSTextStorage::alloc());
        storage.setAttributedString(&attributed);
        let layout = NSLayoutManager::init(NSLayoutManager::alloc());
        let container =
            NSTextContainer::initWithContainerSize(NSTextContainer::alloc(), NSSize::new(540., 1000000.));
        container.setWidthTracksTextView(true);
        storage.addLayoutManager(&layout);
        layout.addTextContainer(&container);
        let view =
            NSTextView::initWithFrame_textContainer(NSTextView::alloc(main_thread), frame, Some(&container));
        view.setRichText(true);
        view.setEditable(false);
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
        let info = NSPrintInfo::sharedPrintInfo().copy();
        info.setTopMargin(36.);
        info.setBottomMargin(36.);
        info.setLeftMargin(36.);
        info.setRightMargin(36.);
        let operation = NSPrintOperation::printOperationWithView_printInfo(&view, &info);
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
