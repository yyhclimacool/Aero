//! 标签重命名：一篇笔记里把某个标签改成另一个，只动命中标签的那几个字节。
//!
//! 行内 `#tag` 走索引同一套规则；front matter 只改顶层的 `tags` / `tag`，
//! 注释、未知键、引号与原样排版都留在原处。读不懂的形状不猜，整条属性报给调用方。

use crate::front_matter::{Property, Value, closing_quote, decode_double, key_line};
use crate::index::{normalize_tag, tag_spans};
use crate::{Document, Edit};

/// 一篇笔记的改名结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rename {
    /// 文档坐标里的无损编辑，按起点降序（可直接交给 [`Document::edit_group`]）。
    pub edits: Vec<Edit>,
    /// 读不懂、因此没动的属性键。
    pub unreadable: Vec<String>,
}

/// 用户输入的标签名 → 索引认的标签名（小写、不含 `#`）；不合法时给出原因。
pub fn normalize(input: &str) -> Result<String, String> {
    let input = input.trim();
    let name = input.strip_prefix('#').unwrap_or(input);
    if name.is_empty() {
        return Err("标签名不能为空".into());
    }
    normalize_tag(name).ok_or_else(|| "标签名只能包含字母、数字与 - _ /，且不能以数字开头".into())
}

/// 把 `doc` 里的 `old` 标签改成 `new`，返回文档坐标里的无损编辑。
pub fn rename(doc: &Document, old: &str, new: &str) -> Result<Rename, String> {
    let old = normalize(old)?;
    let new = normalize(new)?;
    if old == new {
        return Err(format!("#{old} 已经是这个标签了"));
    }
    let mut plan = Rename::default();
    for span in tag_spans(&doc.to_string()) {
        if span.tag == old {
            plan.edits.push(Edit::replace(span.range.start + 1..span.range.end, new.clone()));
        }
    }
    let properties = crate::front_matter::properties(doc);
    for key in ["tags", "tag"] {
        let found: Vec<&Property> = properties.iter().filter(|property| property.key == key).collect();
        match found.as_slice() {
            [] => {}
            // 重复键不猜：索引按 YAML 读不出这种属性，改了也对不上。
            [_, _, ..] => plan.unreadable.push(key.to_owned()),
            [property] => match property_edits(doc, property, &old, &new) {
                Some(edits) => plan.edits.extend(edits),
                None => plan.unreadable.push(key.to_owned()),
            },
        }
    }
    plan.edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
    Ok(plan)
}

/// 一条 `tags` / `tag` 记录里命中标签的编辑；读不懂（复杂结构、未闭合或带转义的引号）时返回 `None`。
fn property_edits(doc: &Document, property: &Property, old: &str, new: &str) -> Option<Vec<Edit>> {
    let source = doc.slice(property.range.clone()).to_string();
    let head = source.lines().next()?;
    let body = head[key_line(head)?.1..].trim();
    if body.starts_with('[') && !body.ends_with(']') {
        return None;
    }
    match &property.value {
        Value::Mapping { .. } => return None,
        Value::List { items, .. } if items.iter().any(|item| !matches!(item, Value::Scalar { .. })) => {
            return None;
        }
        // Legacy flow tags permit an unquoted #tag that is not valid YAML.
        Value::Other
            if !(body.starts_with("[#") && body.ends_with(']') && !body.contains(['&', '*', '!', '{'])) =>
        {
            return None;
        }
        _ => {}
    }
    let mut scanner = Scanner { old, new, edits: Vec::new(), depth: 0 };
    let mut offset = property.range.start;
    for (index, line) in source.split('\n').enumerate() {
        let from = if index == 0 { key_line(line)?.1 } else { item_start(line) };
        if !scanner.line(line, from, offset) {
            return None;
        }
        offset += line.len() + 1;
    }
    // 跨行的流式列表不猜：只有闭合在同一行里才敢改。
    (scanner.depth == 0).then_some(scanner.edits)
}

/// 续行从哪儿开始扫：跳过缩进与块式列表的 `- ` 标记。
fn item_start(line: &str) -> usize {
    let indent = line.len() - line.trim_start_matches(' ').len();
    match line[indent..].strip_prefix('-') {
        Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => indent + 1,
        _ => indent,
    }
}

struct Scanner<'a> {
    old: &'a str,
    new: &'a str,
    edits: Vec<Edit>,
    /// 流式列表的嵌套深度；行首开始、跨行未闭合时读不懂。
    depth: usize,
}

impl Scanner<'_> {
    /// 扫一行（`from` 是行内起点，`base` 是这一行在文档里的偏移）。读不懂时返回 `false`。
    fn line(&mut self, line: &str, from: usize, base: usize) -> bool {
        let mut index = from;
        // 只有行首或空白之后的 `#` 才是 YAML 注释。
        let mut boundary = true;
        while let Some(c) = line[index..].chars().next() {
            let len = c.len_utf8();
            if c.is_whitespace() {
                boundary = true;
                index += len;
            } else if c == '#' && boundary {
                break;
            } else if c == ',' || matches!(c, '[' | ']' | '{' | '}') {
                match c {
                    '[' | '{' => self.depth += 1,
                    ']' | '}' => self.depth = self.depth.saturating_sub(1),
                    _ => {}
                }
                boundary = false;
                index += len;
            } else if c == '"' || c == '\'' {
                let Some(end) = closing_quote(&line[index + 1..], c) else { return false };
                let inner = &line[index + 1..index + 1 + end];
                let decoded = if c == '"' { decode_double(inner) } else { Some(inner.replace("''", "'")) };
                // 带转义时解码结果与源码对不上，改不了。
                if decoded.as_deref() != Some(inner) {
                    return false;
                }
                self.quoted(inner, base + index + 1);
                index += end + 2;
                boundary = false;
            } else {
                let start = index;
                while let Some(next) = line[index..].chars().next() {
                    if next.is_whitespace()
                        || next == ','
                        || (self.depth > 0 && matches!(next, '[' | ']' | '{' | '}'))
                    {
                        break;
                    }
                    index += next.len_utf8();
                }
                self.token(&line[start..index], base + start);
                boundary = false;
            }
        }
        true
    }

    /// 引号里的内容按索引的规则拆成标签（`,`、空格、tab 分隔）。
    fn quoted(&mut self, inner: &str, base: usize) {
        let mut start = None;
        for (offset, c) in inner.char_indices() {
            if matches!(c, ',' | ' ' | '\t') {
                if let Some(begin) = start.take() {
                    self.token(&inner[begin..offset], base + begin);
                }
            } else if start.is_none() {
                start = Some(offset);
            }
        }
        if let Some(begin) = start {
            self.token(&inner[begin..], base + begin);
        }
    }

    fn token(&mut self, text: &str, at: usize) {
        let name = text.strip_prefix('#').unwrap_or(text);
        if normalize_tag(name).as_deref() == Some(self.old) {
            let skip = text.len() - name.len();
            self.edits.push(Edit::replace(at + skip..at + text.len(), self.new.to_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renamed(source: &str, old: &str, new: &str) -> String {
        let mut doc = Document::from_text(source);
        let plan = rename(&doc, old, new).unwrap();
        assert!(plan.unreadable.is_empty(), "{:?}", plan.unreadable);
        doc.edit_group(plan.edits).unwrap();
        doc.reparse();
        doc.to_string()
    }

    #[test]
    fn renames_front_matter_and_inline_tags_without_touching_anything_else() {
        let source = "---\n# 顶部备注\ntitle: 笔记\ntags:\n  - rust\n  - cli\ntag: rust  # 行尾备注\naliases: [rust]\n---\n\n正文 #rust 与 #rust/cli。\n";
        assert_eq!(
            renamed(source, "rust", "systems"),
            "---\n# 顶部备注\ntitle: 笔记\ntags:\n  - systems\n  - cli\ntag: systems  # 行尾备注\naliases: [rust]\n---\n\n正文 #systems 与 #rust/cli。\n"
        );
    }

    #[test]
    fn keeps_quotes_and_splits_values_the_way_the_index_does() {
        let source = "---\ntags: [#rust, \"rust\", 'rust', rust, \"rust cli\"]\n---\n\n正文\n";
        assert_eq!(
            renamed(source, "rust", "systems"),
            "---\ntags: [#systems, \"systems\", 'systems', systems, \"systems cli\"]\n---\n\n正文\n"
        );
    }

    #[test]
    fn front_matter_comments_and_other_keys_are_not_tags() {
        let source = "---\ntags: rust # rust 在备注里\ntag: #rust\nother: rust\n---\n\n正文\n";
        assert_eq!(
            renamed(source, "rust", "systems"),
            "---\ntags: systems # rust 在备注里\ntag: #rust\nother: rust\n---\n\n正文\n"
        );
    }

    #[test]
    fn inline_rules_follow_the_index() {
        for text in [
            "# 标题 #rust",
            "`#rust`",
            "```\n#rust\n```",
            "    #rust",
            "正文 \\#rust",
            "[x](https://host/#rust)",
            "https://host/#rust",
            "[[note #rust]]",
            "正文 #2024",
            "word#rust",
        ] {
            let doc = Document::from_text(text);
            let plan = rename(&doc, "rust", "systems").unwrap();
            assert!(plan.edits.is_empty(), "{text}: {:?}", plan.edits);
        }
    }

    #[test]
    fn renames_case_insensitively_and_writes_the_normalized_name() {
        assert_eq!(renamed("正文 #Rust 与 #RUST。\n", "rust", "Systems"), "正文 #systems 与 #systems。\n");
        assert_eq!(normalize("#Systems").unwrap(), "systems");
    }

    #[test]
    fn refuses_invalid_names_and_reports_shapes_it_cannot_rewrite() {
        let doc = Document::from_text("正文 #rust\n");
        assert!(rename(&doc, "rust", "rust").is_err(), "新旧相同");
        assert!(rename(&doc, "rust", "2024").is_err(), "数字开头");
        assert!(rename(&doc, "rust", "a b").is_err(), "含空白");
        assert!(rename(&doc, "rust", "").is_err(), "空");
        assert!(normalize("a b").is_err());
        assert!(normalize("").is_err());

        for source in [
            "---\ntags:\n  nested: rust\n---\n\n正文\n",
            "---\ntags: rust\ntags: cli\n---\n\n正文\n",
            "---\ntags: [\n  rust\n]\n---\n\n正文\n",
            "---\ntags: [\"ru\\\"st\", rust]\n---\n\n正文\n",
        ] {
            let doc = Document::from_text(source);
            let plan = rename(&doc, "rust", "systems").unwrap();
            assert!(plan.edits.is_empty(), "{source}");
            assert_eq!(plan.unreadable, ["tags"], "{source}");
        }
    }

    #[test]
    fn edits_round_trip_through_bom_and_crlf() {
        let source = "\u{feff}---\r\ntags: rust\r\n---\r\n\r\n正文 #rust\r\n";
        let mut doc = Document::from_bytes(source.as_bytes()).unwrap();
        let plan = rename(&doc, "rust", "systems").unwrap();
        doc.edit_group(plan.edits).unwrap();
        doc.reparse();
        assert_eq!(
            String::from_utf8(doc.to_bytes()).unwrap(),
            "\u{feff}---\r\ntags: systems\r\n---\r\n\r\n正文 #systems\r\n"
        );
    }
}
