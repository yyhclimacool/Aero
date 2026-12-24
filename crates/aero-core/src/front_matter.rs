//! front matter 的结构化读写：只改目标键那一条记录，不重新序列化整块 YAML。
//!
//! 只认顶层、块式的键值：单行标量与标量列表可以读写，映射、多行块、锚点等一律只读，
//! 宁可让用户去源码里改，也不丢掉注释、未知键或原样的排版。

use std::ops::Range;

use crate::identity::front_matter as inner_range;
use crate::{Document, Edit};

/// 一条属性的值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// 单行标量：`range` 是值的源码（含引号），`text` 是解码后的值。
    Scalar { range: Range<usize>, text: String },
    /// 标量列表（块式 `- a` 或流式 `[a, b]`）。
    List(Vec<String>),
    /// 其它形状（映射、多行块、锚点等）：只读。
    Other,
}

/// front matter 里的一个顶层键。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Property {
    pub key: String,
    /// 整条记录在文档里的字节区间（不含结尾换行）。
    pub range: Range<usize>,
    pub value: Value,
}

/// 笔记的顶层属性，按源码顺序。
pub fn properties(doc: &Document) -> Vec<Property> {
    let Some(inner) = inner_range(doc) else { return Vec::new() };
    let source = doc.slice(inner.clone()).to_string();
    parse_entries(&source, inner.start)
}

/// 把 `key` 的值换成 `value`（单行标量）：已有则只替换那个值，没有就追加到 front matter 末尾，
/// 整篇没有 front matter 时在开头新建一块。列表与映射拒绝覆盖。
pub fn set(doc: &Document, key: &str, value: &str) -> Result<Vec<Edit>, String> {
    if !valid_key(key) {
        return Err(format!("键名不合法：{key}"));
    }
    let encoded = encode(value)?;
    let Some(inner) = inner_range(doc) else {
        return Ok(vec![Edit::insert(0, format!("---\n{key}: {encoded}\n---\n\n"))]);
    };
    let source = doc.slice(inner.clone()).to_string();
    let found: Vec<Property> =
        parse_entries(&source, inner.start).into_iter().filter(|p| p.key == key).collect();
    match found.as_slice() {
        [] => Ok(vec![Edit::insert(inner.end, format!("{key}: {encoded}\n"))]),
        [property] => match &property.value {
            Value::Scalar { range, .. } => Ok(vec![Edit::replace(range.clone(), encoded)]),
            Value::List(_) => Err(format!("`{key}` 是列表，请在源码里编辑")),
            Value::Other => Err(format!("`{key}` 的结构较复杂，请在源码里编辑")),
        },
        _ => Err(format!("front matter 里有多个 `{key}`，请先在源码里整理")),
    }
}

/// 删掉 `key` 这条记录（连同它的续行）。映射等读不懂的形状拒绝删除。
pub fn remove(doc: &Document, key: &str) -> Result<Vec<Edit>, String> {
    let Some(inner) = inner_range(doc) else {
        return Err("这篇笔记没有 front matter".into());
    };
    let source = doc.slice(inner.clone()).to_string();
    let found: Vec<Property> =
        parse_entries(&source, inner.start).into_iter().filter(|p| p.key == key).collect();
    let [property] = found.as_slice() else {
        return Err(if found.is_empty() {
            format!("没有 `{key}` 这个属性")
        } else {
            format!("front matter 里有多个 `{key}`，请先在源码里整理")
        });
    };
    if property.value == Value::Other {
        return Err(format!("`{key}` 的结构较复杂，请在源码里编辑"));
    }
    let mut end = property.range.end;
    if source.as_bytes().get(end - inner.start) == Some(&b'\n') {
        end += 1;
    }
    Ok(vec![Edit::delete(property.range.start..end)])
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
}

/// 写成 YAML 标量：能原样写就原样写，含 `: `、` #`、首尾空白或特殊开头时加双引号。
fn encode(text: &str) -> Result<String, String> {
    if text.contains(['\n', '\r']) {
        return Err("值不能跨行".into());
    }
    let needs_quotes = text.is_empty()
        || text.starts_with(|c: char| c.is_whitespace() || "-?:,[]{}#&*!|>'\"%@`".contains(c))
        || text.ends_with(char::is_whitespace)
        || text.contains(": ")
        || text.contains(" #")
        || text.ends_with(':');
    if !needs_quotes {
        return Ok(text.to_owned());
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

/// 源码里的每一行：行首偏移与不含换行的文本。
fn lines(source: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut offset = 0;
    for line in source.split('\n') {
        if offset < source.len() {
            out.push((offset, line));
        }
        offset += line.len() + 1;
    }
    out
}

/// 顶层键那一行：`键` 与冒号之后的偏移（相对这一行行首）。
pub(crate) fn key_line(line: &str) -> Option<(String, usize)> {
    if line.is_empty()
        || line.starts_with(char::is_whitespace)
        || line.starts_with('#')
        || line.starts_with('-')
    {
        return None;
    }
    let quoted = |quote: char| -> Option<(String, usize)> {
        let rest = line.strip_prefix(quote)?;
        let end = rest.find(quote)?;
        let after = rest[end + 1..].strip_prefix(':')?;
        (after.is_empty() || after.starts_with(' ')).then(|| (rest[..end].to_owned(), end + 2))
    };
    if let Some(found) = quoted('"').or_else(|| quoted('\'')) {
        return Some(found);
    }
    let colon = line.find(':')?;
    let key = &line[..colon];
    if !valid_key(key) {
        return None;
    }
    let after = &line[colon + 1..];
    (after.is_empty() || after.starts_with(' ')).then(|| (key.to_owned(), colon + 1))
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn parse_entries(source: &str, base: usize) -> Vec<Property> {
    let lines = lines(source);
    let mut out = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let (offset, text) = lines[index];
        let Some((key, after_colon)) = key_line(text) else {
            index += 1;
            continue;
        };
        let mut end = offset + text.len();
        let mut continuation: Vec<&str> = Vec::new();
        let mut next = index + 1;
        while next < lines.len() {
            let (next_offset, line) = lines[next];
            let trimmed = line.trim_start_matches(' ');
            if trimmed.is_empty() || trimmed.starts_with('#') || key_line(line).is_some() {
                break;
            }
            if indent_of(line) == 0 && !trimmed.starts_with("- ") {
                break;
            }
            continuation.push(line);
            end = next_offset + line.len();
            next += 1;
        }
        let value = classify(text, after_colon, &continuation, base + offset);
        out.push(Property { key, range: base + offset..base + end, value });
        index = next;
    }
    out
}

/// 键那一行 + 续行 → 值。`line_start` 是这一行在文档里的偏移。
fn classify(line: &str, after_colon: usize, continuation: &[&str], line_start: usize) -> Value {
    let rest = &line[after_colon..];
    let leading = rest.len() - rest.trim_start().len();
    let value_start = after_colon + leading;
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        if continuation.is_empty() {
            return Value::Scalar {
                range: line_start + value_start..line_start + value_start,
                text: String::new(),
            };
        }
        let items: Option<Vec<String>> = continuation.iter().map(|line| block_item(line)).collect();
        return match items {
            Some(items) if !items.is_empty() => Value::List(items),
            _ => Value::Other,
        };
    }
    if !continuation.is_empty() {
        return Value::Other;
    }
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        let inner = &trimmed[1..trimmed.len() - 1];
        if inner.contains(['[', '{', ']']) {
            return Value::Other;
        }
        let items: Option<Vec<String>> =
            inner.split(',').map(|item| decode_plain_or_quoted(item.trim())).collect();
        return match items {
            Some(items) if !inner.trim().is_empty() => Value::List(items),
            _ => Value::Other,
        };
    }
    if trimmed.starts_with(['{', '|', '>', '&', '*', '!', '?']) {
        return Value::Other;
    }
    let Some((range, text)) = scalar_span(line, value_start) else { return Value::Other };
    Value::Scalar { range: line_start + range.start..line_start + range.end, text }
}

/// 单行标量在行内的区间（含引号）与解码后的值；读不懂时返回 `None`。
fn scalar_span(line: &str, start: usize) -> Option<(Range<usize>, String)> {
    let rest = &line[start..];
    if let Some(body) = rest.strip_prefix('"') {
        let end = closing_quote(body, '"')?;
        return Some((start..start + 1 + end + 1, decode_double(&body[..end])?));
    }
    if let Some(body) = rest.strip_prefix('\'') {
        let end = closing_quote(body, '\'')?;
        return Some((start..start + 1 + end + 1, body[..end].replace("''", "'")));
    }
    let value = rest.split(" #").next().unwrap_or(rest).trim_end();
    if value.is_empty() || value.contains(": ") || value.ends_with(':') {
        return None;
    }
    Some((start..start + value.len(), value.to_owned()))
}

/// 引号闭合的位置（`\"` 与 `''` 算转义）。
pub(crate) fn closing_quote(body: &str, quote: char) -> Option<usize> {
    let mut chars = body.char_indices();
    while let Some((index, c)) = chars.next() {
        if c == '\\' && quote == '"' {
            chars.next()?;
            continue;
        }
        if c == quote {
            if quote == '\'' && body[index + 1..].starts_with('\'') {
                chars.next();
                continue;
            }
            return Some(index);
        }
    }
    None
}

pub(crate) fn decode_double(body: &str) -> Option<String> {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            't' => out.push('\t'),
            _ => return None,
        }
    }
    Some(out)
}

/// 列表项（`- 值`）或流式列表里的一项：只认标量。
fn block_item(line: &str) -> Option<String> {
    let item = line.trim_start().strip_prefix("- ")?.trim();
    decode_plain_or_quoted(item)
}

fn decode_plain_or_quoted(item: &str) -> Option<String> {
    if item.is_empty() || item.contains(": ") || item.ends_with(':') || item.contains(['{', '[']) {
        return None;
    }
    let (range, text) = scalar_span(item, 0)?;
    (range == (0..item.len())).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;

    fn doc(source: &str) -> Document {
        Document::from_text(source)
    }

    fn apply(source: &str, edits: Vec<Edit>) -> String {
        let mut d = doc(source);
        d.edit_group(edits).unwrap();
        d.reparse();
        d.to_string()
    }

    fn scalar(property: &Property) -> &str {
        match &property.value {
            Value::Scalar { text, .. } => text,
            other => panic!("不是单行标量：{other:?}"),
        }
    }

    fn scalar_source<'a>(source: &'a str, property: &Property) -> &'a str {
        match &property.value {
            Value::Scalar { range, .. } => &source[range.clone()],
            other => panic!("不是单行标量：{other:?}"),
        }
    }

    const NOTE: &str = "---\n# 顶部备注\ntitle: 我的笔记  # 标题备注\ntags:\n  - rust\n  - cli\ncreated: 2026-09-14\naliases: [a, b]\nweird:\n  nested: 1\nempty:\n---\n\n正文\n";

    #[test]
    fn properties_read_top_level_entries_in_source_order() {
        let d = doc(NOTE);
        let source = d.to_string();
        let props = properties(&d);
        let keys: Vec<&str> = props.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["title", "tags", "created", "aliases", "weird", "empty"]);
        assert_eq!(scalar(&props[0]), "我的笔记", "行尾备注不属于值");
        assert_eq!(scalar_source(&source, &props[0]), "我的笔记");
        assert_eq!(props[1].value, Value::List(vec!["rust".into(), "cli".into()]));
        assert_eq!(scalar(&props[2]), "2026-09-14");
        assert_eq!(props[3].value, Value::List(vec!["a".into(), "b".into()]));
        assert_eq!(props[4].value, Value::Other, "映射只读");
        assert_eq!(scalar(&props[5]), "", "只有键没有值");
        // 区间落在文档坐标里：整条记录与它的值都能从源码里切出来。
        assert_eq!(&source[props[0].range.clone()], "title: 我的笔记  # 标题备注");
        assert_eq!(&source[props[1].range.clone()], "tags:\n  - rust\n  - cli");
    }

    #[test]
    fn set_replaces_only_the_target_value() {
        let edits = set(&doc(NOTE), "title", "新标题").unwrap();
        assert_eq!(edits.len(), 1);
        let after = apply(NOTE, edits);
        assert_eq!(
            after,
            "---\n# 顶部备注\ntitle: 新标题  # 标题备注\ntags:\n  - rust\n  - cli\ncreated: 2026-09-14\naliases: [a, b]\nweird:\n  nested: 1\nempty:\n---\n\n正文\n"
        );
    }

    #[test]
    fn set_quotes_values_that_cannot_stay_plain() {
        let after = apply(NOTE, set(&doc(NOTE), "title", "a: b # c").unwrap());
        assert!(after.contains("title: \"a: b # c\"  # 标题备注"), "{after}");
        let after = apply(NOTE, set(&doc(NOTE), "created", "").unwrap());
        assert!(after.contains("created: \"\""), "{after}");
        let d = doc(&after);
        let created = properties(&d).into_iter().find(|p| p.key == "created").unwrap();
        assert_eq!(scalar(&created), "", "引号里的值解码回来还是原文");

        let quoted = doc("---\ntitle: \"带 \\\"引号\\\" 的值\"\n---\n");
        let title = properties(&quoted).into_iter().next().unwrap();
        assert_eq!(scalar(&title), "带 \"引号\" 的值");
        let single = doc("---\ntitle: 'it''s'\n---\n");
        assert_eq!(scalar(&properties(&single)[0]), "it's");
    }

    #[test]
    fn set_appends_a_missing_key_before_the_closing_fence() {
        let after = apply(NOTE, set(&doc(NOTE), "status", "草稿").unwrap());
        assert_eq!(
            after,
            "---\n# 顶部备注\ntitle: 我的笔记  # 标题备注\ntags:\n  - rust\n  - cli\ncreated: 2026-09-14\naliases: [a, b]\nweird:\n  nested: 1\nempty:\nstatus: 草稿\n---\n\n正文\n"
        );
    }

    #[test]
    fn set_creates_front_matter_when_the_note_has_none() {
        let after = apply("正文\n", set(&doc("正文\n"), "title", "新").unwrap());
        assert_eq!(after, "---\ntitle: 新\n---\n\n正文\n");
        assert!(properties(&doc("正文\n")).is_empty());
    }

    #[test]
    fn remove_drops_the_whole_entry_and_keeps_the_rest() {
        let after = apply(NOTE, remove(&doc(NOTE), "tags").unwrap());
        assert_eq!(
            after,
            "---\n# 顶部备注\ntitle: 我的笔记  # 标题备注\ncreated: 2026-09-14\naliases: [a, b]\nweird:\n  nested: 1\nempty:\n---\n\n正文\n"
        );
        let after = apply(NOTE, remove(&doc(NOTE), "title").unwrap());
        assert!(after.starts_with("---\n# 顶部备注\ntags:"), "{after}");
    }

    #[test]
    fn refuses_shapes_it_cannot_edit_without_losing_bytes() {
        let d = doc(NOTE);
        assert!(set(&d, "tags", "rust").is_err(), "列表不能当标量覆盖");
        assert!(set(&d, "weird", "x").is_err(), "映射不能当标量覆盖");
        assert!(remove(&d, "weird").is_err(), "映射不能整条删除");
        assert!(set(&d, "title", "第一行\n第二行").is_err(), "多行值不进结构化编辑");
        assert!(set(&d, "bad key", "x").is_err(), "键名不合法");
        assert!(remove(&d, "missing").is_err(), "没有这条属性");
        let dup = doc("---\ntitle: a\ntitle: b\n---\n");
        assert!(set(&dup, "title", "c").is_err(), "重复键不猜");
        assert!(remove(&dup, "title").is_err(), "重复键不猜");
    }

    #[test]
    fn edits_round_trip_through_bom_and_crlf() {
        let source = "\u{feff}---\r\ntitle: 旧\r\n---\r\n\r\n正文\r\n";
        let mut d = Document::from_bytes(source.as_bytes()).unwrap();
        let edits = set(&Document::from_bytes(source.as_bytes()).unwrap(), "title", "新").unwrap();
        d.edit_group(edits).unwrap();
        d.reparse();
        assert_eq!(
            String::from_utf8(d.to_bytes()).unwrap(),
            "\u{feff}---\r\ntitle: 新\r\n---\r\n\r\n正文\r\n"
        );
    }
}
