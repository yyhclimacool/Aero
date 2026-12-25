//! 保存基线、本地缓冲和外部文本的三方合并。

use std::time::{Duration, Instant};

const MAX_DIFF_BYTES: usize = 8 * 1024 * 1024;
const MAX_REFINEMENT_BYTES: usize = 128 * 1024;
const MAX_EDITS: usize = 2048;
const DIFF_BUDGET: Duration = Duration::from_millis(100);

/// 合并不重叠的字素修改，冲突或超出预算时不返回带冲突标记的正文。
pub fn merge(base: &str, local: &str, remote: &str) -> Option<String> {
    if local == remote || base == remote {
        return Some(local.to_owned());
    }
    if base == local {
        return Some(remote.to_owned());
    }
    if base.len().saturating_add(local.len()).saturating_add(remote.len()) > MAX_DIFF_BYTES {
        return None;
    }
    let deadline = Instant::now() + DIFF_BUDGET;
    let mut combined = edits_with_deadline(base, local, deadline);
    for change in edits_with_deadline(base, remote, deadline) {
        if combined.iter().any(|existing| existing == &change) {
            continue;
        }
        if combined.iter().any(|existing| {
            if existing.range.is_empty() || change.range.is_empty() {
                existing.range.start <= change.range.end && change.range.start <= existing.range.end
            } else {
                existing.range.start < change.range.end && change.range.start < existing.range.end
            }
        }) {
            return None;
        }
        combined.push(change);
    }
    combined.sort_by_key(|edit| (std::cmp::Reverse(edit.range.start), std::cmp::Reverse(edit.range.end)));
    let mut merged = String::with_capacity(base.len());
    let mut offset = 0;
    for edit in combined.into_iter().rev() {
        merged.push_str(&base[offset..edit.range.start]);
        merged.push_str(&edit.text);
        offset = edit.range.end;
    }
    merged.push_str(&base[offset..]);
    Some(merged)
}

/// 返回按起点降序排列的字素编辑，可直接交给 Document::edit_group。
pub fn edits(before: &str, after: &str) -> Vec<crate::Edit> {
    edits_with_deadline(before, after, Instant::now() + DIFF_BUDGET)
}

fn edits_with_deadline(before: &str, after: &str, deadline: Instant) -> Vec<crate::Edit> {
    if before == after {
        return Vec::new();
    }
    let replacement = || vec![crate::Edit::replace(0..before.len(), after)];
    if before.len().saturating_add(after.len()) > MAX_DIFF_BYTES || Instant::now() >= deadline {
        return replacement();
    }
    let diff = similar::TextDiff::configure().deadline(deadline).diff_lines(before, after);
    let Some(changes) = collect_changes(&diff, 0) else { return replacement() };
    let mut out = Vec::new();
    for edit in changes {
        let old = &before[edit.range.clone()];
        if old.len().saturating_add(edit.text.len()) > MAX_REFINEMENT_BYTES || Instant::now() >= deadline {
            out.push(edit);
        } else {
            let diff = similar::TextDiff::configure().deadline(deadline).diff_graphemes(old, &edit.text);
            let Some(refined) = collect_changes(&diff, edit.range.start) else { return replacement() };
            out.extend(refined);
        }
        if out.len() > MAX_EDITS {
            return replacement();
        }
    }
    out.sort_by_key(|edit| (std::cmp::Reverse(edit.range.start), std::cmp::Reverse(edit.range.end)));
    out
}

fn collect_changes<'src>(
    diff: &similar::TextDiff<'src, 'src, 'src, str>,
    mut offset: usize,
) -> Option<Vec<crate::Edit>> {
    use similar::ChangeTag;
    let mut pending: Option<crate::Edit> = None;
    let mut changes = Vec::new();
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {
                changes.extend(pending.take());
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
        if changes.len() > MAX_EDITS {
            return None;
        }
    }
    changes.extend(pending);
    (changes.len() <= MAX_EDITS).then_some(changes)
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
    fn character_merge_combines_disjoint_changes_on_the_same_line() {
        for (base, local, remote, expected) in [
            ("alpha beta\n", "ALPHA beta\n", "alpha BETA\n", "ALPHA BETA\n"),
            ("abc", "aXbc", "abYc", "aXbYc"),
            ("abcdef", "abef", "abcdeF", "abeF"),
            (
                "姓名：张三，年龄：20\n",
                "姓名：李四，年龄：20\n",
                "姓名：张三，年龄：21\n",
                "姓名：李四，年龄：21\n",
            ),
            ("one two three", "ONE two THREE", "ONE TWO three", "ONE TWO THREE"),
            ("", "new", "new", "new"),
            ("", "", "new", "new"),
        ] {
            assert_eq!(merge(base, local, remote).as_deref(), Some(expected), "{base:?}");
            assert_eq!(merge(base, remote, local).as_deref(), Some(expected), "symmetric: {base:?}");
        }
    }

    #[test]
    fn character_edits_preserve_graphemes_and_separate_same_line_regions() {
        let before = "abc def";
        assert_eq!(
            edits(before, "Abc deF"),
            vec![crate::Edit::replace(6..7, "F"), crate::Edit::replace(0..1, "A")]
        );
        for (base, local, remote, expected) in [
            ("e\u{301} 👩‍💻 end", "é 👩‍💻 end", "e\u{301} 👩‍💻 END", "é 👩‍💻 END"),
            ("甲👩‍💻乙", "甲👩‍🔬乙", "甲👩‍💻丙", "甲👩‍🔬丙"),
        ] {
            assert_eq!(merge(base, local, remote).as_deref(), Some(expected));
        }
        assert!(merge("e\u{301}", "a\u{301}", "e\u{300}").is_none());
        assert!(merge("👩‍💻", "👨‍💻", "👩‍🔬").is_none());
    }

    #[test]
    fn character_merge_rejects_overlapping_replacements_deletions_and_insertions() {
        for (base, local, remote) in [
            ("abc", "aXc", "aYc"),
            ("abc", "aXbc", "aYbc"),
            ("abc", "ac", "abXc"),
            ("abc", "ac", "aXbc"),
            ("a", "local", "remote"),
            ("abcde", "ae", "abXde"),
            ("abcde", "ade", "abXcde"),
            ("", "local", "remote"),
        ] {
            assert!(merge(base, local, remote).is_none(), "{base:?}");
            assert!(merge(base, remote, local).is_none(), "symmetric: {base:?}");
        }
    }

    #[test]
    fn oversized_three_way_inputs_refuse_without_discarding_fast_path_versions() {
        let base = "body\n".repeat(600_000);
        let local = format!("LOCAL\n{}", &base[5..]);
        let remote = format!("{}REMOTE\n", &base[..base.len() - 5]);
        assert!(merge(&base, &local, &remote).is_none());
        assert_eq!(merge(&base, &local, &base).as_deref(), Some(local.as_str()));
        assert_eq!(merge(&base, &base, &remote).as_deref(), Some(remote.as_str()));
    }

    #[test]
    fn expired_character_diff_replays_as_a_conservative_replacement() {
        let before = "abc def\n中文\n";
        let after = "Abc deF\n中文 changed\n";
        let changes =
            edits_with_deadline(before, after, std::time::Instant::now() - std::time::Duration::from_secs(1));
        assert_eq!(changes, vec![crate::Edit::replace(0..before.len(), after)]);
        let mut doc = crate::Document::from_text(before);
        doc.edit_group(changes).unwrap();
        assert_eq!(doc.to_string(), after);
    }

    proptest::proptest! {
        #[test]
        fn character_edits_replay_arbitrary_unicode_sources(
            before in proptest::collection::vec(proptest::sample::select(vec!["a", "b", "中", "e\u{301}", "👩‍💻", "\n", " "]), 0..40),
            after in proptest::collection::vec(proptest::sample::select(vec!["a", "b", "中", "e\u{301}", "👩‍💻", "\n", " "]), 0..40),
            remote in proptest::collection::vec(proptest::sample::select(vec!["a", "b", "中", "e\u{301}", "👩‍💻", "\n", " "]), 0..40),
        ) {
            let before = before.concat(); let after = after.concat(); let remote = remote.concat();
            let changes = edits(&before, &after);
            proptest::prop_assert!(changes.windows(2).all(|pair| pair[1].range.end <= pair[0].range.start));
            let mut doc = crate::Document::from_text(&before);
            doc.edit_group(changes).unwrap();
            proptest::prop_assert_eq!(doc.to_string(), after.clone());
            proptest::prop_assert_eq!(merge(&before, &after, &remote), merge(&before, &remote, &after));
            proptest::prop_assert_eq!(merge(&before, &after, &before), Some(after));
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
        for (base, local, remote) in [("a\nb\n", "local\nb\n", "remote\nb\n"), ("a b\n", "A b\n", "X b\n")] {
            assert!(merge(base, local, remote).is_none());
        }
    }
}
