use std::collections::HashMap;

use aero_core::{CalloutKind, Fold};
use gpui_kit::assets::IconName;
use gpui_kit::base::text::{MarkdownNode, TextView, TextViewStyle, markdown_ast};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

#[derive(Clone, Debug)]
struct Callout {
    kind: CalloutKind,
    title: Option<String>,
    fold: Fold,
    body: String,
    offset: usize,
}

fn parse_callout(source: &str, ancestor_quotes: usize, offset: usize) -> Option<Callout> {
    let mut lines = source.lines();
    let header = lines.next()?.strip_prefix('>')?.trim_start();
    if !header.starts_with("[!") {
        return None;
    }
    let (kind, fold, title, _) = aero_core::parse::callout_header(header)?;
    let body = lines
        .map(|mut line| {
            // 同一层引用的 > 后空格可逐行变化，不能按标题列宽截取。
            for _ in 0..=ancestor_quotes {
                let Some(rest) = line.trim_start().strip_prefix('>') else { break };
                line = rest.strip_prefix([' ', '\t']).unwrap_or(rest);
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(Callout { kind, title, fold, body, offset })
}

/// `origin` supplies the source note for PDF and nested note embeds.
/// `block` still belongs to the host editor and identifies its interactive elements.
#[derive(Clone)]
pub(super) struct PreviewContext {
    pub(super) state: Entity<PreviewState>,
    pub(super) editor: Entity<super::Editor>,
    pub(super) block: aero_core::BlockId,
    pub(super) reveal: u64,
    pub(super) origin: Option<aero_core::WorkspacePath>,
}

#[derive(Clone, Default)]
struct EmbedStack {
    depth: u8,
    chain: Vec<(aero_core::WorkspacePath, Option<String>)>,
}

pub(super) fn markdown(
    id: SharedString,
    text: SharedString,
    style: TextViewStyle,
    preview: PreviewContext,
) -> TextView {
    markdown_nested(id, text, style, preview, EmbedStack::default())
}

fn markdown_nested(
    id: SharedString,
    text: SharedString,
    style: TextViewStyle,
    preview: PreviewContext,
    stack: EmbedStack,
) -> TextView {
    let editor = preview.editor.clone();
    let block = preview.block;
    let rich_editor = editor.clone();
    let rich_origin = preview.origin.clone();
    let link_origin = preview.origin.clone();
    let embed_preview = preview.clone();
    let callout_stack = stack.clone();
    let embed_style = style.clone();
    let embed_id = id.clone();
    let highlight_editor = editor.clone();
    let highlight_style = style.clone();
    let highlight_id = id.clone();
    let image_editor = editor.clone();
    let image_style = style.clone();
    let image_id = id.clone();
    let file_chip_editor = editor.clone();
    let card_editor = editor.clone();
    with_links(TextView::markdown(id.clone(), text), &editor)
        .style(style.clone())
        .selectable(false)
        .markdown_block_parser(|node, cx| {
            if !matches!(node, markdown_ast::Node::Paragraph(_)) {
                return None;
            }
            let source = cx.node_source(node)?;
            let card = aero_core::rich_content::link_card(source)?;
            Some(MarkdownNode::new("link-card", card).markdown(source.to_owned()))
        })
        .markdown_block_renderer("link-card", move |node, _, cx| {
            let card = node.data::<aero_core::rich_content::LinkCard>().expect("link card parser data");
            render_link_card(card, &card_editor, cx)
        })
        .markdown_block_parser(|node, cx| {
            let source = cx.node_source(node)?;
            let is_pdf = matches!(node, markdown_ast::Node::Paragraph(_))
                && aero_core::rich_content::pdf_embed(source).is_some();
            let rendered = if is_pdf {
                source.to_owned()
            } else if let markdown_ast::Node::Code(code) = node
                && code.lang.as_deref() == Some("mermaid")
            {
                // AST 的代码正文已去掉祖先引用 / 列表前缀；直接解析原始切片会把 > 当成图表源码。
                let fence: String =
                    source.trim_start().chars().take_while(|c| matches!(c, '`' | '~')).collect();
                format!("{fence}mermaid\n{}\n{fence}", code.value)
            } else {
                return None;
            };
            Some(MarkdownNode::new("rich-content", (is_pdf, rendered)).markdown(source.to_owned()))
        })
        .markdown_block_renderer("rich-content", move |node, _, cx| {
            let (pdf, source) = node.data::<(bool, String)>().expect("rich content parser data");
            rich_editor.update(cx, |editor, cx| {
                if *pdf {
                    editor.render_pdf(source, block, rich_origin.as_ref(), false, cx)
                } else {
                    editor.render_diagram(source, block, false, cx)
                }
            })
        })
        .markdown_block_parser(|node, cx| {
            if !matches!(node, markdown_ast::Node::Paragraph(_)) {
                return None;
            }
            let source = cx.node_source(node)?;
            let chip = file_chip(source)?;
            Some(MarkdownNode::new("file-chip", chip).markdown(source.to_owned()))
        })
        .markdown_block_renderer("file-chip", move |node, _, cx| {
            let (label, path, fragment) =
                node.data::<(String, String, Option<String>)>().expect("file chip data");
            render_file_chip(label, path, fragment.clone(), &file_chip_editor, cx)
        })
        .markdown_block_parser(|node, cx| {
            if !matches!(node, markdown_ast::Node::Paragraph(_)) {
                return None;
            }
            let source = cx.node_source(node)?;
            let embeds = image_row(source)?;
            Some(
                MarkdownNode::new("image", (node.position()?.start.offset, embeds))
                    .markdown(source.to_owned()),
            )
        })
        .markdown_block_renderer("image", move |node, window, cx| {
            let (offset, embeds) = node.data::<(usize, Vec<ImageEmbed>)>().expect("image parser data");
            let id: SharedString = format!("{image_id}-image-{offset}").into();
            render_images(id, embeds, &image_style, &image_editor, block, window, cx)
        })
        .markdown_block_parser(|node, cx| {
            if !matches!(node, markdown_ast::Node::Paragraph(_)) {
                return None;
            }
            let source = cx.node_source(node)?;
            let embed = note_embed(source)?;
            Some(
                MarkdownNode::new("note-embed", (node.position()?.start.offset, embed))
                    .markdown(source.to_owned()),
            )
        })
        .markdown_block_renderer("note-embed", move |node, _, cx| {
            let (offset, embed) = node.data::<(usize, NoteEmbed)>().expect("note embed parser data");
            let id: SharedString = format!("{embed_id}-embed-{offset}").into();
            render_note_embed(id, embed, &embed_style, &embed_preview, &stack, cx)
        })
        .markdown_block_parser(|node, cx| {
            if !matches!(node, markdown_ast::Node::Blockquote(_)) {
                return None;
            }
            let pos = node.position()?;
            let source = cx.node_source(node)?;
            let prefix = cx.source()[..pos.start.offset].rsplit('\n').next().unwrap_or("");
            let ancestor_quotes = prefix.bytes().filter(|&b| b == b'>').count();
            let callout = parse_callout(source, ancestor_quotes, pos.start.offset)?;
            Some(MarkdownNode::new("callout", callout).markdown(source.to_owned()))
        })
        .markdown_block_renderer("callout", move |node, _, cx| {
            let callout = node.data::<Callout>().expect("callout parser data");
            let id: SharedString = format!("{id}-callout-{}", callout.offset).into();
            render_callout(id, callout, style.clone(), &preview, &callout_stack, cx)
        })
        .markdown_block_parser(|node, cx| {
            if !matches!(
                node,
                markdown_ast::Node::Paragraph(_)
                    | markdown_ast::Node::Heading(_)
                    | markdown_ast::Node::Table(_)
            ) {
                return None;
            }
            let pos = node.position()?;
            let preview = aero_core::highlight::preview(cx.source(), pos.start.offset..pos.end.offset)?;
            Some(
                MarkdownNode::new("highlight", (pos.start.offset, preview))
                    .markdown(cx.node_source(node)?.to_owned()),
            )
        })
        .markdown_block_renderer("highlight", move |node, window, cx| {
            let (offset, preview) =
                node.data::<(usize, aero_core::highlight::Preview)>().expect("highlight parser data");
            let id: SharedString = format!("{highlight_id}-highlight-{offset}").into();
            match preview {
                aero_core::highlight::Preview::Html(html) => {
                    highlight_html(id, html, &highlight_style, &highlight_editor, window, cx)
                        .into_any_element()
                }
                aero_core::highlight::Preview::Table { alignments, rows } => {
                    highlight_table(id, alignments, rows, &highlight_style, &highlight_editor, window, cx)
                }
            }
        })
        .on_link_click(move |url, event, window, cx| match link_click(url, event) {
            LinkClick::Ignore => {}
            LinkClick::External => {
                editor.update(cx, |editor, cx| editor.open_external_link(url, window, cx));
            }
            LinkClick::Note { target, fragment } => editor.update(cx, |editor, cx| {
                editor.follow_note(target, fragment, link_origin.as_ref(), window, cx);
            }),
            LinkClick::Workspace { path, fragment } => editor.update(cx, |_, cx| {
                cx.emit(super::EditorEvent::WorkspaceLink { path, fragment });
            }),
        })
        .w_full()
}

/// 图片嵌入块（`ui_design.md` 5.6）：`![[x.png]]` / `![[x.png|400]]`。
/// 一段里可以连续放多张，它们并排，并按宽度比例分掉这一行。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ImageEmbed {
    target: String,
    /// `|400` 的显示宽度；在并排时当作相对宽度
    width: Option<u32>,
    /// 在整段源码里的字节区间
    range: std::ops::Range<usize>,
    source: String,
}

/// 正文列宽内的默认显示宽度（正文列 720，两侧留白）。
const IMAGE_WIDTH: u32 = 680;

/// 改这一段里第 `index` 张图的 `|宽度`。一段可以有多张图。
pub(super) fn image_source_set_width(source: &str, index: usize, width: u32) -> Option<String> {
    let row = image_row(source)?;
    let embed = row.get(index)?;
    let target = aero_core::links::escape_target(&embed.target)?;
    let mut out = source.to_owned();
    out.replace_range(embed.range.clone(), &format!("![[{target}|{width}]]"));
    Some(out)
}

/// 整段只有图片嵌入（空白隔开）时才当图片块；和文字混在一起仍按源码显示。
fn image_row(source: &str) -> Option<Vec<ImageEmbed>> {
    let lead = source.len() - source.trim_start().len();
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    let embeds = aero_core::links::scan_embeds(trimmed);
    if embeds.is_empty() {
        return None;
    }
    let mut at = 0;
    let mut row = Vec::with_capacity(embeds.len());
    for embed in embeds {
        if embed.range.start < at || !trimmed[at..embed.range.start].chars().all(char::is_whitespace) {
            return None;
        }
        if embed.fragment.is_some()
            || aero_core::attachments::Kind::for_path(&embed.target)
                != Some(aero_core::attachments::Kind::Image)
        {
            return None;
        }
        let start = lead + embed.range.start;
        let end = lead + embed.range.end;
        row.push(ImageEmbed {
            target: embed.target.clone(),
            width: embed.parameter.as_deref().and_then(|p| p.trim().parse().ok()),
            range: start..end,
            source: source[start..end].to_owned(),
        });
        at = embed.range.end;
    }
    trimmed[at..].chars().all(char::is_whitespace).then_some(row)
}

pub(super) fn is_image_embed(source: &str) -> bool {
    image_row(source).is_some()
}

pub(super) fn is_note_embed(source: &str) -> bool {
    note_embed(source).is_some()
}

/// 笔记 / 章节 / 块嵌入（`ui_design.md` 5.6）：`![[笔记]]`、`![[笔记#章节]]`、`![[笔记#^块]]`。
#[derive(Clone, Debug, PartialEq, Eq)]
struct NoteEmbed {
    target: String,
    fragment: Option<String>,
    source: String,
}

/// 只匹配独占段落的笔记嵌入。图片、PDF 等附件由各自的渲染器处理。
fn note_embed(source: &str) -> Option<NoteEmbed> {
    let trimmed = aero_core::parse::paragraph_body(source.trim());
    let embeds = aero_core::links::scan_embeds(trimmed);
    let [embed] = embeds.as_slice() else { return None };
    if embed.range != (0..trimmed.len()) || aero_core::attachments::Kind::for_path(&embed.target).is_some() {
        return None;
    }
    Some(NoteEmbed {
        target: embed.target.clone(),
        fragment: embed.fragment.clone(),
        source: trimmed.to_owned(),
    })
}

/// 只读渲染：左侧竖线 + 来源标题，内容用同一套渲染器画（嵌入里的表格、callout、图片都照常）。
fn render_note_embed(
    id: SharedString,
    embed: &NoteEmbed,
    style: &TextViewStyle,
    preview: &PreviewContext,
    stack: &EmbedStack,
    cx: &mut App,
) -> AnyElement {
    use super::embeds_ui::EmbedView;

    let editor = &preview.editor;
    let origin = preview.origin.as_ref();
    let theme = cx.theme();
    let selector = {
        let (target, fragment) = (embed.target.clone(), embed.fragment.clone());
        move || match &fragment {
            Some(f) => format!("embed-{target}#{f}"),
            None => format!("embed-{target}"),
        }
    };
    let source = editor.read(cx);
    let resolution = source.resolve_reference(&embed.target, embed.fragment.as_deref(), origin);
    if let Some(aero_core::links::Resolution::Resolved { path, fragment }) = &resolution {
        let anchor = source.reference_anchor(path, fragment);
        let cycle = stack.chain.iter().any(|(p, f)| p == path && *f == anchor);
        if cycle || stack.depth >= super::embeds_ui::EMBED_DEPTH {
            let reason =
                if cycle { "同步引用形成循环" } else { "同步引用已达到 3 跳展开上限" };
            return match source.continuation(path, fragment.as_deref()) {
                Some(Ok(label)) => v_flex()
                    .id(id)
                    .debug_selector(move || if cycle { "embed-cycle".into() } else { "embed-depth".into() })
                    .border_l_3()
                    .border_color(theme.border)
                    .pl_3()
                    .gap_1()
                    .child(div().text_xs().text_color(theme.muted_foreground).child(reason))
                    .child(
                        div()
                            .id("continue")
                            .debug_selector(move || {
                                if cycle { "embed-cycle-link".into() } else { "embed-depth-link".into() }
                            })
                            .cursor_pointer()
                            .text_color(theme.link)
                            .child(match fragment {
                                Some(anchor) => format!("继续前往原文 · {label} › {anchor}"),
                                None => format!("继续前往原文 · {label}"),
                            })
                            .on_click(open_source(editor, path.clone(), fragment.clone())),
                    )
                    .into_any_element(),
                Some(Err(error)) => {
                    embed_source(id, &format!("{} · {error}", embed.source), cx).into_any_element()
                }
                None => embed_source(id, &format!("{} · 正在载入…", embed.source), cx).into_any_element(),
            };
        }
    }
    let view = if stack.depth >= super::embeds_ui::EMBED_DEPTH {
        match resolution {
            Some(aero_core::links::Resolution::Ambiguous { .. }) => {
                EmbedView::Failed("同步来源身份有歧义".into())
            }
            Some(aero_core::links::Resolution::Unresolved) => EmbedView::Failed("找不到同步来源".into()),
            _ => EmbedView::Loading,
        }
    } else {
        source
            .live_embed(&embed.target, embed.fragment.as_deref(), origin, cx)
            .unwrap_or_else(|| source.embed_view_from(&embed.target, embed.fragment.as_deref(), origin))
    };
    let body: AnyElement = match view {
        EmbedView::Loading => {
            div().text_xs().text_color(theme.muted_foreground).child("正在载入…").into_any_element()
        }
        EmbedView::Failed(error) => v_flex()
            .gap_1()
            .child(embed_source(format!("{id}-source").into(), &embed.source, cx))
            .child(
                div()
                    .debug_selector(|| "embed-error".to_owned())
                    .text_xs()
                    .text_color(theme.danger)
                    .child(error),
            )
            .into_any_element(),
        EmbedView::Ready { path, fragment, title, source } => {
            let mut chain = stack.chain.clone();
            chain.push((path.clone(), editor.read(cx).reference_anchor(&path, &fragment)));
            let conflict = editor.read(cx).source_conflict(&path, cx);
            let click = open_source(editor, path.clone(), fragment.clone());
            let label = match &fragment {
                Some(f) if !f.is_empty() => format!("{title} › {f}"),
                _ => title,
            };
            let content = markdown_nested(
                format!("{id}-body").into(),
                editor.read(cx).navigation_markdown(&source, Some(&path)).into(),
                style.clone(),
                PreviewContext {
                    state: editor.read(cx).preview.clone(),
                    origin: Some(path),
                    reveal: 0,
                    ..preview.clone()
                },
                EmbedStack { depth: stack.depth + 1, chain },
            );
            v_flex()
                .id(id.clone())
                .gap_1()
                .cursor_pointer()
                .on_click(click)
                .child(div().text_xs().text_color(theme.muted_foreground).child(label))
                .when(conflict, |el| {
                    el.child(
                        div()
                            .debug_selector(|| "embed-source-conflict".into())
                            .text_xs()
                            .text_color(theme.warning)
                            .child("来源有外部修改冲突，正在显示当前编辑内容"),
                    )
                })
                .child(content)
                .into_any_element()
        }
    };
    div()
        .w_full()
        .pb(rems(0.5))
        .child(
            v_flex()
                .debug_selector(selector)
                .w_full()
                .min_w_0()
                .border_l_3()
                .border_color(theme.border)
                .pl_3()
                .child(body),
        )
        .into_any_element()
}

fn open_source(
    editor: &Entity<super::Editor>,
    path: aero_core::WorkspacePath,
    fragment: Option<String>,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let editor = editor.clone();
    move |event, _, cx| {
        if !event.is_right_click() {
            cx.stop_propagation();
            editor.update(cx, |_, cx| {
                cx.emit(super::EditorEvent::OpenNoteFragment {
                    path: path.clone(),
                    fragment: fragment.clone(),
                })
            });
        }
    }
}

/// 渲染不了就显示源码：内容永不丢失。
fn embed_source(id: SharedString, source: &str, cx: &App) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(px(13.))
        .text_color(cx.theme().muted_foreground)
        .child(source.to_owned())
}

/// 一段里的图片。一张时按自身宽度；多张并排，按 `|宽度` 或原图宽度的比例分掉行宽。
fn render_images(
    id: SharedString,
    embeds: &[ImageEmbed],
    style: &TextViewStyle,
    editor: &Entity<super::Editor>,
    block: aero_core::BlockId,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if embeds.len() <= 1 {
        let Some(embed) = embeds.first() else {
            return div().into_any_element();
        };
        let placement = ImagePlacement { block, index: 0, slot: None };
        return render_image(id, embed, placement, style, editor, window, cx);
    }
    let slots = image_row_slots(embeds, editor, block, window, cx);
    h_flex()
        .w_full()
        .gap(px(8.))
        .items_start()
        .pb(rems(0.5))
        .children(embeds.iter().zip(slots).enumerate().map(|(index, (embed, slot))| {
            div().w(px(slot)).flex_shrink(1.).min_w(px(0.)).child(render_image(
                SharedString::from(format!("{id}-{index}")),
                embed,
                ImagePlacement { block, index, slot: Some(slot) },
                style,
                editor,
                window,
                cx,
            ))
        }))
        .into_any_element()
}

/// 并排时每张图分到的宽度。比例来自 `|宽度`，没有就用原图像素宽；拖动中的那张用实时宽度。
fn image_row_slots(
    embeds: &[ImageEmbed],
    editor: &Entity<super::Editor>,
    block: aero_core::BlockId,
    window: &Window,
    cx: &mut App,
) -> Vec<f32> {
    let n = embeds.len().max(1) as f32;
    let gap = 8. * (embeds.len().saturating_sub(1) as f32);
    let inner = (IMAGE_WIDTH as f32 - gap).max(48. * n);
    let weights: Vec<f32> = embeds
        .iter()
        .enumerate()
        .map(|(index, embed)| {
            editor.read(cx).image_drag_width(block, index).unwrap_or_else(|| {
                embed
                    .width
                    .map(|width| width as f32)
                    .or_else(|| image_natural_width(editor, embed, window, cx))
                    .unwrap_or(inner / n)
                    .max(1.)
            })
        })
        .collect();
    let sum = weights.iter().sum::<f32>().max(1.);
    weights.into_iter().map(|weight| inner * weight / sum).collect()
}

fn image_natural_width(
    editor: &Entity<super::Editor>,
    embed: &ImageEmbed,
    window: &Window,
    cx: &mut App,
) -> Option<f32> {
    use crate::render::{Attachment, State};
    let (path, service) = {
        let editor = editor.read(cx);
        (editor.path.clone(), editor.images.clone()?)
    };
    let scale = window.scale_factor();
    let state = service.update(cx, |service, cx| match service.attachment(&embed.target, &path, cx) {
        Attachment::Found(file) => service.image(file, IMAGE_WIDTH, scale, cx),
        _ => State::Pending { pixels: None },
    });
    match state {
        State::Ready { pixels, .. } => Some(pixels.width as f32 / scale),
        _ => None,
    }
}

struct ImagePlacement {
    block: aero_core::BlockId,
    index: usize,
    /// 并排图片分到的宽度。单独一张时按原图尺寸，受默认行宽约束。
    slot: Option<f32>,
}

/// 根据附件状态显示位图、占位或可重试的错误。
fn render_image(
    id: SharedString,
    embed: &ImageEmbed,
    placement: ImagePlacement,
    style: &TextViewStyle,
    editor: &Entity<super::Editor>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    use crate::render::{Attachment, State};

    let ImagePlacement { block, index, slot } = placement;
    let (source, service) = {
        let editor = editor.read(cx);
        (editor.path.clone(), editor.images.clone())
    };
    // 没接渲染服务（无 workspace 的测试上下文）时退回源码，不是错误
    let Some(service) = service else { return image_source(id, embed, style, cx) };
    let width = embed.width.unwrap_or(IMAGE_WIDTH).clamp(24, 4096);
    let scale = window.scale_factor();
    let state = service.update(cx, |service, cx| match service.attachment(&embed.target, &source, cx) {
        Attachment::Loading => State::Pending { pixels: None },
        Attachment::Found(file) => service.image(file, width, scale, cx),
        Attachment::Missing => State::Failed(format!("找不到附件 {}", embed.target).into()),
        Attachment::Ambiguous => {
            State::Failed(format!("有多个同名附件 {}，请写出所在目录", embed.target).into())
        }
    });
    let selector = {
        let target = embed.target.clone();
        move || format!("image-{target}")
    };
    let placeholder_selector = {
        let target = embed.target.clone();
        move || format!("image-placeholder-{target}")
    };
    match state {
        State::Ready { image, pixels, .. } => {
            let natural = pixels.width as f32 / scale;
            let aspect = pixels.height as f32 / pixels.width.max(1) as f32;
            // 并排时用分到的宽度。单独一张：拖动中用实时宽度，否则不放大超过原图。
            let logical = slot.unwrap_or_else(|| {
                editor.read(cx).image_drag_width(block, index).unwrap_or_else(|| natural.min(width as f32))
            });
            let height = logical * aspect;
            let click = image_click(editor, block, index, embed.target.clone());
            let selected = editor.read(cx).selected_image_index(block) == Some(index);
            let resizing = editor.read(cx).image_drag_width(block, index).is_some();
            let max_width = if slot.is_some() { IMAGE_WIDTH as f32 } else { natural.max(logical) };
            let frame = cx.theme().selection;
            let tile = div()
                .relative()
                .w(px(logical))
                .h(px(height))
                .max_w_full()
                .child(
                    div()
                        .id(id.clone())
                        .debug_selector(selector)
                        .size_full()
                        .overflow_hidden()
                        .rounded(px(6.))
                        .when(selected || resizing, |el| el.border_1().border_color(frame))
                        .cursor_pointer()
                        .on_click(click)
                        .child(img(ImageSource::Render(image)).size_full()),
                )
                .when(selected || resizing, |el| {
                    el.child(image_resize_chrome(editor, block, index, logical, max_width, aspect, cx))
                });
            if slot.is_some() {
                tile.into_any_element()
            } else {
                v_flex().w_full().gap_1().pb(rems(0.5)).child(tile).into_any_element()
            }
        }
        // 首帧占位用上次已知比例，渲染完成后替换，列表不抖动
        State::Pending { pixels } => {
            let logical = slot.unwrap_or_else(|| (width as f32).min(IMAGE_WIDTH as f32));
            let ratio = pixels.map_or(0.5625, |p| p.height as f32 / p.width.max(1) as f32);
            div()
                .w_full()
                .pb(rems(0.5))
                .child(
                    div()
                        .debug_selector(placeholder_selector)
                        .w(px(logical))
                        .h(px(logical * ratio))
                        .max_w_full()
                        .rounded(px(6.))
                        .bg(cx.theme().muted),
                )
                .into_any_element()
        }
        State::Failed(error) => {
            let service = service.clone();
            v_flex()
                .w_full()
                .gap_1()
                .pb(rems(0.5))
                .child(image_source(format!("{id}-source").into(), embed, style, cx))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .debug_selector(|| "image-error".to_owned())
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(error),
                        )
                        .child(
                            div()
                                .debug_selector(|| "image-retry".to_owned())
                                // 不让点击冒泡成"进编辑态"：那会把整块换成源码输入框
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(Button::new("image-retry").ghost().xsmall().label("重试").on_click(
                                    move |_, _, cx| {
                                        cx.stop_propagation();
                                        service.update(cx, |service, cx| service.retry(cx));
                                    },
                                )),
                        ),
                )
                .into_any_element()
        }
    }
}

const IMAGE_RESIZE_MIN: f32 = 48.;

struct ResizeGhost;

impl Render for ResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// 选中后的四角手柄和实时尺寸。拖动只改显示宽度，高度按原图比例跟着变，松手写回 `|宽度`。
fn image_resize_chrome(
    editor: &Entity<super::Editor>,
    block: aero_core::BlockId,
    index: usize,
    logical: f32,
    max_width: f32,
    aspect: f32,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let frame = theme.selection;
    let max_width = max_width.max(logical).max(1.);
    let min_width = IMAGE_RESIZE_MIN.min(max_width);
    // 变体名字才是箭头方向：左上↔右下、左下↔右上。注释里的 nwse/nesw 写反了。
    let corners = [
        ("nw", false, false, CursorStyle::ResizeUpLeftDownRight),
        ("ne", true, false, CursorStyle::ResizeUpRightDownLeft),
        ("sw", false, true, CursorStyle::ResizeUpRightDownLeft),
        ("se", true, true, CursorStyle::ResizeUpLeftDownRight),
    ];
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom_0()
        .child(
            div()
                .absolute()
                .bottom(px(8.))
                .right(px(8.))
                .debug_selector(|| "image-size".into())
                .px(px(6.))
                .py(px(2.))
                .rounded(px(4.))
                .bg(theme.foreground.opacity(0.82))
                .text_color(theme.background)
                .text_size(px(12.))
                .line_height(relative(1.3))
                .child(format!(
                    "{} × {}",
                    logical.round().max(1.) as u32,
                    (logical * aspect).round().max(1.) as u32
                )),
        )
        .children(corners.map(|(name, east, bottom, cursor)| {
            let editor = editor.clone();
            let drag = super::images_ui::ImageResizeDrag {
                block,
                index,
                east,
                start_width: logical,
                min_width,
                max_width,
            };
            div()
                .id(SharedString::from(format!("image-resize-{name}-{}", block.0)))
                .debug_selector(move || format!("image-resize-{name}"))
                .absolute()
                .size(px(16.))
                .when(east, |el| el.right(px(-8.)))
                .when(!east, |el| el.left(px(-8.)))
                .when(bottom, |el| el.bottom(px(-8.)))
                .when(!bottom, |el| el.top(px(-8.)))
                .flex()
                .items_center()
                .justify_center()
                .cursor(cursor)
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                })
                .on_drag(drag, move |drag, _, window, cx| {
                    let x = window.mouse_position().x;
                    editor.update(cx, |editor, cx| editor.start_image_resize(drag, x, cx));
                    cx.new(|_| ResizeGhost)
                })
                .child(div().size(px(8.)).rounded(px(4.)).bg(frame).border_1().border_color(theme.background))
        }))
        .into_any_element()
}

/// 单击选中这一块，双击全屏看图。
fn image_click(
    editor: &Entity<super::Editor>,
    block: aero_core::BlockId,
    index: usize,
    target: String,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let editor = editor.clone();
    move |event: &ClickEvent, window, cx| {
        if event.is_right_click() {
            return;
        }
        let double = matches!(event, ClickEvent::Mouse(click) if click.down.click_count >= 2);
        cx.stop_propagation();
        let target = target.clone();
        editor.update(cx, |editor, cx| {
            if double {
                editor.open_image_viewer(target, window, cx);
            } else {
                editor.select_image(block, index, window, cx);
            }
        });
    }
}

/// 渲染不了就显示源码：内容永不丢失，也不写回文件。
fn image_source(id: SharedString, embed: &ImageEmbed, style: &TextViewStyle, cx: &App) -> AnyElement {
    let _ = style;
    div()
        .id(id)
        .debug_selector({
            let target = embed.target.clone();
            move || format!("image-source-{target}")
        })
        .w_full()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(px(13.))
        .text_color(cx.theme().muted_foreground)
        .child(embed.source.clone())
        .into_any_element()
}

fn render_link_card(
    card: &aero_core::rich_content::LinkCard,
    editor: &Entity<super::Editor>,
    cx: &App,
) -> AnyElement {
    let url = card.url.clone();
    let selector = format!("link-card:{url}");
    let editor = editor.clone();
    let hover = cx.theme().list_hover;
    h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .w_full()
        .min_w_0()
        .gap_3()
        .p_3()
        .items_center()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .cursor_pointer()
        .hover(move |el| el.bg(hover))
        .child(Icon::new(IconName::FileText).size(px(24.)).text_color(cx.theme().muted_foreground))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(card.site.clone()))
                .child(div().text_xs().text_color(cx.theme().info).truncate().child(card.url.clone()))
                .child(
                    div().text_xs().text_color(cx.theme().muted_foreground).child("网页链接 · 不自动联网"),
                ),
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            if link_click(&url, event) == LinkClick::External {
                editor.update(cx, |editor, cx| editor.open_external_link(&url, window, cx));
            }
        })
        .into_any_element()
}

fn with_links(view: TextView, editor: &Entity<super::Editor>) -> TextView {
    let style_editor = editor.clone();
    let hover_editor = editor.clone();
    view.link_style(move |url, cx| style_editor.read(cx).preview_link_style(url, cx)).on_link_hover(
        move |url, entered, bounds, window, cx| {
            hover_editor.update(cx, |editor, cx| editor.hover_link(url, entered, bounds, window, cx));
        },
    )
}

fn highlight_html(
    id: SharedString,
    lines: &[String],
    style: &TextViewStyle,
    editor: &Entity<super::Editor>,
    window: &Window,
    cx: &App,
) -> Div {
    let dark = cx.theme().mode.is_dark();
    let line_height = window.text_style().line_height_in_pixels(window.rem_size());
    v_flex().w_full().items_start().children(lines.iter().enumerate().map(|(ix, html)| {
        let editor = editor.clone();
        // TextView 内部使用 h_full；最小高度放在独立容器，避免换行内容被按一行测量。
        div().min_h(line_height).max_w_full().child(
            with_links(
                TextView::html(
                    SharedString::from(format!("{id}-line-{ix}")),
                    // core 只写颜色类名，色值按 13.3 的 `content.*` 令牌在这里换上
                    crate::colors::paint_html(html, dark),
                ),
                &editor,
            )
            .style(style.clone())
            .selectable(false)
            .on_link_click(move |url, event, window, cx| match link_click(url, event) {
                LinkClick::Ignore => {}
                LinkClick::External => {
                    editor.update(cx, |editor, cx| editor.open_external_link(url, window, cx));
                }
                LinkClick::Note { target, fragment } => editor.update(cx, |_, cx| {
                    cx.emit(super::EditorEvent::LinkClicked { target, fragment });
                }),
                LinkClick::Workspace { path, fragment } => editor.update(cx, |_, cx| {
                    cx.emit(super::EditorEvent::WorkspaceLink { path, fragment });
                }),
            })
            .max_w_full(),
        )
    }))
}

fn highlight_table(
    id: SharedString,
    alignments: &[aero_core::highlight::Alignment],
    rows: &[Vec<aero_core::highlight::Cell>],
    style: &TextViewStyle,
    editor: &Entity<super::Editor>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    use aero_core::highlight::Alignment;
    use gpui_kit::base::{ScrollableMask, StyledExt as _};

    let text_style = window.text_style();
    let font_size = text_style.font_size.to_pixels(window.rem_size());
    let mut widths = vec![48.0_f32; alignments.len()];
    for (row_ix, row) in rows.iter().enumerate() {
        for (ix, cell) in row.iter().enumerate() {
            let mut font = text_style.font();
            if row_ix == 0 {
                font.weight = FontWeight::SEMIBOLD;
            }
            for line in cell.text.lines() {
                let run = TextRun {
                    len: line.len(),
                    font: font.clone(),
                    color: cx.theme().foreground,
                    ..Default::default()
                };
                let width = window.text_system().layout_line(line, font_size, &[run], None).width;
                widths[ix] = widths[ix].max(f32::from(width) + 17.);
            }
        }
    }
    let floors: Vec<f32> = widths.iter().map(|w| (w / 2.).clamp(160., 480.).min(*w)).collect();
    let scroll = window.use_keyed_state(id.clone(), cx, |_, _| ScrollHandle::default()).read(cx).clone();
    let cell_style = style.clone().with_paragraph_gap(rems(0.));
    let track = div().min_w_full().w(px(floors.iter().sum::<f32>() + 2.)).children(
        rows.iter().enumerate().map(|(row_ix, row)| {
            h_flex()
                .w_full()
                .items_stretch()
                .border_color(cx.theme().border)
                .when(row_ix + 1 < rows.len(), |el| el.border_b_1())
                .when(row_ix == 0, |el| {
                    el.bg(cx.theme().muted).font_weight(FontWeight::SEMIBOLD).refine_style(style.table_head())
                })
                .children(row.iter().enumerate().map(|(ix, cell)| {
                    div()
                        .debug_selector(move || format!("highlight-cell-{row_ix}-{ix}"))
                        .flex_basis(px(widths[ix]))
                        .flex_grow(widths[ix])
                        .flex_shrink(1.)
                        .min_w(px(floors[ix]))
                        .overflow_hidden()
                        .px_2()
                        .py_1()
                        .when(ix + 1 < alignments.len(), |el| el.border_r_1().border_color(cx.theme().border))
                        .refine_style(style.table_cell())
                        .child(
                            // GPUI 对齐文字时背景终点不含偏移；用容器对齐自然宽度的文字。
                            highlight_html(
                                format!("{id}-{row_ix}-{ix}").into(),
                                &cell.html,
                                &cell_style,
                                editor,
                                window,
                                cx,
                            )
                            .text_left()
                            .when(matches!(alignments[ix], Alignment::Center), |el| el.items_center())
                            .when(matches!(alignments[ix], Alignment::Right), |el| el.items_end()),
                        )
                }))
        }),
    );
    // HTML 表格解析会跳过空单元格且丢弃 align，容器结构必须保留在原生布局中。
    div()
        .w_full()
        .pb(rems(1.))
        .relative()
        .child(
            div()
                .id(id.clone())
                .debug_selector(|| "highlight-table".to_owned())
                .w_full()
                .border_1()
                .border_color(cx.theme().border)
                .refine_style(style.table())
                .overflow_hidden()
                .track_scroll(&scroll)
                .child(track),
        )
        .child(ScrollableMask::new(Axis::Horizontal, &scroll).id(id))
        .into_any_element()
}

/// 整段只有一个非笔记的 Workspace 内指针时，画成文件图标加名字。
fn file_chip(source: &str) -> Option<(String, String, Option<String>)> {
    let trimmed = source.trim();
    let rest = trimmed.strip_prefix('[')?;
    let (label, rest) = rest.split_once("](")?;
    let url = rest.strip_suffix(')')?;
    if label.is_empty() || rest.len() != url.len() + 1 {
        return None;
    }
    let (path, fragment) = aero_core::links::decode_workspace_url(url)?;
    if path.to_ascii_lowercase().ends_with(".md") {
        return None;
    }
    Some((label.to_owned(), path, fragment))
}

fn render_file_chip(
    label: &str,
    path: &str,
    fragment: Option<String>,
    editor: &Entity<super::Editor>,
    cx: &mut App,
) -> AnyElement {
    let theme = cx.theme();
    let (label, path) = (label.to_owned(), path.to_owned());
    h_flex()
        .id("file-chip")
        .debug_selector(|| "file-chip".to_owned())
        .gap_2()
        .items_center()
        .cursor_pointer()
        .text_color(theme.link)
        .child(Icon::new(IconName::FileText).size(px(16.)).text_color(theme.link))
        .child(label)
        .on_click({
            let editor = editor.clone();
            move |event: &ClickEvent, _, cx| {
                if event.is_right_click() {
                    return;
                }
                cx.stop_propagation();
                let (path, fragment) = (path.clone(), fragment.clone());
                editor.update(cx, |_, cx| cx.emit(super::EditorEvent::WorkspaceLink { path, fragment }));
            }
        })
        .into_any_element()
}

/// 预览里一次链接点击该怎么处理。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum LinkClick {
    /// 右键 / 长按等不算"打开"
    Ignore,
    /// 不是笔记链接或 Workspace 内指针：交给浏览器
    External,
    /// wikilink：已解码的目标与片段，发给工作区解析
    Note { target: String, fragment: Option<String> },
    /// `[[显示名]](相对路径)`
    Workspace { path: String, fragment: Option<String> },
}

/// 与 TextView 无 handler 时的默认判定一致：左键 / 中键 / 键盘 / 非长按触摸才算点击。
/// `aero://note/` 在这里就解码——工作区拿到的是目标与片段，不再二次解析 URL。
pub(super) fn link_click(url: &str, event: &ClickEvent) -> LinkClick {
    let actionable = match event {
        ClickEvent::Mouse(click) => matches!(click.up.button, MouseButton::Left | MouseButton::Middle),
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    };
    if !actionable {
        return LinkClick::Ignore;
    }
    if let Some((path, fragment)) = aero_core::links::decode_workspace_url(url) {
        return LinkClick::Workspace { path, fragment };
    }
    match aero_core::links::decode_note_url(url) {
        Some((target, fragment)) => LinkClick::Note { target, fragment },
        None if url.starts_with(aero_core::links::NOTE_URL_PREFIX) => LinkClick::Ignore,
        None => LinkClick::External,
    }
}

pub(super) fn appearance(kind: &CalloutKind, cx: &App) -> (&'static str, IconName, Hsla) {
    let theme = cx.theme();
    match kind {
        CalloutKind::Note | CalloutKind::Other(_) => ("Note", IconName::Info, theme.info),
        CalloutKind::Tip => ("Tip", IconName::Lightbulb, theme.success),
        CalloutKind::Warning => ("Warning", IconName::TriangleAlert, theme.warning),
        CalloutKind::Danger => ("Danger", IconName::CircleAlert, theme.danger),
        CalloutKind::Info => ("Info", IconName::Info, theme.info),
        CalloutKind::Question => ("Question", IconName::CircleQuestionMark, theme.warning),
        CalloutKind::Example => ("Example", IconName::List, theme.primary),
        CalloutKind::Quote => ("Quote", IconName::Quote, theme.muted_foreground),
    }
}

struct FoldState {
    fold: Fold,
    open: bool,
    reveal: u64,
}

#[derive(Default)]
pub(super) struct PreviewState {
    folds: HashMap<SharedString, FoldState>,
}

fn render_callout(
    id: SharedString,
    callout: &Callout,
    style: TextViewStyle,
    preview: &PreviewContext,
    stack: &EmbedStack,
    cx: &mut App,
) -> AnyElement {
    let state = &preview.state;
    let reveal = preview.reveal;
    let (label, icon, color) = appearance(&callout.kind, cx);
    let title = callout.title.clone().unwrap_or_else(|| label.to_owned());
    let fold = callout.fold;
    let open = state.update(cx, |state, _| {
        let state = state.folds.entry(id.clone()).or_insert(FoldState {
            fold,
            open: fold != Fold::Collapsed,
            reveal: 0,
        });
        if state.fold != fold {
            state.fold = fold;
            state.open = fold != Fold::Collapsed;
        }
        if reveal != 0 && state.reveal != reveal {
            state.reveal = reveal;
            state.open = true;
        }
        fold == Fold::None || state.open
    });
    let toggle_state = state.clone();
    let toggle_id = id.clone();
    let header = h_flex()
        .w_full()
        .gap_2()
        .text_color(color)
        .child(Icon::new(icon).size(px(18.)).flex_none())
        .child(
            div()
                .debug_selector({
                    let title = title.clone();
                    move || format!("callout-title-{title}")
                })
                .flex_1()
                .min_w_0()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.clone()),
        )
        .when(fold != Fold::None, |el| {
            el.child(
                div()
                    .debug_selector({
                        let title = title.clone();
                        move || format!("callout-toggle-{title}")
                    })
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("fold")
                            .ghost()
                            .xsmall()
                            .icon(
                                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                                    .text_color(color),
                            )
                            .tooltip(if open { "折叠" } else { "展开" })
                            .accessibility_label(format!("{} {title}", if open { "折叠" } else { "展开" }))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                toggle_state.update(cx, |state, cx| {
                                    if let Some(fold) = state.folds.get_mut(&toggle_id) {
                                        fold.open = !fold.open;
                                        cx.notify();
                                    }
                                });
                            }),
                    ),
            )
        });
    v_flex()
        .id(id.clone())
        .w_full()
        .min_w_0()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(px(6.))
        .border_l_3()
        .border_color(color)
        .bg(color.opacity(0.08))
        .text_color(cx.theme().foreground)
        .child(header)
        .when(open && !callout.body.is_empty(), |el| {
            el.child(
                div().debug_selector(move || format!("callout-body-{title}")).w_full().min_w_0().child(
                    markdown_nested(
                        format!("{id}-body").into(),
                        preview
                            .editor
                            .read(cx)
                            .navigation_markdown(&callout.body, preview.origin.as_ref())
                            .into(),
                        style,
                        preview.clone(),
                        stack.clone(),
                    ),
                ),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{LinkClick, link_click, parse_callout};
    use aero_core::{BlockKind, CalloutKind, Fold};
    use gpui_kit::{
        ClickEvent, Modifiers, MouseButton, MouseClickEvent, MouseDownEvent, MouseUpEvent, point, px,
    };

    #[test]
    fn callout_body_preserves_markdown_structure_and_lazy_lines() {
        let source = "> [!TiP]+ 标题\r\n> first\r\nlazy continuation\r\n>\r\n>     indented code\r\n>\r\n> - one\r\n>   - two\r\n>\r\n> > [!note] nested\r\n> > text\r\n>\r\n> | A | B |\r\n> | --- | --- |\r\n> | `x` | **y** |";
        let callout = parse_callout(source, 0, 7).unwrap();
        assert_eq!(callout.kind, CalloutKind::Tip);
        assert_eq!(callout.fold, Fold::Expanded);
        assert_eq!(callout.title.as_deref(), Some("标题"));
        assert_eq!(callout.offset, 7);
        assert_eq!(
            callout.body,
            "first\nlazy continuation\n\n    indented code\n\n- one\n  - two\n\n> [!note] nested\n> text\n\n| A | B |\n| --- | --- |\n| `x` | **y** |"
        );
        let parsed = aero_core::parse(&callout.body);
        assert!(parsed.blocks.iter().any(|b| b.kind == BlockKind::CodeBlock));
        assert!(parsed.blocks.iter().any(|b| b.kind == BlockKind::Table));
        assert!(parsed.blocks.iter().any(|b| matches!(b.kind, BlockKind::Callout { .. })));
    }

    #[test]
    fn mixed_quote_spacing_preserves_nested_body() {
        for line in [">>> deeper", "> > > deeper", ">> > deeper", "> >> deeper"] {
            let source = format!("> [!note] Nested\n{line}");
            let callout = parse_callout(&source, 1, 2).unwrap();
            assert_eq!(callout.body, "> deeper", "{line}");
        }
    }

    #[test]
    fn nested_quote_prefixes_are_removed_once() {
        let callout =
            parse_callout("> [!note]\n> > body\n> >\n> >     code\n> > > ordinary quote", 1, 2).unwrap();
        assert_eq!(callout.body, "body\n\n    code\n> ordinary quote");
        for source in ["> quote", "> [!note]x", "> [!]", "> [!note2]", "> > [!note]", "> \\[!note]"] {
            assert!(parse_callout(source, 0, 0).is_none(), "{source}");
        }
    }

    fn mouse_click(button: MouseButton) -> ClickEvent {
        let position = point(px(0.), px(0.));
        let modifiers = Modifiers::default();
        ClickEvent::Mouse(MouseClickEvent {
            down: MouseDownEvent { button, position, modifiers, click_count: 1, first_mouse: false },
            up: MouseUpEvent { button, position, modifiers, click_count: 1 },
        })
    }

    /// 预览发给工作区的必须是 `to_markdown` 生成的 URL 解码后的目标与片段（两端共用 links 模块，不能各解析一套）。
    #[test]
    fn link_click_decodes_note_urls_and_passes_external_ones_through() {
        let url = aero_core::links::encode_note_url("rust/cargo", Some("安装"));
        assert_eq!(
            link_click(&url, &mouse_click(MouseButton::Left)),
            LinkClick::Note { target: "rust/cargo".into(), fragment: Some("安装".into()) }
        );
        assert_eq!(
            link_click(&aero_core::links::encode_note_url("", Some("h")), &mouse_click(MouseButton::Middle)),
            LinkClick::Note { target: String::new(), fragment: Some("h".into()) }
        );
        assert_eq!(link_click("https://example.com", &mouse_click(MouseButton::Left)), LinkClick::External);
        assert_eq!(link_click(&url, &mouse_click(MouseButton::Right)), LinkClick::Ignore);
        assert_eq!(link_click("aero://note/%zz", &mouse_click(MouseButton::Left)), LinkClick::Ignore);
        // 预览渲染出的每个链接都能被原样解回
        let rendered = aero_core::links::to_markdown("见 [[a b|别名]] 与 [[c#d]]");
        for url in ["aero://note/a%20b", "aero://note/c#d"] {
            assert!(rendered.contains(&format!("]({url})")), "{rendered}");
            assert!(matches!(link_click(url, &mouse_click(MouseButton::Left)), LinkClick::Note { .. }));
        }
    }
}
