//! 保存基线、本地缓冲和外部文本的三方合并。

/// 合并不同文本行上的修改，发生冲突时不返回带冲突标记的正文。
pub fn merge(base: &str, local: &str, remote: &str) -> Option<String> {
    let mut combined = edits(base, local);
    for change in edits(base, remote) {
        if combined.iter().any(|existing| existing == &change) {
            continue;
        }
        if combined.iter().any(|existing| {
            (existing.range.is_empty()
                && change.range.is_empty()
                && existing.range.start == change.range.start)
                || (existing.range.start < change.range.end && change.range.start < existing.range.end)
        }) {
            return None;
        }
        combined.push(change);
    }
    combined.sort_by_key(|edit| (std::cmp::Reverse(edit.range.start), std::cmp::Reverse(edit.range.end)));
    let mut merged = base.to_owned();
    for edit in combined {
        merged.replace_range(edit.range, &edit.text);
    }
    Some(merged)
}

/// 返回按起点降序排列的行级编辑，可直接交给 Document::edit_group。
pub fn edits(before: &str, after: &str) -> Vec<crate::Edit> {
    use similar::{ChangeTag, TextDiff};
    let mut offset = 0;
    let mut pending: Option<crate::Edit> = None;
    let mut changes = Vec::new();
    for change in TextDiff::from_lines(before, after).iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {
                if let Some(edit) = pending.take() {
                    changes.push(edit);
                }
                offset += change.value().len();
            }
            ChangeTag::Delete => {
                let edit = pending.get_or_insert_with(|| crate::Edit::replace(offset..offset, ""));
                offset += change.value().len();
                edit.range.end = offset;
            }
            ChangeTag::Insert => pending
                .get_or_insert_with(|| crate::Edit::replace(offset..offset, ""))
                .text
                .push_str(change.value()),
        }
    }
    changes.extend(pending);
    let mut out = Vec::new();
    for edit in changes {
        let old: Vec<_> = before[edit.range.clone()].split_inclusive('\n').collect();
        let new: Vec<_> = edit.text.split_inclusive('\n').collect();
        if !old.is_empty() && old.len() == new.len() {
            let mut start = edit.range.start;
            // 相邻替换拆成行，避免把双方相同的改动扩大成整段冲突。
            for (old, new) in old.into_iter().zip(new) {
                if old != new {
                    out.push(crate::Edit::replace(start..start + old.len(), new));
                }
                start += old.len();
            }
        } else {
            out.push(edit);
        }
    }
    out.sort_by_key(|edit| (std::cmp::Reverse(edit.range.start), std::cmp::Reverse(edit.range.end)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_way_merge_preserves_disjoint_changes_and_shared_edits() {
        for (base, local, remote, expected) in [
            ("a\nb\nc\n", "A\nb\nC\n", "a\nB\nc\n", "A\nB\nC\n"),
            ("a\nb\nc\n", "A\nb\nc\n", "A\nB\nc\n", "A\nB\nc\n"),
            ("一\n二\n三\n", "本地\n二\n三\n", "一\n二\n外部\n", "本地\n二\n外部\n"),
            ("a\nb", "A\nb", "a\nB", "A\nB"),
            ("base\n", "base\n", "remote\n", "remote\n"),
            ("base\n", "local\n", "local\n", "local\n"),
        ] {
            assert_eq!(merge(base, local, remote).as_deref(), Some(expected), "base={base:?}");
        }
    }

    #[test]
    fn merged_edits_replay_unicode_and_insertions_in_document_order() {
        let before = "一\n二\n三\n";
        let after = "新增\n一\n变化\n三\n末尾\n";
        let mut doc = crate::Document::from_text(before);
        doc.edit_group(edits(before, after)).unwrap();
        assert_eq!(doc.to_string(), after);
    }

    #[test]
    fn three_way_merge_refuses_overlaps_without_inserting_conflict_markers() {
        for (base, local, remote) in [("a\nb\n", "local\nb\n", "remote\nb\n"), ("a b\n", "A b\n", "a B\n")] {
            assert!(merge(base, local, remote).is_none());
        }
    }
}
