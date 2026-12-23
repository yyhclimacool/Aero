//! 未链接提及：别的笔记里出现了当前笔记的名字，但没有链接过来。
//!
//! 只认正文里看得见的文字：front matter、代码、图片 alt、任何链接（wikilink、Markdown 链接的
//! 标签与地址、自动链接）与 `{...}` 属性里的名字都不算；标题算正文。

use std::ops::Range;

use crate::parse::plain_text_ranges;

/// 一处未链接提及。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    /// 命中文字在原文里的字节区间。
    pub range: Range<usize>,
    /// 命中的候选名字。
    pub name: String,
}

/// 在 `text` 的正文里找 `names` 的未链接出现。匹配忽略大小写；名字两端是 ASCII 字母、数字或
/// `_` 时要求词边界，其余（中文等）按子串匹配；同一处只留最长的名字。
pub fn mentions<S: AsRef<str>>(text: &str, names: &[S]) -> Vec<Mention> {
    let names: Vec<&str> =
        names.iter().map(|name| name.as_ref().trim()).filter(|name| !name.is_empty()).collect();
    let mut found = Vec::new();
    if names.is_empty() {
        return found;
    }
    for range in plain_text_ranges(text) {
        let Some(haystack) = text.get(range.clone()) else { continue };
        for name in &names {
            let needle: Vec<char> = name.chars().collect();
            for (offset, _) in haystack.char_indices() {
                let start = range.start + offset;
                let Some(end) = matched_end(haystack, offset, &needle) else { continue };
                let end = range.start + end;
                if !boundaries_ok(text, start, end) {
                    continue;
                }
                found.push(Mention { range: start..end, name: (*name).to_owned() });
            }
        }
    }
    found.sort_by(|a, b| a.range.start.cmp(&b.range.start).then(b.range.end.cmp(&a.range.end)));
    let mut out: Vec<Mention> = Vec::new();
    for mention in found {
        if out.last().is_some_and(|last| mention.range.start < last.range.end) {
            continue;
        }
        out.push(mention);
    }
    out
}

/// `haystack[at..]` 是否按忽略大小写匹配 `needle`；匹配时返回消耗的字节数。
fn matched_end(haystack: &str, at: usize, needle: &[char]) -> Option<usize> {
    let mut end = at;
    let mut chars = haystack[at..].char_indices();
    for want in needle {
        let (offset, c) = chars.next()?;
        if !c.to_lowercase().eq(want.to_lowercase()) {
            return None;
        }
        end = at + offset + c.len_utf8();
    }
    Some(end)
}

fn boundaries_ok(text: &str, start: usize, end: usize) -> bool {
    let first = text[start..].chars().next();
    let last = text[..end].chars().next_back();
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    let word = |c: Option<char>| c.is_some_and(is_word);
    (!word(first) || !word(before)) && (!word(last) || !word(after))
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str, names: &[&str]) -> Vec<(usize, usize, String)> {
        mentions(text, names).into_iter().map(|m| (m.range.start, m.range.end, m.name)).collect()
    }

    #[test]
    fn plain_mentions_are_found_case_insensitively_with_word_boundaries() {
        let text = "我在用 Aero 写笔记，aero 的 CLI 很好用。AeroX 不算，xAero 也不算，Aero。";
        assert_eq!(
            found(text, &["Aero"]),
            vec![(10, 14, "Aero".to_owned()), (27, 31, "Aero".to_owned()), (85, 89, "Aero".to_owned())]
        );
    }

    #[test]
    fn links_code_front_matter_and_attributes_are_not_mentions() {
        let text = "---\ntitle: Aero\n---\n\n# Aero 标题\n\n正文提到 Aero。[[Aero]] 与 [[Aero|别名]]、\
            [Aero](https://aero.example)、![Aero](aero.png)、`Aero`、<https://aero.example>、\
            https://aero.example/Aero 都不算。\n\n```\nAero\n```\n\n属性 {title=\"Aero\"} 也不算。\n";
        assert_eq!(found(text, &["Aero"]), vec![(23, 27, "Aero".to_owned()), (49, 53, "Aero".to_owned())]);
    }

    #[test]
    fn the_longest_name_wins_and_matches_never_overlap() {
        let text = "Aero 笔记 很好，Aero 也好。";
        assert_eq!(
            found(text, &["Aero", "Aero 笔记"]),
            vec![(0, 11, "Aero 笔记".to_owned()), (21, 25, "Aero".to_owned())]
        );
    }

    #[test]
    fn cjk_names_match_as_substrings_and_latin_names_next_to_cjk_still_match() {
        assert_eq!(found("我的中文笔记很好", &["中文笔记"]), vec![(6, 18, "中文笔记".to_owned())]);
        assert_eq!(found("这是Aero项目", &["Aero"]), vec![(6, 10, "Aero".to_owned())]);
    }

    #[test]
    fn empty_names_and_blank_candidates_are_ignored() {
        assert!(found("Aero", &[]).is_empty());
        assert!(found("Aero", &["", "  "]).is_empty());
        assert!(found("", &["Aero"]).is_empty());
    }
}
