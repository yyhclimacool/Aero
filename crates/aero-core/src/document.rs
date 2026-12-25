//! Document：一份 Rope（唯一文本真相）+ marker 表 + Block 树（方案 7.2 / 7.4，ADR 0004）。
//!
//! 编辑管线分两段：
//! - 同步段：[`Document::edit`] 改 Rope、平移 anchor、记 undo。块树保持旧结构，但区间已跟着漂移，
//!   UI 可以立刻按新区间重绘聚焦块。
//! - 异步段：[`Document::snapshot`] 拿一个 O(1) 快照，在任意线程 [`Snapshot::parse`]，
//!   再用 [`Document::apply_parse`] 把结果装回；若期间又有编辑（version 不符）则结果作废，
//!   由调用方重新快照。小文档直接 [`Document::reparse`] 同步完成。

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::ops::Range;

use crate::anchors::MarkerTable;
use crate::block::{Block, BlockId, BlockKind, BlockTree};
use crate::parse::{self, ParseOutput, ParseReport, ParsedBlock};
use crate::text::{self, Edit, EditError, LineEnding, Rope, RopeSlice, SourceText};

/// 文本快照，可跨线程解析。
#[derive(Clone, Debug)]
pub struct Snapshot {
    text: Rope,
    version: u64,
}

impl Snapshot {
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn text(&self) -> &Rope {
        &self.text
    }

    /// 将快照物化为连续字符串并解析。调用方按 [`Self::version`] 校验解析结果是否仍可使用。
    pub fn parse(&self) -> ParseOutput {
        parse_text(&String::from(&self.text))
    }
}

fn parse_text(text: &str) -> ParseOutput {
    #[cfg(test)]
    tests::PARSED_BYTES.with(|bytes| bytes.borrow_mut().push(text.len()));
    parse::parse(text)
}

/// Convert sequential inverse edits to disjoint spans in their initial text.
/// Pieces retain original byte coordinates without a marker per character.
fn restoration_spans(len: usize, edits: &[Edit]) -> Result<Vec<Edit>, String> {
    #[derive(Clone)]
    enum Piece {
        Original(Range<usize>),
        Inserted(String),
    }
    impl Piece {
        fn len(&self) -> usize {
            match self {
                Self::Original(r) => r.len(),
                Self::Inserted(s) => s.len(),
            }
        }
        fn slice(&self, r: Range<usize>) -> Self {
            match self {
                Self::Original(old) => Self::Original(old.start + r.start..old.start + r.end),
                Self::Inserted(s) => Self::Inserted(s[r].to_owned()),
            }
        }
    }
    let mut pieces = vec![Piece::Original(0..len)];
    for edit in edits {
        let mut next = Vec::new();
        let mut at = 0;
        let mut inserted = false;
        for piece in pieces {
            let end = at + piece.len();
            if end <= edit.range.start {
                next.push(piece);
            } else if at >= edit.range.end {
                if !inserted {
                    next.push(Piece::Inserted(edit.text.clone()));
                    inserted = true;
                }
                next.push(piece);
            } else {
                if at < edit.range.start {
                    next.push(piece.slice(0..edit.range.start - at));
                }
                if !inserted {
                    next.push(Piece::Inserted(edit.text.clone()));
                    inserted = true;
                }
                if end > edit.range.end {
                    next.push(piece.slice(edit.range.end - at..piece.len()));
                }
            }
            at = end;
        }
        if !inserted {
            if edit.range.start != at {
                return Err("剪切恢复区间已失效".into());
            }
            next.push(Piece::Inserted(edit.text.clone()));
        }
        pieces = next;
    }
    let mut spans = Vec::new();
    let mut at = 0;
    let mut inserted = String::new();
    for piece in pieces {
        match piece {
            Piece::Inserted(s) => inserted.push_str(&s),
            Piece::Original(r) => {
                if r.start != at || !inserted.is_empty() {
                    spans.push(Edit::replace(at..r.start, std::mem::take(&mut inserted)));
                }
                at = r.end;
            }
        }
    }
    if at != len || !inserted.is_empty() {
        spans.push(Edit::replace(at..len, inserted));
    }
    Ok(spans)
}

fn rebase_disjoint(edit: &Edit, anchors: &[Edit]) -> Result<Edit, String> {
    for anchor in anchors {
        let overlaps = edit.range.start < anchor.range.end && anchor.range.start < edit.range.end;
        let cuts_anchor = anchor.range.is_empty()
            && edit.range.start < anchor.range.start
            && anchor.range.start < edit.range.end;
        let inserts_inside = edit.range.is_empty()
            && anchor.range.start <= edit.range.start
            && edit.range.start < anchor.range.end;
        if overlaps || cuts_anchor || inserts_inside {
            return Err("后续编辑覆盖了剪切恢复位置，请先撤销该编辑".into());
        }
    }
    let map = |p: usize, right: bool| {
        let delta: isize = anchors
            .iter()
            .filter(|a| a.range.end < p || (a.range.end == p && (!a.range.is_empty() || right)))
            .map(Edit::delta)
            .sum();
        (p as isize + delta) as usize
    };
    Ok(Edit::replace(
        map(edit.range.start, true)..map(edit.range.end, edit.range.is_empty()),
        edit.text.clone(),
    ))
}

#[derive(Clone, Debug)]
pub struct Document {
    text: Rope,
    word_count: usize,
    edits: Option<Vec<text::EditSummary>>,
    anchors: MarkerTable,
    blocks: BlockTree,
    embeds: Vec<crate::links::EmbedSpan>,
    links: Vec<crate::links::LinkSpan>,
    /// 每次编辑 +1
    version: u64,
    /// 当前块树对应的文本版本
    parsed_version: u64,
    /// Candidate root; invalidation is sticky until a full parse.
    pending_paragraph: Option<usize>,
    /// Number of '[' bytes in the current text.
    reference_brackets: usize,
    next_id: u64,
    /// 逆编辑组；每组按顺序应用即可撤销一次操作
    undo: Vec<Vec<Edit>>,
    redo: Vec<Vec<Edit>>,
    undo_transactions: Vec<Option<String>>,
    redo_transactions: Vec<Option<String>>,
    pub bom: bool,
    pub line_ending: LineEnding,
    /// 最近一次解析的后处理统计
    pub report: ParseReport,
}

impl Default for Document {
    fn default() -> Self {
        Self::from_source(SourceText::fresh(""))
    }
}

impl Document {
    pub fn from_text(text: &str) -> Self {
        Self::from_source(SourceText::fresh(text))
    }

    /// 从文件字节构造：去 BOM、CRLF → LF，写回时还原。
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, std::str::Utf8Error> {
        SourceText::decode(bytes).map(Self::from_source)
    }

    pub fn from_source(src: SourceText) -> Self {
        let mut doc = Document {
            text: Rope::from_str(&src.text),
            word_count: text::word_count(&src.text),
            edits: None,
            anchors: MarkerTable::new(),
            blocks: BlockTree::default(),
            embeds: Vec::new(),
            links: Vec::new(),
            version: 0,
            parsed_version: u64::MAX,
            pending_paragraph: None,
            reference_brackets: src.text.bytes().filter(|&byte| byte == b'[').count(),
            next_id: 1,
            undo: Vec::new(),
            redo: Vec::new(),
            undo_transactions: Vec::new(),
            redo_transactions: Vec::new(),
            bom: src.bom,
            line_ending: src.line_ending,
            report: ParseReport::default(),
        };
        doc.reparse();
        doc
    }

    // ---- 读 ----

    pub fn text(&self) -> &Rope {
        &self.text
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.len() == 0
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Enable a lightweight edit subscription; headless documents retain no log.
    pub fn track_edits(&mut self) {
        self.edits = Some(Vec::new());
    }

    pub fn take_edits(&mut self) -> Vec<text::EditSummary> {
        self.edits.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Try a bounded local parse without falling back to the whole document.
    /// `false` leaves a full parse to the caller, usually using [`Self::snapshot`].
    pub fn try_reparse_local(&mut self, max_bytes: usize) -> bool {
        if !self.is_parse_stale() {
            return true;
        }
        if self
            .pending_paragraph
            .is_some_and(|index| self.range_of(&self.blocks.roots[index]).len() <= max_bytes)
        {
            self.reparse_paragraph()
        } else {
            false
        }
    }

    pub fn word_count(&self) -> usize {
        self.word_count
    }

    pub fn blocks(&self) -> &BlockTree {
        &self.blocks
    }

    /// 返回当前文本版本的嵌入元数据；解析尚未追上编辑时返回 None。
    pub fn parsed_embeds(&self) -> Option<&[crate::links::EmbedSpan]> {
        (!self.is_parse_stale()).then_some(self.embeds.as_slice())
    }

    /// 当前文本版本的 Wikilink 元数据，与 [`crate::links::scan`] 的口径一致。
    pub fn parsed_links(&self) -> Option<&[crate::links::LinkSpan]> {
        (!self.is_parse_stale()).then_some(self.links.as_slice())
    }

    /// 块树是否落后于文本（有编辑尚未解析）。
    pub fn is_parse_stale(&self) -> bool {
        self.parsed_version != self.version
    }

    /// 借用规范化文本的 UTF-8 字节区间。
    ///
    /// # Panics
    ///
    /// 区间反向、越界或端点不在字符边界上时 panic。
    pub fn slice(&self, r: Range<usize>) -> RopeSlice<'_> {
        self.text.slice(r)
    }

    /// 块的当前字节区间（随编辑漂移后）。
    pub fn range_of(&self, b: &Block) -> Range<usize> {
        self.anchors.resolve_range(&b.range)
    }

    /// 去掉尾部 `^id` / 属性标记后的正文区间。
    pub fn content_range(&self, b: &Block) -> Range<usize> {
        let r = self.range_of(b);
        r.start..r.end.saturating_sub(b.suffix_len as usize).max(r.start)
    }

    pub fn block_text(&self, b: &Block) -> String {
        self.text.slice(self.range_of(b)).to_string()
    }

    /// front matter `title:` 的源码字节区间（不含引号）及解码后的单行文本。
    /// 只认最常见的写法（顶层 `title: xxx`，可带单 / 双引号）；别的形式当作没有 title。
    pub fn front_matter_title(&self) -> Option<(Range<usize>, String)> {
        let fm = self.blocks.roots.first().filter(|b| b.kind == BlockKind::FrontMatter)?;
        let range = self.content_range(fm);
        let src = self.slice(range.clone()).to_string();
        let (r, text) = front_matter_title(&src)?;
        Some((range.start + r.start..range.start + r.end, text))
    }

    /// Actual front matter only; string scalar or list, preserving multiword names.
    /// Invalid YAML yields no aliases; invalid list items are ignored individually.
    pub fn front_matter_aliases(&self) -> Vec<String> {
        #[derive(serde::Deserialize)]
        struct FrontMatter {
            #[serde(default)]
            aliases: AliasValues,
        }
        let Some(fm) = self.blocks.roots.first().filter(|b| b.kind == BlockKind::FrontMatter) else {
            return Vec::new();
        };
        let source = self.block_text(fm);
        let yaml = source.lines().skip(1).take_while(|line| *line != "---").collect::<Vec<_>>().join("\n");
        let Ok(front) = serde_saphyr::from_str::<FrontMatter>(&yaml) else { return Vec::new() };
        let mut seen = std::collections::HashSet::new();
        front
            .aliases
            .0
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && seen.insert(s.to_lowercase()))
            .collect()
    }

    /// 笔记标题：front matter `title`，没有则 `fallback`（通常是文件名）。
    pub fn title_or(&self, fallback: &str) -> String {
        self.front_matter_title().map(|(_, t)| t).unwrap_or_else(|| fallback.to_owned())
    }

    /// 包含 `offset` 的最深块（区间按闭区间判断，光标停在块尾也算在块内）。
    pub fn block_at(&self, offset: usize) -> Option<&Block> {
        let mut level = &self.blocks.roots;
        let mut found = None;
        loop {
            let hit = level.iter().find(|b| {
                let r = self.range_of(b);
                r.start <= offset && offset <= r.end
            });
            match hit {
                Some(b) => {
                    found = Some(b);
                    if b.children.is_empty() {
                        return found;
                    }
                    level = &b.children;
                }
                None => return found,
            }
        }
    }

    /// 写回文件用的字节（还原 BOM 与行尾）。
    pub fn to_bytes(&self) -> Vec<u8> {
        SourceText::encode(&self.to_string(), self.bom, self.line_ending)
    }

    // ---- 写 ----

    /// 应用一次编辑，作为独立的 undo 组。
    ///
    /// # Errors
    ///
    /// 编辑区间反向、越界或端点不在 UTF-8 字符边界上时返回 [`EditError`]。
    pub fn edit(&mut self, edit: Edit) -> Result<(), EditError> {
        self.edit_group(vec![edit])
    }

    /// 顺序应用一组编辑（后一个的坐标基于前一个应用之后的文本），作为一个 undo 组。
    ///
    /// # Errors
    ///
    /// 任一编辑区间非法时恢复文本和字数，撤销与重做历史保留原状。已应用的编辑及其逆操作
    /// 仍推进文本版本，因此调用方应重新检查缓存的解析结果。
    pub fn edit_group(&mut self, edits: Vec<Edit>) -> Result<(), EditError> {
        let mut inverses = Vec::with_capacity(edits.len());
        for e in &edits {
            if let Err(err) = text::check_edit(&self.text, e) {
                for inv in inverses.iter().rev() {
                    self.apply_raw(inv);
                }
                return Err(err);
            }
            inverses.push(self.apply_raw(e));
        }
        if !inverses.is_empty() {
            inverses.reverse();
            self.undo.push(inverses);
            self.undo_transactions.push(None);
            self.redo.clear();
            self.redo_transactions.clear();
        }
        Ok(())
    }

    /// 应用一次编辑并并入上一个 undo 组（9.5：相邻字符输入合并为一组），没有上一组时新开一组。
    /// 由调用方决定何时合并（例如 300 ms 内的连续输入）。
    ///
    /// # Errors
    ///
    /// 编辑区间非法时返回 [`EditError`]，文本与历史原样保留。
    pub fn edit_coalescing(&mut self, edit: Edit) -> Result<(), EditError> {
        text::check_edit(&self.text, &edit)?;
        let inverse = self.apply_raw(&edit);
        match self.undo.last_mut() {
            // 组内逆编辑按顺序应用，新编辑的逆必须最先应用
            Some(group) if self.undo_transactions.last() == Some(&None) => group.insert(0, inverse),
            _ => {
                self.undo.push(vec![inverse]);
                self.undo_transactions.push(None);
            }
        }
        self.redo.clear();
        self.redo_transactions.clear();
        Ok(())
    }

    /// One participant in a workspace transaction. An empty participant still
    /// has a history boundary (for example a newly created child document).
    ///
    /// # Errors
    ///
    /// Returns the same range errors as [`Self::edit_group`].
    pub fn edit_transaction(&mut self, edits: Vec<Edit>, token: &str) -> Result<(), EditError> {
        let empty = edits.is_empty();
        self.edit_group(edits)?;
        if empty {
            self.undo.push(Vec::new());
            self.undo_transactions.push(None);
        }
        *self.undo_transactions.last_mut().unwrap() = Some(token.into());
        self.redo.clear();
        self.redo_transactions.clear();
        Ok(())
    }

    pub fn history_transaction(&self, redo: bool) -> Option<&str> {
        if redo { &self.redo_transactions } else { &self.undo_transactions }.last()?.as_deref()
    }

    pub fn discard_redo_transaction(&mut self, token: &str) {
        if self.history_transaction(true) == Some(token) {
            self.redo.pop();
            self.redo_transactions.pop();
        }
    }

    /// Remove an earlier pending cut while retaining later, disjoint edits and
    /// their undo groups. Restoration spans are anchors carried through each
    /// subsequent edit; overlaps are rejected instead of guessing a position.
    pub fn without_transaction(&self, token: &str) -> Result<Self, String> {
        let index = self
            .undo_transactions
            .iter()
            .rposition(|t| t.as_deref() == Some(token))
            .ok_or("剪切历史已不可用，无法可靠恢复原位置")?;
        if self.undo_transactions[index + 1..].iter().any(Option::is_some) {
            return Err("剪切后存在其他关联操作，请先撤销该操作".into());
        }
        let mut timeline = self.clone();
        let mut later = Vec::new();
        while timeline.undo.len() > index + 1 {
            timeline.undo();
            later.push(timeline.redo.last().unwrap().clone());
        }
        let mut anchors = restoration_spans(timeline.len(), &timeline.undo[index])?;
        let mut restored = timeline.clone();
        restored.undo();
        restored.redo.clear();
        restored.redo_transactions.clear();
        for group in later.into_iter().rev() {
            let mut inverses = Vec::new();
            for edit in group {
                let mapped = rebase_disjoint(&edit, &anchors)?;
                text::check_edit(&restored.text, &mapped).map_err(|e| e.to_string())?;
                inverses.push(restored.apply_raw(&mapped));
                timeline.apply_raw(&edit);
                for anchor in &mut anchors {
                    // A concurrent insertion at the cut boundary follows the
                    // restored subtree, so its restoration anchor stays left.
                    let shift = |p| {
                        crate::anchors::shift(
                            p,
                            crate::anchors::Bias::Left,
                            edit.range.start,
                            edit.range.end,
                            edit.text.len(),
                            edit.delta(),
                        )
                    };
                    anchor.range = shift(anchor.range.start)..shift(anchor.range.end);
                }
            }
            // Verify the commuting edits, including Unicode boundaries and
            // multiple restoration spans, before accepting the new history.
            let mut check = timeline.text.clone();
            for anchor in anchors.iter().rev() {
                text::apply_edit(&mut check, anchor);
            }
            if check != restored.text {
                return Err("剪切恢复位置发生冲突，未修改文档".into());
            }
            inverses.reverse();
            restored.undo.push(inverses);
            restored.undo_transactions.push(None);
        }
        restored.reparse();
        Ok(restored)
    }

    /// Append changes to an immediate cut without creating a second history
    /// entry. Callers validate the whole workspace before changing any file.
    pub fn amend_transaction(&mut self, edits: Vec<Edit>, token: &str) -> Result<(), EditError> {
        assert_eq!(self.history_transaction(false), Some(token));
        let mut probe = self.clone();
        probe.edit_group(edits.clone())?;
        for edit in edits {
            let inverse = self.apply_raw(&edit);
            self.undo.last_mut().unwrap().insert(0, inverse);
        }
        self.redo.clear();
        self.redo_transactions.clear();
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// 撤销一组编辑。返回新文本中受影响的区间（编辑器据此放光标）；没有可撤销的内容时为 `None`。
    pub fn undo(&mut self) -> Option<Range<usize>> {
        let group = self.undo.pop()?;
        let token = self.undo_transactions.pop().unwrap();
        let (redo_group, affected) = self.apply_group(&group);
        self.redo.push(redo_group);
        self.redo_transactions.push(token);
        Some(affected)
    }

    pub fn redo(&mut self) -> Option<Range<usize>> {
        let group = self.redo.pop()?;
        let token = self.redo_transactions.pop().unwrap();
        let (undo_group, affected) = self.apply_group(&group);
        self.undo.push(undo_group);
        self.undo_transactions.push(token);
        Some(affected)
    }

    /// 顺序应用一组编辑，返回逆组与新文本中受影响区间的并集。
    fn apply_group(&mut self, group: &[Edit]) -> (Vec<Edit>, Range<usize>) {
        let mut inverses: Vec<Edit> = Vec::with_capacity(group.len());
        let mut affected: Option<Range<usize>> = None;
        for e in group {
            let new_range = e.new_range();
            // 前面已应用的编辑区间要按本次编辑的位移平移
            if let Some(a) = affected.as_mut() {
                let delta = e.delta();
                if a.start >= e.range.end {
                    a.start = (a.start as isize + delta) as usize;
                }
                if a.end >= e.range.end {
                    a.end = (a.end as isize + delta) as usize;
                }
                a.start = a.start.min(new_range.start);
                a.end = a.end.max(new_range.end);
            } else {
                affected = Some(new_range);
            }
            inverses.push(self.apply_raw(e));
        }
        inverses.reverse();
        (inverses, affected.unwrap_or(0..0))
    }

    /// 改 Rope + 平移 anchor + 版本号。调用方保证编辑合法。
    fn apply_raw(&mut self, edit: &Edit) -> Edit {
        if let Some(edits) = &mut self.edits {
            edits.push(text::EditSummary::from(edit));
        }
        self.pending_paragraph = self.paragraph_edit_candidate(edit);
        self.word_count = text::edited_word_count(&self.text, edit, self.word_count);
        let inverse = text::apply_edit(&mut self.text, edit);
        self.reference_brackets -= inverse.text.bytes().filter(|&b| b == b'[').count();
        self.reference_brackets += edit.text.bytes().filter(|&b| b == b'[').count();
        self.anchors.apply(edit);
        self.embeds.retain_mut(|span| {
            if edit.range.end <= span.range.start {
                span.range.start = span.range.start.saturating_add_signed(edit.delta());
                span.range.end = span.range.end.saturating_add_signed(edit.delta());
                true
            } else {
                edit.range.start >= span.range.end
            }
        });
        self.links.retain_mut(|span| {
            if edit.range.end <= span.range.start {
                span.range.start = span.range.start.saturating_add_signed(edit.delta());
                span.range.end = span.range.end.saturating_add_signed(edit.delta());
                true
            } else {
                edit.range.start >= span.range.end
            }
        });
        self.version += 1;
        inverse
    }

    fn paragraph_edit_candidate(&self, edit: &Edit) -> Option<usize> {
        let after_len = self.len() - edit.range.len() + edit.text.len();
        // Comrak's global reference budget depends on document byte length.
        if self.reference_brackets != 0 && self.len().min(100_000) != after_len.min(100_000) {
            return None;
        }
        if self.report != ParseReport::default() || !edit.text.chars().all(plain_paragraph_char) {
            return None;
        }
        let index = if self.is_parse_stale() {
            self.pending_paragraph?
        } else {
            // Roots are source-ordered and non-overlapping after a clean parse.
            self.blocks
                .roots
                .partition_point(|b| self.range_of(b).start <= edit.range.start)
                .checked_sub(1)?
        };
        let block = &self.blocks.roots[index];
        let content = self.content_range(block);
        // Keep prefixes and suffixes intact; an unstyled paragraph may grow at its end.
        if edit.range.start <= content.start
            || edit.range.end > content.end
            || (block.suffix_len != 0 && edit.range.end == content.end)
        {
            return None;
        }
        if !self.is_parse_stale() {
            if block.kind != BlockKind::Paragraph
                || !block.children.is_empty()
                || self.blocks.roots.get(index + 1).is_some_and(|b| b.kind == BlockKind::Marker)
            {
                return None;
            }
            let source = self.block_text(block);
            let (body, suffix) = source.split_at(content.len());
            // Inline references can change remote blocks; exclude their syntax.
            if !body.starts_with(char::is_alphanumeric)
                || !body.chars().all(plain_paragraph_char)
                // Keep untouched suffixes reference-free too.
                || !suffix.chars().all(|c| plain_paragraph_char(c)
                    || matches!(c, '^' | '{' | '}' | '#' | '-' | '=' | '"'))
            {
                return None;
            }
        }
        // Batched edits preserve the checked alphabet and boundaries.
        Some(index)
    }

    // ---- 解析 ----

    pub fn snapshot(&self) -> Snapshot {
        Snapshot { text: self.text.clone(), version: self.version }
    }

    /// 同步重解析。确定只改了普通段落正文时，只解析该段并保留 anchor 表。
    pub fn reparse(&mut self) {
        if !self.is_parse_stale() || self.reparse_paragraph() {
            return;
        }
        let snap = self.snapshot();
        let out = snap.parse();
        self.apply_parse(snap.version(), out);
    }

    fn reparse_paragraph(&mut self) -> bool {
        let Some(index) = self.pending_paragraph.take() else { return false };
        if self.report != ParseReport::default() {
            return false;
        }
        let block = &self.blocks.roots[index];
        let range = self.range_of(block);
        let mut out = parse_text(&self.text.slice(range.clone()).to_string());
        if out.report != ParseReport::default() || out.blocks.len() != 1 {
            return false;
        }
        let parsed = out.blocks.pop().unwrap();
        if parsed.kind != BlockKind::Paragraph
            || !parsed.children.is_empty()
            || parsed.range != (0..range.len())
            || parsed.suffix_len != block.suffix_len
            || parsed.persisted_id != block.persisted_id
            || parsed.attrs != block.attrs
        {
            return false;
        }
        // Anchors already shifted; retain this root's identity and handles.
        let block = &mut self.blocks.roots[index];
        block.hash = parsed.hash;
        block.suffix_len = parsed.suffix_len;
        block.persisted_id = parsed.persisted_id;
        block.attrs = parsed.attrs;
        self.parsed_version = self.version;
        true
    }

    /// 装回一次解析结果。`version` 是解析所用快照的版本；与当前不符则丢弃并返回 `false`。
    pub fn apply_parse(&mut self, version: u64, out: ParseOutput) -> bool {
        if version != self.version {
            return false;
        }
        self.report = out.report;
        self.embeds = out.embeds;
        self.links = out.links;
        self.rebuild(out.blocks);
        self.parsed_version = version;
        self.pending_paragraph = None;
        true
    }

    /// 用新的解析结果重建 anchor 表与块树，按 7.3 沿用旧 BlockId：
    /// 先按 (kind, hash) 精确匹配（同内容的多个候选取位置最近的），再对剩余块按同类型位置就近匹配。
    /// 旧块的位置取已漂移的 anchor，与新区间在同一坐标系里。
    fn rebuild(&mut self, parsed: Vec<ParsedBlock>) {
        let mut exact: HashMap<(&'static str, u64), Candidates> = HashMap::new();
        for (_, b) in self.blocks.iter() {
            let start = self.anchors.resolve(b.range.start);
            exact.entry((b.kind.tag(), b.hash)).or_default().insert(start, b.id);
        }

        let flat: Vec<(&'static str, u64, usize)> =
            ParsedBlock::iter(&parsed).map(|(_, b)| (b.kind.tag(), b.hash, b.range.start)).collect();
        let mut ids: Vec<Option<BlockId>> = vec![None; flat.len()];

        // 第一遍：精确匹配。先取起点完全重合的，再取最近的——否则内容相同的"孪生块"里，
        // 一个被改动后其余的会在先序贪心里被错位认领，撤销后 id 整体串位。
        for max_dist in [0, usize::MAX] {
            for (i, (tag, hash, start)) in flat.iter().enumerate() {
                if ids[i].is_none() {
                    ids[i] = exact.get_mut(&(*tag, *hash)).and_then(|c| c.take_nearest(*start, max_dist));
                }
            }
        }

        // 第二遍：同类型按位置就近（内容被改过的块）
        let mut by_tag: HashMap<&'static str, Candidates> = HashMap::new();
        for ((tag, _), c) in exact {
            by_tag.entry(tag).or_default().extend(c);
        }
        for (i, (tag, _, start)) in flat.iter().enumerate() {
            if ids[i].is_none() {
                ids[i] = by_tag.get_mut(tag).and_then(|c| c.take_nearest(*start, usize::MAX));
            }
        }

        // 第三遍：不限类型、但起点必须几乎重合（段落 ↔ 标题 ↔ 列表项这类改前缀的类型转换
        // 要保住身份，否则 `/` 菜单切换块类型会丢焦点与折叠状态；远处消失的块不能把 id 传给无关的新块）
        let mut any = Candidates::default();
        for (_, c) in by_tag {
            any.extend(c);
        }
        for (i, (_, _, start)) in flat.iter().enumerate() {
            if ids[i].is_none() {
                ids[i] = any.take_nearest(*start, 2);
            }
        }

        let mut anchors = MarkerTable::successor(&self.anchors);
        let mut ids = ids.into_iter();
        let roots = self.build_blocks(parsed, &mut anchors, &mut ids);
        self.anchors = anchors;
        self.blocks = BlockTree { roots };
    }

    fn build_blocks(
        &mut self,
        parsed: Vec<ParsedBlock>,
        anchors: &mut MarkerTable,
        ids: &mut impl Iterator<Item = Option<BlockId>>,
    ) -> Vec<Block> {
        parsed
            .into_iter()
            .map(|p| {
                let id = ids.next().flatten().unwrap_or_else(|| {
                    let id = BlockId(self.next_id);
                    self.next_id += 1;
                    id
                });
                let range = anchors.anchor_range(p.range);
                let children = self.build_blocks(p.children, anchors, ids);
                Block {
                    id,
                    kind: p.kind,
                    range,
                    suffix_len: p.suffix_len,
                    persisted_id: p.persisted_id,
                    attrs: p.attrs,
                    hash: p.hash,
                    children,
                }
            })
            .collect()
    }
}

fn plain_paragraph_char(c: char) -> bool {
    c.is_alphanumeric()
        || (!c.is_ascii() && !c.is_control())
        || matches!(c, ' ' | '.' | ',' | ':' | ';' | '!' | '?' | '*' | '_')
        || matches!(c, '，' | '。' | '：' | '；' | '！' | '？' | '、' | '…')
}

/// Lossless cache encoding shared by metadata and full-text storage.
/// Only serializes string lists; never used to rewrite Markdown front matter.
pub fn encode_aliases(aliases: &[String]) -> String {
    serde_saphyr::to_string(&aliases).expect("string lists are YAML serializable")
}

pub fn decode_aliases(yaml: &str) -> Result<Vec<String>, serde_saphyr::Error> {
    serde_saphyr::from_str(yaml)
}

#[derive(Default)]
struct AliasValue<const LIST: bool>(Vec<String>);
type AliasValues = AliasValue<true>;

impl<'de, const LIST: bool> serde::Deserialize<'de> for AliasValue<LIST> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<const LIST: bool>;
        impl<'de, const LIST: bool> serde::de::Visitor<'de> for V<LIST> {
            type Value = AliasValue<LIST>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an alias string or list of alias strings")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(AliasValue(vec![v.to_owned()]))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(AliasValue::default())
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(AliasValue::default())
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(AliasValue::default())
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(AliasValue::default())
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(AliasValue::default())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
                Ok(AliasValue::default())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                if LIST {
                    while let Some(AliasValue(v)) = seq.next_element::<AliasValue<false>>()? {
                        out.extend(v);
                    }
                } else {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                }
                Ok(AliasValue(out))
            }
        }
        d.deserialize_any(V::<LIST>)
    }
}

/// 按起点排好序的候选旧块，支持取出离某位置最近的一个。
#[derive(Default)]
struct Candidates {
    by_start: BTreeMap<usize, Vec<BlockId>>,
    len: usize,
}

impl Candidates {
    fn insert(&mut self, start: usize, id: BlockId) {
        self.by_start.entry(start).or_default().push(id);
        self.len += 1;
    }

    fn extend(&mut self, other: Candidates) {
        for (start, ids) in other.by_start {
            for id in ids {
                self.insert(start, id);
            }
        }
    }

    /// 取出起点离 `start` 最近、且距离不超过 `max_dist` 的候选。
    fn take_nearest(&mut self, start: usize, max_dist: usize) -> Option<BlockId> {
        if self.len == 0 {
            return None;
        }
        let below = self.by_start.range(..=start).next_back().map(|(k, _)| *k);
        let above = self.by_start.range(start..).next().map(|(k, _)| *k);
        let key = match (below, above) {
            (Some(b), Some(a)) => {
                if start - b <= a - start {
                    b
                } else {
                    a
                }
            }
            (Some(b), None) => b,
            (None, Some(a)) => a,
            (None, None) => return None,
        };
        if key.abs_diff(start) > max_dist {
            return None;
        }
        let ids = self.by_start.get_mut(&key)?;
        let id = ids.pop();
        if ids.is_empty() {
            self.by_start.remove(&key);
        }
        self.len -= 1;
        id
    }
}

impl fmt::Display for Document {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(test)]
        tests::MATERIALIZED_BYTES.with(|bytes| bytes.borrow_mut().push(self.len()));
        for chunk in self.text.chunks() {
            f.write_str(chunk)?;
        }
        Ok(())
    }
}

/// front matter 源码里 `title:` 一行的值：值在 `src` 内的字节区间（不含引号）与去引号后的文本。
pub fn front_matter_title(src: &str) -> Option<(Range<usize>, String)> {
    let mut at = 0;
    for line in src.split_inclusive('\n') {
        let start = at;
        at += line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        let Some(rest) = body.strip_prefix("title:") else { continue };
        let value_start = start + "title:".len() + (rest.len() - rest.trim_start().len());
        let value = rest.trim();
        if value.is_empty() || value.starts_with('#') {
            return Some((value_start..value_start, String::new()));
        }
        let quoted = matches!(value.as_bytes()[0], b'"' | b'\'');
        let end = if quoted {
            let quote = value.as_bytes()[0];
            let mut i = 1;
            loop {
                let ch = *value.as_bytes().get(i)?;
                if ch == b'\\' && quote == b'"' {
                    i += 2;
                } else if ch == quote {
                    if quote == b'\'' && value.as_bytes().get(i + 1) == Some(&quote) {
                        i += 2;
                    } else {
                        break i + 1;
                    }
                } else {
                    i += 1;
                }
            }
        } else {
            value
                .char_indices()
                .find(|(i, c)| *c == '#' && value[..*i].ends_with(char::is_whitespace))
                .map_or(value.len(), |(i, _)| value[..i].trim_end().len())
        };
        let trailing = value[end..].trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return None;
        }
        let text = serde_saphyr::from_str::<String>(&value[..end]).ok()?;
        let range =
            if quoted { value_start + 1..value_start + end - 1 } else { value_start..value_start + end };
        return Some((range, text));
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        pub(crate) static MATERIALIZED_BYTES: std::cell::RefCell<Vec<usize>> = const {
            std::cell::RefCell::new(Vec::new())
        };
        pub(super) static PARSED_BYTES: std::cell::RefCell<Vec<usize>> = const {
            std::cell::RefCell::new(Vec::new())
        };
    }

    fn take_parse_work() -> Vec<usize> {
        PARSED_BYTES.with(|bytes| std::mem::take(&mut *bytes.borrow_mut()))
    }

    #[test]
    fn parsed_embeds_follow_full_reparse_undo_and_snapshot_version_gates() {
        let mut doc = Document::from_text("body\n\n![[a.png]]\n");
        assert_eq!(doc.parsed_embeds().unwrap()[0].target, "a.png");
        let stale = doc.snapshot();
        doc.edit(Edit::insert(2, "中文")).unwrap();
        assert!(doc.parsed_embeds().is_none(), "未解析时不能拿旧嵌入位置");
        assert!(!doc.apply_parse(stale.version(), stale.parse()));
        doc.reparse();
        let span = doc.parsed_embeds().unwrap()[0].clone();
        assert_eq!(&doc.to_string()[span.range.clone()], "![[a.png]]");
        doc.edit(Edit::replace(span.range.start + 3..span.range.end - 2, "b.png")).unwrap();
        doc.reparse();
        assert_eq!(doc.parsed_embeds().unwrap()[0].target, "b.png");
        assert!(doc.undo().is_some());
        doc.reparse();
        assert_eq!(doc.parsed_embeds().unwrap()[0].target, "a.png");
        assert!(doc.redo().is_some());
        doc.reparse();
        assert_eq!(doc.parsed_embeds().unwrap()[0].target, "b.png");
    }

    #[test]
    fn parsed_links_match_scanning_across_local_full_and_undo_updates() {
        let source = format!(
            "intro é 😀 end\n\n{}\n\n[[note#^target]] and [[#heading]]\n\n![[embed#^id]]\n\n`[[code]]`\n\n[[label]](note.md)\n",
            "paragraph end\n\n".repeat(7000)
        );
        let mut doc = Document::from_text(&source);
        assert_eq!(doc.parsed_links().unwrap(), crate::links::scan(&source));
        let stale = doc.snapshot();
        let end = "intro é 😀 end".len();
        doc.edit(Edit::insert(end, "中")).unwrap();
        assert!(doc.parsed_links().is_none());
        assert!(doc.try_reparse_local(64 * 1024));
        assert_eq!(doc.parsed_links().unwrap(), crate::links::scan(&doc.to_string()));
        assert!(!doc.apply_parse(stale.version(), stale.parse()));
        let link = doc.parsed_links().unwrap()[0].range.clone();
        doc.edit(Edit::replace(link, "[[other#^new]]")).unwrap();
        assert!(doc.parsed_links().is_none());
        doc.reparse();
        assert_eq!(doc.parsed_links().unwrap(), crate::links::scan(&doc.to_string()));
        assert_eq!(doc.parsed_links().unwrap()[0].target, "other");
        for undo in [true, false] {
            if undo {
                doc.undo().unwrap();
            } else {
                doc.redo().unwrap();
            }
            doc.reparse();
            assert_eq!(doc.parsed_links().unwrap(), crate::links::scan(&doc.to_string()));
        }
    }

    #[test]
    fn parsed_embed_ranges_follow_edits_before_a_local_paragraph_reparse() {
        let prefix = "word ".repeat(21_000);
        let mut doc = Document::from_text(&format!("{prefix}\n\n![[a.png]]\n"));
        let start = doc.parsed_embeds().unwrap()[0].range.start;
        take_parse_work();
        doc.edit(Edit::insert(2, "X")).unwrap();
        doc.reparse();
        let work = take_parse_work();
        assert_eq!(work.len(), 1);
        assert!(work[0] < doc.len(), "只解析普通段落，而不是整篇");
        let span = &doc.parsed_embeds().unwrap()[0];
        assert_eq!(span.range.start, start + 1);
        assert_eq!(&doc.to_string()[span.range.clone()], "![[a.png]]");
    }

    #[test]
    fn edit_subscription_drains_utf8_changes_including_undo() {
        let mut doc = Document::from_text("hello\n");
        doc.track_edits();
        doc.edit(Edit::insert(0, "中文")).unwrap();
        let edits = doc.take_edits();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].range, 0..0);
        assert_eq!(edits[0].inserted, 6);
        assert!(doc.take_edits().is_empty());
        doc.undo().unwrap();
        let edits = doc.take_edits();
        assert_eq!(edits[0].range, 0..6);
        assert_eq!(edits[0].inserted, 0);
        assert_eq!(doc.to_string(), "hello\n");
    }

    #[test]
    fn bounded_local_parse_does_not_parse_an_enormous_paragraph() {
        let mut doc = Document::from_text(&("word ".repeat(60_000) + "\n"));
        take_parse_work();
        doc.edit(Edit::insert(10, "中文")).unwrap();
        assert!(!doc.try_reparse_local(64 * 1024));
        assert!(take_parse_work().is_empty(), "the caller can send the snapshot to a worker");
        let snapshot = doc.snapshot();
        assert!(doc.apply_parse(snapshot.version(), snapshot.parse()));
        assert!(!doc.is_parse_stale());
    }

    fn assert_same_parse(doc: &Document, full: &Document) {
        fn blocks(doc: &Document, source: &[Block]) -> Vec<ParsedBlock> {
            source
                .iter()
                .map(|b| ParsedBlock {
                    kind: b.kind.clone(),
                    range: doc.range_of(b),
                    suffix_len: b.suffix_len,
                    persisted_id: b.persisted_id.clone(),
                    attrs: b.attrs.clone(),
                    hash: b.hash,
                    children: blocks(doc, &b.children),
                })
                .collect()
        }
        assert!(!doc.is_parse_stale());
        assert!(!full.is_parse_stale());
        assert_eq!(doc.to_string(), full.to_string());
        assert_eq!(blocks(doc, &doc.blocks.roots), blocks(full, &full.blocks.roots));
        assert_eq!(doc.report, full.report);
        assert_eq!(doc.parsed_embeds(), full.parsed_embeds());
        assert_eq!(doc.parsed_links(), full.parsed_links());
    }

    fn assert_matches_full(doc: &Document) {
        assert_same_parse(doc, &Document::from_text(&doc.to_string()));
    }

    fn assert_matches_forced_full(doc: &Document, full: &mut Document) {
        let snapshot = full.snapshot();
        assert!(full.apply_parse(snapshot.version(), snapshot.parse()));
        assert_same_parse(doc, full);
        assert_eq!(doc.version(), full.version());
        assert_eq!(
            doc.blocks.iter().map(|(depth, b)| (depth, b.id)).collect::<Vec<_>>(),
            full.blocks.iter().map(|(depth, b)| (depth, b.id)).collect::<Vec<_>>()
        );
    }

    fn reference_budget_source() -> String {
        format!(
            "a{}z\n\n> [r]: /{}\n> [ ^n]: /{}\n\n[r] [r] [r] [^n]\n\n[^n]: footnote\n",
            "a".repeat(145),
            "x".repeat(100),
            "y".repeat(100)
        )
    }

    #[test]
    fn incremental_reparse_reference_budget_edit_undo_redo_matches_full() {
        let source = reference_budget_source();
        let mut doc = Document::from_text(&source);
        let mut full = doc.clone();
        assert_eq!(doc.len(), 403);
        assert_eq!(doc.report, ParseReport::default());
        assert!(matches!(doc.blocks.roots.last().unwrap().kind, BlockKind::FootnoteDefinition { .. }));
        doc.edit(Edit::insert(3, "X")).unwrap();
        full.edit(Edit::insert(3, "X")).unwrap();
        take_parse_work();
        doc.reparse();
        let work = take_parse_work();
        assert_matches_forced_full(&doc, &mut full);
        assert_eq!(work, [404]);
        assert_eq!(doc.blocks.roots.last().unwrap().kind, BlockKind::Raw);
        for undo in [true, false] {
            if undo {
                assert_eq!(doc.undo(), full.undo());
            } else {
                assert_eq!(doc.redo(), full.redo());
            }
            take_parse_work();
            doc.reparse();
            let work = take_parse_work();
            assert_matches_forced_full(&doc, &mut full);
            assert_eq!(work, [doc.len()]);
        }
    }

    #[test]
    fn incremental_reparse_reference_budget_coalescing_matches_full() {
        for parse_between in [false, true] {
            let mut doc = Document::from_text(&reference_budget_source());
            let mut full = doc.clone();
            doc.edit(Edit::insert(3, "X")).unwrap();
            full.edit(Edit::insert(3, "X")).unwrap();
            if parse_between {
                doc.reparse();
                assert_matches_forced_full(&doc, &mut full);
            }
            doc.edit_coalescing(Edit::insert(4, "Y")).unwrap();
            full.edit_coalescing(Edit::insert(4, "Y")).unwrap();
            doc.reparse();
            assert_matches_forced_full(&doc, &mut full);
            for undo in [true, false] {
                if undo {
                    assert_eq!(doc.undo(), full.undo());
                    assert_eq!(doc.to_string(), reference_budget_source());
                } else {
                    assert_eq!(doc.redo(), full.redo());
                }
                take_parse_work();
                doc.reparse();
                let work = take_parse_work();
                assert_matches_forced_full(&doc, &mut full);
                assert_eq!(work, [doc.len()]);
            }
        }
    }

    #[test]
    fn incremental_reparse_reference_budget_uses_bytes_and_cap() {
        let prefix = "alphabet soup end\n\n";
        let suffix = "\n\nother [^n]\n\n[^n]: footnote\n";
        for before_len in [403, 99_999, 100_000, 100_001] {
            let source = format!("{prefix}{}{suffix}", "x".repeat(before_len - prefix.len() - suffix.len()));
            for edit in [
                Edit::replace(2..4, "XY"),
                Edit::replace(2..4, "雪"),
                Edit::insert(3, "X"),
                Edit::delete(3..4),
            ] {
                let mut doc = Document::from_text(&source);
                let mut full = doc.clone();
                assert_eq!(doc.len(), before_len);
                assert_eq!(doc.report, ParseReport::default());
                doc.edit(edit.clone()).unwrap();
                full.edit(edit.clone()).unwrap();
                let after_len = doc.len();
                for step in 0..3 {
                    if step == 1 {
                        assert_eq!(doc.undo(), full.undo());
                    } else if step == 2 {
                        assert_eq!(doc.redo(), full.redo());
                    }
                    let expected = if before_len.min(100_000) == after_len.min(100_000) {
                        doc.range_of(&doc.blocks.roots[0]).len()
                    } else {
                        doc.len()
                    };
                    take_parse_work();
                    doc.reparse();
                    assert_eq!(take_parse_work(), [expected], "{before_len}, {edit:?}, {step}");
                    assert_matches_forced_full(&doc, &mut full);
                }
            }
        }
    }

    #[test]
    fn incremental_reparse_reference_cache_tracks_edits_and_parse_installs() {
        for use_snapshot in [false, true] {
            let mut doc = Document::from_text("alphabet soup end\n\nother paragraph\n");
            let mut full = doc.clone();
            assert_eq!(doc.reference_brackets, 0);
            for brackets in ["[[", "[", ""] {
                let previous_count = doc.reference_brackets;
                let stale = doc.snapshot();
                let range = doc.range_of(&doc.blocks.roots[1]);
                let edit = Edit::replace(range, format!("other {brackets} end"));
                doc.edit(edit.clone()).unwrap();
                full.edit(edit).unwrap();
                assert_eq!(doc.reference_brackets, brackets.len());
                assert!(!doc.apply_parse(stale.version(), stale.parse()));
                assert_eq!(doc.reference_brackets, brackets.len());
                if use_snapshot {
                    let current = doc.snapshot();
                    assert!(doc.apply_parse(current.version(), current.parse()));
                } else {
                    doc.reparse();
                }
                assert_eq!(doc.reference_brackets, brackets.len());
                assert_matches_forced_full(&doc, &mut full);
                for undo in [true, false] {
                    let expected = if undo {
                        assert_eq!(doc.undo(), full.undo());
                        previous_count
                    } else {
                        assert_eq!(doc.redo(), full.redo());
                        brackets.len()
                    };
                    assert_eq!(doc.reference_brackets, expected);
                    doc.reparse();
                    assert_eq!(doc.reference_brackets, expected);
                    assert_matches_forced_full(&doc, &mut full);
                }
                doc.edit(Edit::insert(3, "X")).unwrap();
                full.edit(Edit::insert(3, "X")).unwrap();
                let expected =
                    if brackets.is_empty() { doc.range_of(&doc.blocks.roots[0]).len() } else { doc.len() };
                take_parse_work();
                doc.reparse();
                assert_eq!(take_parse_work(), [expected]);
                assert_matches_forced_full(&doc, &mut full);
            }
        }
    }

    #[test]
    fn incremental_reparse_reference_cache_survives_rollback() {
        for (source, first, count) in [
            ("alphabet soup end\n\nother paragraph\n", Edit::insert(3, "["), 0),
            ("alp[habet soup end\n\nother paragraph\n", Edit::delete(3..4), 1),
        ] {
            let mut doc = Document::from_text(source);
            let mut full = doc.clone();
            let edits = vec![first, Edit::delete(0..999)];
            assert!(doc.edit_group(edits.clone()).is_err());
            assert!(full.edit_group(edits).is_err());
            assert_eq!(doc.reference_brackets, count);
            assert_eq!(doc.to_string(), source);
            doc.reparse();
            assert_eq!(doc.reference_brackets, count);
            assert_matches_forced_full(&doc, &mut full);
            doc.edit(Edit::insert(3, "X")).unwrap();
            full.edit(Edit::insert(3, "X")).unwrap();
            let expected = if count == 0 { doc.range_of(&doc.blocks.roots[0]).len() } else { doc.len() };
            take_parse_work();
            doc.reparse();
            assert_eq!(take_parse_work(), [expected]);
            assert_matches_forced_full(&doc, &mut full);
        }
    }

    #[test]
    fn incremental_reparse_unicode_paragraph_end_is_bounded() {
        let paragraph = "输入延迟 probe · Render 中文 é 👨‍👩‍👧‍👦 · END";
        let source = format!("{paragraph}\n\n{}", "ordinary paragraph end\n\n".repeat(4096));
        for inserted in ["M", "中", "😀", "\u{301}"] {
            let mut doc = Document::from_text(&source);
            let mut full = doc.clone();
            let id = doc.blocks.roots[0].id;
            let edit = Edit::insert(paragraph.len(), inserted);
            doc.edit(edit.clone()).unwrap();
            full.edit(edit).unwrap();
            take_parse_work();
            assert!(doc.try_reparse_local(64 * 1024), "{inserted:?}");
            assert_eq!(take_parse_work(), [paragraph.len() + inserted.len()]);
            assert_eq!(doc.blocks.roots[0].id, id);
            assert_matches_forced_full(&doc, &mut full);
            for undo in [true, false] {
                if undo {
                    assert_eq!(doc.undo(), full.undo());
                } else {
                    assert_eq!(doc.redo(), full.redo());
                }
                take_parse_work();
                assert!(doc.try_reparse_local(64 * 1024), "{inserted:?}, undo={undo}");
                assert_eq!(take_parse_work().len(), 1);
                assert_eq!(doc.blocks.roots[0].id, id);
                assert_matches_forced_full(&doc, &mut full);
            }
        }
    }

    #[test]
    fn incremental_reparse_unicode_edges_preserve_structure_and_suffixes() {
        for body in ["中文 é 😀 end", "中文 👨‍👩‍👧‍👦 end", "alpha\u{a0}beta end", "中文 （标点） end"]
        {
            for suffix in ["", " {.red} ^stable-id"] {
                let source = format!("{body}{suffix}\n\n# Tail\n");
                let boundaries: Vec<_> = body.char_indices().map(|(at, _)| at).chain([body.len()]).collect();
                for pair in boundaries.windows(2).skip(1) {
                    for edit in [Edit::insert(pair[0], "雪́😀"), Edit::delete(pair[0]..pair[1])] {
                        let mut doc = Document::from_text(&source);
                        let mut full = doc.clone();
                        doc.edit(edit.clone()).unwrap();
                        full.edit(edit.clone()).unwrap();
                        doc.reparse();
                        assert_matches_forced_full(&doc, &mut full);
                        assert_eq!(doc.undo(), full.undo());
                        doc.reparse();
                        assert_eq!(doc.to_string(), source, "{edit:?}");
                        assert_matches_forced_full(&doc, &mut full);
                        assert_eq!(doc.redo(), full.redo());
                        doc.reparse();
                        assert_matches_forced_full(&doc, &mut full);
                    }
                }
            }
        }
    }

    #[test]
    fn incremental_reparse_work_is_one_paragraph_not_document_size() {
        for root_count in [8, 4096] {
            let mut source = "ordinary paragraph end\n\n".repeat(root_count / 2);
            source.push_str("alphabet, **bold** _text_ end. {.red #named key=val} ^stable-id\n\n");
            source.push_str(&"ordinary paragraph end\n\n".repeat(root_count / 2));
            let mut doc = Document::from_text(&source);
            let mut full = doc.clone();
            let index = root_count / 2;
            let old = doc.blocks.roots.clone();
            let start = doc.range_of(&old[index]).start;
            doc.edit(Edit::insert(start + 3, "雪é9")).unwrap();
            full.edit(Edit::insert(start + 3, "雪é9")).unwrap();
            let local_len = doc.range_of(&doc.blocks.roots[index]).len();
            take_parse_work();
            doc.reparse();
            assert_eq!(take_parse_work(), [local_len], "{root_count} roots");
            for (i, (before, after)) in old.iter().zip(&doc.blocks.roots).enumerate() {
                assert_eq!(before.id, after.id);
                assert_eq!(before.range, after.range, "anchors must not be rebuilt");
                if i != index {
                    assert_eq!(before.hash, after.hash);
                } else {
                    assert_ne!(before.hash, after.hash);
                    assert_eq!(after.persisted_id.as_deref(), Some("stable-id"));
                    assert_eq!(before.attrs, after.attrs);
                    assert_eq!(before.suffix_len, after.suffix_len);
                }
            }
            assert_matches_forced_full(&doc, &mut full);
        }
    }

    #[test]
    fn incremental_reparse_matches_full_for_unicode_suffixes_and_batches() {
        for suffix in ["", " ^para-id", " {.red #named key=\"a b\"}", " {.red} ^para-id", "   "] {
            let source = format!(
                "# Before\n\nalphabet, **bold** _text_ end.{suffix}\n\n- item\n- another\n\n# After\n"
            );
            let mut doc = Document::from_text(&source);
            let mut full = doc.clone();
            let start = source.find("alphabet").unwrap();
            let edits = vec![
                Edit::replace(start + 2..start + 5, "雪é，**"),
                Edit::insert(start + 2, "中 _"),
                Edit::delete(start + 1..start + 2),
            ];
            doc.edit_group(edits.clone()).unwrap();
            full.edit_group(edits).unwrap();
            let len = doc.range_of(&doc.blocks.roots[1]).len();
            take_parse_work();
            doc.reparse();
            assert_eq!(take_parse_work(), [len], "{suffix:?}");
            assert_matches_forced_full(&doc, &mut full);
            for undo in [true, false] {
                if undo {
                    assert_eq!(doc.undo(), full.undo());
                } else {
                    assert_eq!(doc.redo(), full.redo());
                }
                let len = doc.range_of(&doc.blocks.roots[1]).len();
                take_parse_work();
                doc.reparse();
                assert_eq!(take_parse_work(), [len]);
                assert_matches_forced_full(&doc, &mut full);
            }
        }
    }

    #[test]
    fn incremental_reparse_coalescing_and_snapshot_version_gates() {
        let source = "alphabet, **bold** _text_ end.\n\nother paragraph\n";
        let mut doc = Document::from_text(source);
        let mut full = doc.clone();
        let stale = doc.snapshot();
        doc.edit(Edit::insert(3, "雪!")).unwrap();
        full.edit(Edit::insert(3, "雪!")).unwrap();
        let intermediate = doc.snapshot();
        doc.edit_coalescing(Edit::insert(6, "é_*")).unwrap();
        full.edit_coalescing(Edit::insert(6, "é_*")).unwrap();
        assert!(!doc.apply_parse(stale.version(), stale.parse()));
        assert!(!doc.apply_parse(intermediate.version(), intermediate.parse()));
        let version = doc.version();
        take_parse_work();
        doc.reparse();
        assert_eq!(take_parse_work(), ["alp雪é_*!habet, **bold** _text_ end.".len()]);
        assert_eq!(doc.version(), version);
        assert_matches_forced_full(&doc, &mut full);
        take_parse_work();
        doc.reparse();
        assert!(take_parse_work().is_empty(), "a current tree needs no parse");
        for undo in [true, false] {
            if undo {
                assert_eq!(doc.undo(), full.undo());
                assert_eq!(doc.to_string(), source);
            } else {
                assert_eq!(doc.redo(), full.redo());
            }
            let len = doc.range_of(&doc.blocks.roots[0]).len();
            take_parse_work();
            doc.reparse();
            assert_eq!(take_parse_work(), [len]);
            assert_matches_forced_full(&doc, &mut full);
        }
        let current = doc.snapshot();
        assert!(doc.apply_parse(current.version(), current.parse()));
        assert_matches_forced_full(&doc, &mut full);
        // A successful full apply must clear any old candidate.
        let at = doc.to_string().find("other").unwrap() + 2;
        doc.edit(Edit::insert(at, "X")).unwrap();
        full.edit(Edit::insert(at, "X")).unwrap();
        take_parse_work();
        doc.reparse();
        assert_eq!(take_parse_work(), ["otXher paragraph".len()]);
        assert_matches_forced_full(&doc, &mut full);
    }

    #[test]
    fn incremental_reparse_punctuation_emphasis_edits_match_full() {
        for suffix in ["", " {.red #named key=val} ^stable-id"] {
            let source = format!(
                "alphabet, **bold** _text_ end.{suffix}\n\nalphabet, **bold** _text_ end.{suffix}\n\n# Tail\n"
            );
            for text in
                [".", ",", ":", ";", "!", "?", "，", "。", "：", "；", "！", "？", "、", "…", "*", "_"]
            {
                for edit in [Edit::insert(3, text), Edit::replace(10..12, text), Edit::delete(10..12)] {
                    let mut doc = Document::from_text(&source);
                    let mut full = doc.clone();
                    doc.edit(edit.clone()).unwrap();
                    full.edit(edit.clone()).unwrap();
                    let len = doc.range_of(&doc.blocks.roots[0]).len();
                    take_parse_work();
                    doc.reparse();
                    assert_eq!(take_parse_work(), [len], "{edit:?}, {suffix:?}");
                    assert_matches_forced_full(&doc, &mut full);
                    for undo in [true, false] {
                        if undo {
                            assert_eq!(doc.undo(), full.undo());
                        } else {
                            assert_eq!(doc.redo(), full.redo());
                        }
                        let len = doc.range_of(&doc.blocks.roots[0]).len();
                        take_parse_work();
                        doc.reparse();
                        assert_eq!(take_parse_work(), [len]);
                        assert_matches_forced_full(&doc, &mut full);
                    }
                }
            }
        }
    }

    #[test]
    fn incremental_reparse_rejects_boundaries_prefixes_and_delimiters() {
        for edit in [
            Edit::insert(0, "# "),
            Edit::insert(0, "- "),
            Edit::insert(0, "> "),
            Edit::delete(0..1),
            Edit::insert(18, "x"),
            Edit::delete(16..18),
            Edit::insert(3, "\n"),
            Edit::insert(3, "\r"),
            Edit::insert(3, "\t"),
            Edit::insert(3, "\0"),
            Edit::insert(3, "]"),
            Edit::insert(3, "`"),
            Edit::insert(3, "$"),
            Edit::insert(3, "[ref]"),
            Edit::insert(3, "[^note]"),
            Edit::insert(3, "[[wiki]]"),
            Edit::insert(3, "<em>"),
            Edit::insert(3, "\\"),
            Edit::insert(3, "&amp;"),
            Edit::insert(3, "^id"),
            Edit::insert(3, "{.red}"),
            Edit::insert(3, "|"),
        ] {
            let mut doc = Document::from_text("alphabet soup end\n\nother paragraph\n");
            doc.edit(edit.clone()).unwrap();
            take_parse_work();
            doc.reparse();
            assert_eq!(take_parse_work(), [doc.len()], "{edit:?}");
            assert_matches_full(&doc);
        }
    }

    #[test]
    fn incremental_reparse_rejects_context_sensitive_paragraphs() {
        for source in [
            "*alphabet* end\n",
            "_alphabet_ end\n",
            "!alphabet end\n",
            "alp[ref] end\n\n[ref]: /url\n",
            "alp[^note] end\n\n[^note]: footnote\n",
            "alp[^unused] end\n",
            "alphabet\nsecond line\n",
            "  alphabet end\ncontinued\n",
            "alphabet end\n\n^attached-id\n",
            "alphabet end\n\n{.attached}\n",
            "alphabet end {key=\"[^note]\"}\n\n[^note]: footnote\n",
            "alphabet end {key=\"`code`\"}\n",
            "[ref]: /alphabet\n\n[ref]\n",
            "- alphabet end\n",
            "> alphabet end\n",
            "# alphabet end\n",
            "```\nalphabet end\n```\n",
            "$$alphabet$$\n",
        ] {
            let mut doc = Document::from_text(source);
            let at = source.find("alp").unwrap() + 2;
            doc.edit(Edit::insert(at, "X")).unwrap();
            take_parse_work();
            doc.reparse();
            assert_eq!(take_parse_work(), [doc.len()], "{source:?}");
            assert_matches_full(&doc);
        }
        for needle in ["para-id", "red"] {
            let source = "alphabet end {.red} ^para-id\n\nother paragraph\n";
            let mut doc = Document::from_text(source);
            doc.edit(Edit::insert(source.find(needle).unwrap() + 1, "X")).unwrap();
            take_parse_work();
            doc.reparse();
            assert_eq!(take_parse_work(), [doc.len()]);
            assert_matches_full(&doc);
        }
    }

    #[test]
    fn incremental_reparse_invalidation_is_sticky_until_full_parse() {
        let source = "alphabet soup end\n\nother paragraph\n";
        for edits in [
            vec![Edit::insert(3, "X"), Edit::insert(23, "Y")],
            vec![Edit::insert(3, "X"), Edit::insert(0, "# ")],
            vec![Edit::insert(3, "["), Edit::delete(3..4), Edit::insert(3, "X")],
            vec![Edit::insert(3, "\n"), Edit::delete(3..4), Edit::insert(3, "X")],
            vec![Edit::insert(3, "X"), Edit::delete(16..21)],
        ] {
            let mut doc = Document::from_text(source);
            doc.edit_group(edits).unwrap();
            take_parse_work();
            doc.reparse();
            assert_eq!(take_parse_work(), [doc.len()]);
            assert_matches_full(&doc);
            doc.undo().unwrap();
            doc.reparse();
            assert_eq!(doc.to_string(), source);
            assert_matches_full(&doc);
            doc.redo().unwrap();
            doc.reparse();
            assert_matches_full(&doc);
        }
    }

    #[test]
    fn incremental_reparse_rollback_and_invalid_edits_preserve_correctness() {
        for first in [Edit::insert(3, "雪"), Edit::insert(3, "\n")] {
            let source = "alphabet soup end\n\nother paragraph\n";
            let mut doc = Document::from_text(source);
            assert!(doc.edit_group(vec![first.clone(), Edit::delete(0..999)]).is_err());
            assert_eq!(doc.to_string(), source);
            assert!(!doc.can_undo());
            assert!(!doc.can_redo());
            doc.edit(Edit::insert(3, "X")).unwrap();
            take_parse_work();
            doc.reparse();
            let expected = if first.text == "雪" { "alpXhabet soup end".len() } else { doc.len() };
            assert_eq!(take_parse_work(), [expected]);
            assert_matches_full(&doc);
        }
        let mut doc = Document::from_text("al雪phabet end\n");
        doc.edit(Edit::insert(2, "é")).unwrap();
        assert!(doc.edit_coalescing(Edit::insert(3, "X")).is_err());
        take_parse_work();
        doc.reparse();
        assert_eq!(take_parse_work(), ["alé雪phabet end".len()]);
        assert_matches_full(&doc);
    }

    #[test]
    fn aliases_parse_only_actual_front_matter_without_rewriting() {
        for (yaml, expected) in [
            ("aliases: '  Multi  word  '", vec!["Multi  word"]),
            (
                "aliases: [ÉCOLE, école, '雪 山', '', ' ', 42, true, null, [nested], {x: y}, Last]",
                vec!["ÉCOLE", "雪 山", "Last"],
            ),
            (
                "aliases:\n  - First\n  - 2.5\n  - false\n  - [nested]\n  - {x: y}\n  - ' First '\n  - 'Second name'",
                vec!["First", "Second name"],
            ),
            ("aliases: [broken", vec![]),
            ("aliases: {nested: name}", vec![]),
            ("aliases: 123", vec![]),
            ("aliases: null", vec![]),
        ] {
            let source =
                format!("\u{feff}---\r\n{}\r\n---\r\n\r\naliases: [body]\r\n", yaml.replace('\n', "\r\n"));
            let doc = Document::from_bytes(source.as_bytes()).unwrap();
            assert_eq!(doc.front_matter_aliases(), expected, "{yaml}");
            assert_eq!(doc.to_bytes(), source.as_bytes());
        }
        for source in
            ["aliases: [body]\n", "body\n\n---\naliases: [body]\n---\n", "---\naliases: [unclosed]\n"]
        {
            assert!(Document::from_text(source).front_matter_aliases().is_empty(), "{source}");
        }
    }

    #[test]
    fn front_matter_title_decodes_yaml_and_excludes_trailing_comments() {
        for (src, raw, expected) in [
            ("---\ntitle: 'Sam''s note' # keep\n---", "Sam''s note", "Sam's note"),
            ("---\ntitle: \"a\\\"b\\\\c\" # keep\n---", "a\\\"b\\\\c", "a\"b\\c"),
            ("---\ntitle: New title # keep\n---", "New title", "New title"),
        ] {
            let (range, title) = front_matter_title(src).unwrap();
            assert_eq!(&src[range], raw);
            assert_eq!(title, expected);
        }
    }

    #[test]
    fn front_matter_title_value_range() {
        let src = "---\ntags: [a]\ntitle: 我的标题\n---";
        let (r, t) = front_matter_title(src).unwrap();
        assert_eq!(t, "我的标题");
        assert_eq!(&src[r], "我的标题");
        let src = "---\ntitle:   \"quoted: yes\"  \n---";
        let (r, t) = front_matter_title(src).unwrap();
        assert_eq!(t, "quoted: yes");
        assert_eq!(&src[r], "quoted: yes");
        assert!(front_matter_title("---\nsubtitle: x\n---").is_none());
        let (r, t) = front_matter_title("---\ntitle:\n---").unwrap();
        assert_eq!(t, "");
        assert!(r.is_empty());

        let doc = Document::from_text("---\ntitle: T\n---\n\nbody\n");
        let (r, t) = doc.front_matter_title().unwrap();
        assert_eq!(t, "T");
        assert_eq!(doc.slice(r).to_string(), "T");
        assert_eq!(doc.title_or("file"), "T");
        assert_eq!(Document::from_text("plain\n").title_or("file"), "file");
    }

    const DOC: &str = "# 标题\n\n第一段。\n\n- a\n- b\n\n第三段。\n";

    #[test]
    fn parse_on_construct_and_ranges_follow_edits() {
        let mut d = Document::from_text(DOC);
        assert_eq!(d.blocks.roots.len(), 4);
        let para = d.blocks.roots[1].clone();
        assert_eq!(d.block_text(&para), "第一段。");

        // 在标题里插字：段落区间整体后移，块树未重解析但区间已正确
        d.edit(Edit::insert("# 标题".len(), "！")).unwrap();
        assert!(d.is_parse_stale());
        assert_eq!(d.block_text(&para), "第一段。");
        assert_eq!(d.to_string(), "# 标题！\n\n第一段。\n\n- a\n- b\n\n第三段。\n");
    }

    #[test]
    fn block_ids_survive_reparse() {
        let mut d = Document::from_text(DOC);
        let before: Vec<(BlockId, BlockKind)> =
            d.blocks.iter().map(|(_, b)| (b.id, b.kind.clone())).collect();
        // 改第一段的内容
        let r = d.range_of(&d.blocks.roots[1]);
        d.edit(Edit::insert(r.end, "更多。")).unwrap();
        d.reparse();
        let after: Vec<(BlockId, BlockKind)> = d.blocks.iter().map(|(_, b)| (b.id, b.kind.clone())).collect();
        assert_eq!(before.len(), after.len());
        // 未改动的块 id 不变（精确匹配）；改动的段落靠位置匹配也沿用了 id
        assert_eq!(before, after);
    }

    #[test]
    fn new_block_gets_new_id_and_others_keep_theirs() {
        let mut d = Document::from_text(DOC);
        let ids_before: Vec<BlockId> = d.blocks.roots.iter().map(|b| b.id).collect();
        d.edit(Edit::insert(d.len(), "\n新段落。\n")).unwrap();
        d.reparse();
        let ids_after: Vec<BlockId> = d.blocks.roots.iter().map(|b| b.id).collect();
        assert_eq!(ids_after.len(), 5);
        assert_eq!(&ids_after[..4], &ids_before[..]);
        assert!(!ids_before.contains(&ids_after[4]));
    }

    #[test]
    fn undo_redo_roundtrip() {
        let mut d = Document::from_text("abc");
        d.edit(Edit::insert(3, "d")).unwrap();
        d.edit_group(vec![Edit::delete(0..1), Edit::insert(0, "X")]).unwrap();
        assert_eq!(d.to_string(), "Xbcd");
        assert!(d.undo().is_some());
        assert_eq!(d.to_string(), "abcd");
        assert!(d.undo().is_some());
        assert_eq!(d.to_string(), "abc");
        assert!(d.undo().is_none());
        assert!(d.redo().is_some());
        assert!(d.redo().is_some());
        assert_eq!(d.to_string(), "Xbcd");
        assert!(d.redo().is_none());
    }

    #[test]
    fn pending_cut_restores_anchors_across_disjoint_edits_and_rebases_history() {
        let mut doc = Document::from_text("前面\n\n剪切\n\n后面\n");
        doc.edit_transaction(vec![Edit::delete(8..16), Edit::insert(0, "metadata\n")], "cut").unwrap();
        doc.edit(Edit::insert(doc.len(), "新增🦀\n")).unwrap();
        doc.edit(Edit::insert(9, "开头\n")).unwrap();
        let cut_text = doc.to_string();
        let mut restored = doc.without_transaction("cut").unwrap();
        assert_eq!(restored.to_string(), "开头\n前面\n\n剪切\n\n后面\n新增🦀\n");
        assert_eq!(doc.to_string(), cut_text, "planning must not modify the original");
        restored.undo();
        assert_eq!(restored.to_string(), "前面\n\n剪切\n\n后面\n新增🦀\n");
        restored.undo();
        assert_eq!(restored.to_string(), "前面\n\n剪切\n\n后面\n");
        assert!(!restored.can_undo());
        restored.redo();
        restored.redo();
        assert_eq!(restored.to_string(), "开头\n前面\n\n剪切\n\n后面\n新增🦀\n");
    }

    #[test]
    fn pending_cut_rejects_edits_covering_restoration_boundary() {
        let mut doc = Document::from_text("beforeCUTafter");
        doc.edit_transaction(vec![Edit::delete(6..9)], "cut").unwrap();
        doc.edit(Edit::replace(5..8, "overlap")).unwrap();
        assert!(doc.without_transaction("cut").is_err());
        doc.undo();
        doc.edit(Edit::insert(6, "new")).unwrap();
        assert_eq!(doc.without_transaction("cut").unwrap().to_string(), "beforeCUTnewafter");
    }

    #[test]
    fn transactions_amend_atomically_and_isolate_later_typing() {
        let mut doc = Document::from_text("before");
        doc.edit_transaction(vec![Edit::replace(0..6, "cut")], "move").unwrap();
        doc.amend_transaction(vec![Edit::insert(3, " pasted")], "move").unwrap();
        let snapshot = doc.to_string();
        assert!(doc.amend_transaction(vec![Edit::insert(99, "bad")], "move").is_err());
        assert_eq!(doc.to_string(), snapshot);
        doc.edit_coalescing(Edit::insert(doc.len(), "!")).unwrap();
        assert_eq!(doc.history_transaction(false), None);
        doc.undo();
        assert_eq!(doc.history_transaction(false), Some("move"));
        doc.undo();
        assert_eq!(doc.to_string(), "before");
        assert_eq!(doc.history_transaction(true), Some("move"));
        doc.redo();
        assert_eq!(doc.to_string(), snapshot);
    }

    #[test]
    fn undo_redo_report_affected_range() {
        let mut d = Document::from_text("abc");
        d.edit(Edit::insert(3, "def")).unwrap();
        // 撤销插入 → 删除，受影响区间收缩为插入点
        assert_eq!(d.undo(), Some(3..3));
        // 重做 → 插入的新文本区间
        assert_eq!(d.redo(), Some(3..6));
        // 合并组：三个字符依次输入，撤销后回到起点
        d.edit(Edit::insert(0, "1")).unwrap();
        d.edit_coalescing(Edit::insert(1, "2")).unwrap();
        d.edit_coalescing(Edit::insert(2, "3")).unwrap();
        assert_eq!(d.to_string(), "123abcdef");
        assert_eq!(d.undo(), Some(0..0));
        assert_eq!(d.redo(), Some(0..3));
        // 替换：撤销后区间是原文本的位置
        d.edit(Edit::replace(0..3, "X")).unwrap();
        assert_eq!(d.to_string(), "Xabcdef");
        assert_eq!(d.undo(), Some(0..3));
    }

    #[test]
    fn coalesced_edits_undo_together() {
        let mut d = Document::from_text("");
        d.edit(Edit::insert(0, "a")).unwrap();
        d.edit_coalescing(Edit::insert(1, "b")).unwrap();
        d.edit_coalescing(Edit::insert(2, "c")).unwrap();
        d.edit(Edit::insert(3, "!")).unwrap();
        assert_eq!(d.to_string(), "abc!");
        assert!(d.undo().is_some());
        assert_eq!(d.to_string(), "abc");
        assert!(d.undo().is_some());
        assert_eq!(d.to_string(), "");
        assert!(d.redo().is_some());
        assert_eq!(d.to_string(), "abc");
        // 没有上一组时自成一组
        let mut e = Document::from_text("x");
        e.edit_coalescing(Edit::insert(1, "y")).unwrap();
        assert!(e.undo().is_some());
        assert_eq!(e.to_string(), "x");
    }

    #[test]
    fn invalid_group_is_rolled_back() {
        let mut d = Document::from_text("abc");
        let err = d.edit_group(vec![Edit::insert(0, "雪 "), Edit::delete(0..99)]).unwrap_err();
        assert!(matches!(err, EditError::OutOfBounds { .. }));
        assert_eq!(d.to_string(), "abc");
        assert_eq!(d.word_count(), 1);
        assert!(!d.can_undo());
    }

    #[test]
    fn stale_parse_is_rejected() {
        let mut d = Document::from_text(DOC);
        let snap = d.snapshot();
        d.edit(Edit::insert(0, "x")).unwrap();
        let out = snap.parse();
        assert!(!d.apply_parse(snap.version(), out));
        assert!(d.is_parse_stale());
        d.reparse();
        assert!(!d.is_parse_stale());
    }

    #[test]
    fn block_at_finds_deepest() {
        let d = Document::from_text(DOC);
        let off = DOC.find("- b").unwrap() + 2;
        let b = d.block_at(off).unwrap();
        assert_eq!(b.kind, BlockKind::Paragraph);
        assert_eq!(d.block_text(b), "b");
        // 块尾（闭区间）
        let heading = &d.blocks.roots[0];
        assert_eq!(d.block_at(d.range_of(heading).end).unwrap().id, heading.id);
    }

    #[test]
    fn bytes_roundtrip_preserves_crlf_and_bom() {
        let bytes = b"\xEF\xBB\xBF# a\r\n\r\nb\r\n";
        let d = Document::from_bytes(bytes).unwrap();
        assert_eq!(d.to_bytes(), bytes);
        assert_eq!(d.blocks.roots.len(), 2);
    }
}
