//! 编辑单位（方案 7.1：光标永远位于某个 Leaf Block 内）。
//!
//! 引用与高亮容器递归到正文叶块；callout、脚注定义和其他 directive 保留原子编辑路径。
//! 列表项的正文段落是单位，列表标记由容器绘制；空项和空容器提供零长度输入占位。

use std::ops::Range;

use aero_core::{Block, BlockId, BlockKind, Document};

/// 一个单位所处的列表上下文，Enter / Backspace 需要它来续行或脱离列表。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListCtx {
    /// 列表项（含子块）的源区间
    pub item_range: Range<usize>,
    /// 在所属 List 里的序号（0 起）
    pub item_index: usize,
    /// 有序列表的起始编号
    pub ordered: Option<u32>,
    pub task: bool,
    /// 任务项是否已勾选；不是任务项时为 `None`
    pub checked: Option<bool>,
    /// 嵌套列表：所属的外层列表项
    pub parent: Option<Box<ListCtx>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub id: BlockId,
    pub kind: BlockKind,
    /// 控件里显示 / 编辑的区间（去掉尾部 `^id` / 属性标记）
    pub range: Range<usize>,
    pub list: Option<ListCtx>,
}

impl Unit {
    /// 这类块在控件里 Enter 应插入换行而不是拆块。
    pub fn enter_inserts_newline(&self) -> bool {
        matches!(
            self.kind,
            BlockKind::CodeFence { .. }
                | BlockKind::CodeBlock
                | BlockKind::MathBlock
                | BlockKind::Table
                | BlockKind::HtmlBlock
                | BlockKind::Raw
                | BlockKind::FrontMatter
                | BlockKind::BlockQuote
                | BlockKind::Callout { .. }
                | BlockKind::FootnoteDefinition { .. }
                | BlockKind::Directive { .. }
        )
    }

    /// 段落 / 标题：可以与相邻段落合并、可以在中间拆开。
    pub fn is_text(&self) -> bool {
        matches!(self.kind, BlockKind::Paragraph | BlockKind::Heading { .. })
    }

    pub(super) fn selection_parts(&self, doc: &Document) -> Vec<(super::presenter::Key, Range<usize>)> {
        use super::presenter::{Key, Part};
        let source = doc.slice(self.range.clone()).to_string();
        match self.kind {
            BlockKind::Table => {
                let prefix = aero_core::containers::continuation(doc, self.id);
                let Some(grid) = super::table::parse_prefixed(&source, &prefix) else { return Vec::new() };
                grid.data_rows()
                    .enumerate()
                    .flat_map(|(row, cells)| {
                        cells.iter().enumerate().map(move |(column, cell)| {
                            (
                                Key { id: self.id, part: Part::Cell(row, column) },
                                self.range.start + cell.start..self.range.start + cell.end,
                            )
                        })
                    })
                    .collect()
            }
            BlockKind::Callout { .. } => {
                let Some(parts) = super::callout_edit_parts(&source) else { return Vec::new() };
                let mut out = vec![(
                    Key { id: self.id, part: Part::CalloutTitle },
                    self.range.start + parts.title.start..self.range.start + parts.title.end,
                )];
                if parts.simple_body && !super::presenter::has_rich_block(&parts.body_text) {
                    out.push((
                        Key { id: self.id, part: Part::CalloutBody },
                        self.range.start + parts.body.start..self.range.start + parts.body.end,
                    ));
                } else if let Some(root) = doc.blocks().find(self.id) {
                    let parent = doc.range_of(root);
                    for (_, child) in doc.blocks().iter().filter(|(_, block)| {
                        let range = doc.range_of(block);
                        block.id != root.id && parent.start <= range.start && range.end <= parent.end
                    }) {
                        let range = doc.content_range(child);
                        let source = doc.slice(range.clone()).to_string();
                        match &child.kind {
                            BlockKind::Paragraph | BlockKind::Heading { .. }
                                if super::Editor::presents_text(&source) =>
                            {
                                out.push((Key { id: self.id, part: Part::Nested(child.id) }, range));
                            }
                            BlockKind::CodeFence { .. } => {
                                let unit = Unit { id: child.id, kind: child.kind.clone(), range, list: None };
                                if let Some(range) = unit.selection_range(doc) {
                                    out.push((Key { id: self.id, part: Part::Nested(child.id) }, range));
                                }
                            }
                            BlockKind::Table => {
                                let prefix = aero_core::containers::continuation(doc, child.id);
                                if let Some(grid) = super::table::parse_prefixed(&source, &prefix) {
                                    for (row, cells) in grid.data_rows().enumerate() {
                                        for (column, cell) in cells.iter().enumerate() {
                                            out.push((
                                                Key {
                                                    id: self.id,
                                                    part: Part::NestedCell(child.id, row, column),
                                                },
                                                range.start + cell.start..range.start + cell.end,
                                            ));
                                        }
                                    }
                                }
                            }
                            BlockKind::Callout { .. } => {
                                if let Some(parts) = super::callout_edit_parts(&source) {
                                    out.push((
                                        Key { id: self.id, part: Part::NestedTitle(child.id) },
                                        range.start + parts.title.start..range.start + parts.title.end,
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                out.sort_by_key(|(_, range)| (range.start, range.end));
                out
            }
            _ => self.selection_range(doc).map(|range| vec![(Key::unit(self.id), range)]).unwrap_or_default(),
        }
    }

    pub(super) fn selection_range(&self, doc: &Document) -> Option<Range<usize>> {
        if self.is_text() {
            return Some(self.range.clone());
        }
        let BlockKind::CodeFence { info } = &self.kind else { return None };
        if info.split_whitespace().next() == Some("mermaid")
            && let Some(source) = aero_core::containers::local_source(doc, self.id)
            && aero_core::rich_content::mermaid_source(&source).is_some()
        {
            return None;
        }
        let source = doc.slice(self.range.clone()).to_string();
        let prefix = aero_core::containers::continuation(doc, self.id);
        let body = super::presenter::fence_body(&source, &prefix)?;
        Some(self.range.start + body.start..self.range.start + body.end)
    }
}

/// 是否把这个块当作一个整体单位（不再深入子块）。
pub fn is_atomic(kind: &BlockKind) -> bool {
    if aero_core::containers::is_editable(kind) {
        return false;
    }
    match kind {
        BlockKind::Marker | BlockKind::List { .. } | BlockKind::ListItem { .. } => false,
        k if !k.is_container() => true,
        BlockKind::BlockQuote
        | BlockKind::Callout { .. }
        | BlockKind::FootnoteDefinition { .. }
        | BlockKind::Directive { .. } => true,
        _ => false,
    }
}

/// 按文档顺序列出全部编辑单位。
pub fn units(doc: &Document) -> Vec<Unit> {
    let mut out = Vec::new();
    walk(doc, &doc.blocks().roots, None, &mut out);
    out
}

fn walk(doc: &Document, blocks: &[Block], list: Option<&ListCtx>, out: &mut Vec<Unit>) {
    for b in blocks {
        match &b.kind {
            BlockKind::Marker | BlockKind::FrontMatter => {}
            BlockKind::List { ordered, start } => {
                let items: Vec<&Block> =
                    b.children.iter().filter(|c| matches!(c.kind, BlockKind::ListItem { .. })).collect();
                for (i, item) in items.iter().enumerate() {
                    let checked = match item.kind {
                        BlockKind::ListItem { task } => task,
                        _ => None,
                    };
                    let ctx = ListCtx {
                        item_range: doc.range_of(item),
                        item_index: i,
                        ordered: ordered.then_some(*start),
                        task: checked.is_some(),
                        checked,
                        parent: list.cloned().map(Box::new),
                    };
                    let content: Vec<&Block> =
                        item.children.iter().filter(|c| c.kind != BlockKind::Marker).collect();
                    if content.is_empty() {
                        let end = ctx.item_range.end;
                        out.push(Unit {
                            id: item.id,
                            kind: item.kind.clone(),
                            range: end..end,
                            list: Some(ctx),
                        });
                    } else {
                        let children: Vec<Block> = content.into_iter().cloned().collect();
                        walk(doc, &children, Some(&ctx), out);
                    }
                }
            }
            BlockKind::ListItem { .. } => {
                // 只会出现在 List 之下，上面已处理
                walk(doc, &b.children, list, out);
            }
            k if is_atomic(k) => {
                out.push(Unit {
                    id: b.id,
                    kind: b.kind.clone(),
                    range: doc.content_range(b),
                    list: list.cloned(),
                });
            }
            _ => {
                if aero_core::containers::is_editable(&b.kind) && b.children.is_empty() {
                    let at = aero_core::containers::placeholder(doc, b);
                    out.push(Unit {
                        id: b.id,
                        kind: BlockKind::Paragraph,
                        range: at..at,
                        list: list.cloned(),
                    });
                } else {
                    walk(doc, &b.children, list, out);
                }
            }
        }
    }
}

/// 包含 `offset` 的单位（闭区间；多个候选取最深 / 最后一个开始的）。
pub fn unit_at(units: &[Unit], offset: usize) -> Option<usize> {
    units.iter().rposition(|u| u.range.start <= offset && offset <= u.range.end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_atomic_blocks() {
        let doc = Document::from_text("# T\n\n- a\n- \n\n> q\n> r\n\n```rs\nx\n```\n");
        let us = units(&doc);
        let kinds: Vec<&str> = us.iter().map(|u| u.kind.tag()).collect();
        assert_eq!(kinds, ["heading", "paragraph", "list_item", "paragraph", "code_fence"]);
        // 空列表项：区间为空、有列表上下文
        let empty = &us[2];
        assert!(empty.range.is_empty());
        let ctx = empty.list.as_ref().unwrap();
        assert_eq!(ctx.item_index, 1);
        assert!(ctx.parent.is_none());
        // 段落 a 的正文区间不含 "- "
        assert_eq!(&doc.to_string()[us[1].range.clone()], "a");
        assert_eq!(us[1].range, 7..8);
        assert_eq!(unit_at(&us, 7), Some(1));
        assert_eq!(unit_at(&us, 8), Some(1));
        // 落在列表标记 `- ` 上不属于任何单位
        assert_eq!(unit_at(&us, 6), None);
    }
}
