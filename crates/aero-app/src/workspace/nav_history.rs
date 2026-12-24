//! 浏览历史（`ui_design.md` 3.3）：按标签页记录，粒度到「笔记 + 块」。
//!
//! 点链接、搜索结果、反链都入栈；搜索里 ↑↓ 的预览不入栈。块按
//! `aero_core::index::indexable_leaves` 的序号记（与搜索命中的 `ord` 同一套编号），
//! 笔记之后被编辑时序号会漂移，`Editor::reveal_indexed_block` 对越界有兜底。

use super::*;

/// 一条浏览记录：哪篇笔记、当时在哪个块（`None` = 笔记开头）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) path: WorkspacePath,
    pub(super) ordinal: Option<u32>,
}

#[derive(Clone, Default)]
pub(super) struct NavHistory {
    entries: Vec<Entry>,
    /// 当前所在条目；`entries` 为空时无意义
    index: usize,
}

/// 最多留这么多条，超出时丢掉最旧的
const LIMIT: usize = 100;

impl NavHistory {
    /// 从 `from` 走到 `to`：当前条目更新成离开时的实际位置，前进方向上的旧条目作废，再压入目的地。
    pub(super) fn record(&mut self, from: Entry, to: Entry) {
        if self.entries.is_empty() {
            self.entries.push(from.clone());
            self.index = 0;
        }
        self.entries.truncate(self.index + 1);
        self.entries[self.index] = from;
        if self.entries.last() != Some(&to) {
            self.entries.push(to);
        }
        self.index = self.entries.len() - 1;
        if self.entries.len() > LIMIT {
            let drop = self.entries.len() - LIMIT;
            self.entries.drain(..drop);
            self.index -= drop;
        }
    }

    /// 往回走一步；已经在最前面时返回 `None`。
    pub(super) fn back(&mut self) -> Option<&Entry> {
        if self.index == 0 {
            return None;
        }
        self.index -= 1;
        self.entries.get(self.index)
    }

    /// 往前走一步；已经在最后面时返回 `None`。
    pub(super) fn forward(&mut self) -> Option<&Entry> {
        if self.index + 1 >= self.entries.len() {
            return None;
        }
        self.index += 1;
        self.entries.get(self.index)
    }

    /// 同一篇笔记里换了位置：只更新当前条目，不新增。
    pub(super) fn touch(&mut self, path: &WorkspacePath, ordinal: Option<u32>) {
        if let Some(entry) = self.entries.get_mut(self.index)
            && &entry.path == path
        {
            entry.ordinal = ordinal;
        }
    }
}
