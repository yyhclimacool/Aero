//! front matter 的结构化读写保留无关源码，锚点与不安全形状只读。

use std::ops::Range;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_saphyr::Spanned;

use crate::identity::front_matter as inner_range;
use crate::{Document, Edit};

/// 一条属性的值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// 单行标量：`range` 是值的源码（含引号），`text` 是解码后的值。
    Scalar { range: Range<usize>, text: String },
    /// 块式或流式列表，子值保留源码坐标。
    List { range: Range<usize>, items: Vec<Value> },
    /// 块式或流式映射，保留键顺序和源码坐标。
    Mapping { range: Range<usize>, entries: Vec<Property> },
    /// 多行块、锚点或无法安全修改的形状。
    Other,
}

/// 用户提交的属性值，不携带源码坐标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputValue {
    Scalar(String),
    List(Vec<InputValue>),
    Mapping(Vec<(String, InputValue)>),
}

impl Value {
    /// 取可编辑值；复杂结构不猜测、不展开别名。
    pub fn input(&self) -> Option<InputValue> {
        match self {
            Self::Scalar { text, .. } => Some(InputValue::Scalar(text.clone())),
            Self::List { items, .. } => {
                items.iter().map(Self::input).collect::<Option<Vec<_>>>().map(InputValue::List)
            }
            Self::Mapping { entries, .. } => entries
                .iter()
                .map(|entry| Some((entry.key.clone(), entry.value.input()?)))
                .collect::<Option<Vec<_>>>()
                .map(InputValue::Mapping),
            Self::Other => None,
        }
    }

    fn range(&self) -> Option<&Range<usize>> {
        match self {
            Self::Scalar { range, .. } | Self::List { range, .. } | Self::Mapping { range, .. } => {
                Some(range)
            }
            Self::Other => None,
        }
    }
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
            Value::List { .. } | Value::Mapping { .. } => Err(format!("`{key}` 是集合，请使用集合编辑")),
            Value::Other => Err(format!("`{key}` 的结构较复杂，请在源码里编辑")),
        },
        _ => Err(format!("front matter 里有多个 `{key}`，请先在源码里整理")),
    }
}

/// 删掉 `key` 这条记录（连同它的续行），不改写其它属性。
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
    if property.value.input().is_none() || key == "aero" {
        return Err(format!("`{key}` 的结构或文档身份不能在属性条中修改"));
    }
    let mut end = property.range.end;
    if source.as_bytes().get(end - inner.start) == Some(&b'\n') {
        end += 1;
    }
    Ok(vec![Edit::delete(property.range.start..end)])
}

/// 局部更新结构化属性，拒绝重复键、不安全语法与文档身份改写。
pub fn set_value(doc: &Document, key: &str, value: &InputValue) -> Result<Vec<Edit>, String> {
    if !valid_key(key) || key == "aero" {
        return Err("属性键名不合法或属于受保护的文档身份".into());
    }
    let encoded = encode_input(value)?;
    let Some(inner) = inner_range(doc) else {
        return Ok(vec![Edit::insert(0, format!("---\n{key}: {encoded}\n---\n\n"))]);
    };
    let source = doc.to_string();
    let found: Vec<_> = properties(doc).into_iter().filter(|p| p.key == key).collect();
    let mut edits = match found.as_slice() {
        [] => vec![Edit::insert(inner.end, format!("{key}: {encoded}\n"))],
        [property] => {
            if property.value.input().is_none() {
                return Err(format!("`{key}` 包含不支持的结构、重复键或锚点"));
            }
            let mut edits = Vec::new();
            update_value(&source, &property.value, value, &mut edits)?;
            edits
        }
        _ => return Err(format!("front matter 里有多个 `{key}`，请先整理重复键")),
    };
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
    let mut after = source;
    for edit in &edits {
        after.replace_range(edit.range.clone(), &edit.text);
    }
    let candidate = Document::from_text(&after);
    let range = inner_range(&candidate).ok_or("属性修改后无法识别 front matter")?;
    serde_saphyr::from_str::<serde::de::IgnoredAny>(&candidate.slice(range).to_string())
        .map_err(|_| "属性修改后 YAML 无效，未应用修改")?;
    Ok(edits)
}

fn encode_input(value: &InputValue) -> Result<String, String> {
    match value {
        InputValue::Scalar(text) => encode(text),
        InputValue::List(items) => {
            Ok(format!("[{}]", items.iter().map(encode_input).collect::<Result<Vec<_>, _>>()?.join(", ")))
        }
        InputValue::Mapping(entries) => {
            let mut seen = std::collections::HashSet::new();
            let values = entries
                .iter()
                .map(|(key, value)| {
                    if !valid_key(key) || !seen.insert(key) {
                        return Err("映射键名不合法或重复".to_owned());
                    }
                    Ok(format!("{key}: {}", encode_input(value)?))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(format!("{{{}}}", values.join(", ")))
        }
    }
}

fn line_start(source: &str, offset: usize) -> usize {
    source[..offset].rfind('\n').map_or(0, |start| start + 1)
}

fn after_line(source: &str, offset: usize) -> usize {
    source[offset..].find('\n').map_or(source.len(), |end| offset + end + 1)
}

fn update_value(source: &str, old: &Value, value: &InputValue, edits: &mut Vec<Edit>) -> Result<(), String> {
    if old.input().as_ref() == Some(value) {
        return Ok(());
    }
    match (old, value) {
        (Value::Scalar { range, .. }, InputValue::Scalar(_)) => {
            edits.push(Edit::replace(range.clone(), encode_input(value)?))
        }
        (Value::List { items, .. }, InputValue::List(values)) if items.len() == values.len() => {
            for (item, value) in items.iter().zip(values) {
                update_value(source, item, value, edits)?;
            }
        }
        (Value::Mapping { entries, .. }, InputValue::Mapping(values))
            if entries.len() == values.len()
                && entries.iter().zip(values).all(|(old, (key, _))| &old.key == key) =>
        {
            for (entry, (_, value)) in entries.iter().zip(values) {
                update_value(source, &entry.value, value, edits)?;
            }
        }
        (Value::List { range, items }, InputValue::List(values))
            if block_collection(source, range) && !values.is_empty() =>
        {
            let mut prefix = 0;
            while prefix < items.len().min(values.len())
                && items[prefix].input().as_ref() == Some(&values[prefix])
            {
                prefix += 1;
            }
            let mut suffix = 0;
            while suffix < (items.len() - prefix).min(values.len() - prefix)
                && items[items.len() - 1 - suffix].input().as_ref()
                    == Some(&values[values.len() - 1 - suffix])
            {
                suffix += 1;
            }
            let old_end = items.len() - suffix;
            let new_end = values.len() - suffix;
            let paired = (old_end - prefix).min(new_end - prefix);
            for index in 0..paired {
                update_value(source, &items[prefix + index], &values[prefix + index], edits)?;
            }
            for item in &items[prefix + paired..old_end] {
                let item = item.range().ok_or("列表项无法定位")?;
                edits.push(Edit::delete(line_start(source, item.start)..after_line(source, item.end)));
            }
            if prefix + paired < new_end {
                let at = items
                    .get(old_end)
                    .and_then(Value::range)
                    .map_or(after_line(source, range.end), |range| line_start(source, range.start));
                let indent = range.start - line_start(source, range.start);
                let added = values[prefix + paired..new_end]
                    .iter()
                    .map(|value| Ok(format!("{}- {}\n", " ".repeat(indent), encode_input(value)?)))
                    .collect::<Result<String, String>>()?;
                edits.push(Edit::insert(at, added));
            }
        }
        (Value::Mapping { range, entries }, InputValue::Mapping(values))
            if block_collection(source, range) && !values.is_empty() =>
        {
            for entry in entries {
                match values.iter().find(|(key, _)| key == &entry.key) {
                    Some((_, value)) => update_value(source, &entry.value, value, edits)?,
                    None => edits.push(Edit::delete(
                        line_start(source, entry.range.start)..after_line(source, entry.range.end),
                    )),
                }
            }
            let indent = range.start - line_start(source, range.start);
            let added = values
                .iter()
                .filter(|(key, _)| !entries.iter().any(|entry| &entry.key == key))
                .map(|(key, value)| Ok(format!("{}{key}: {}\n", " ".repeat(indent), encode_input(value)?)))
                .collect::<Result<String, String>>()?;
            if !added.is_empty() {
                edits.push(Edit::insert(after_line(source, range.end), added));
            }
        }
        _ => {
            let range = old.range().ok_or("属性结构无法定位")?;
            if has_comments(&source[range.clone()]) {
                return Err("此结构的注释无法无损保留，请先逐项修改或整理源码".into());
            }
            edits.push(Edit::replace(range.clone(), encode_preserving(source, Some(old), value)?));
        }
    }
    Ok(())
}

fn encode_preserving(source: &str, old: Option<&Value>, value: &InputValue) -> Result<String, String> {
    match value {
        InputValue::Scalar(text) => {
            if let Some(Value::Scalar { range, text: previous }) = old
                && previous == text
            {
                return Ok(source[range.clone()].to_owned());
            }
            encode(text)
        }
        InputValue::List(values) => {
            let items = match old {
                Some(Value::List { items, .. }) => items.as_slice(),
                _ => &[],
            };
            let encoded = values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    let original = items
                        .iter()
                        .find(|item| item.input().as_ref() == Some(value))
                        .or_else(|| items.get(index));
                    encode_preserving(source, original, value)
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("[{}]", encoded.join(", ")))
        }
        InputValue::Mapping(values) => {
            let entries = match old {
                Some(Value::Mapping { entries, .. }) => entries.as_slice(),
                _ => &[],
            };
            let encoded = values
                .iter()
                .map(|(key, value)| {
                    let original = entries.iter().find(|entry| &entry.key == key).map(|entry| &entry.value);
                    Ok(format!("{key}: {}", encode_preserving(source, original, value)?))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(format!("{{{}}}", encoded.join(", ")))
        }
    }
}

fn block_collection(source: &str, range: &Range<usize>) -> bool {
    !source[range.clone()].starts_with(['[', '{'])
        && source[line_start(source, range.start)..range.start].trim().is_empty()
}

fn has_comments(source: &str) -> bool {
    let mut index = 0;
    let mut boundary = true;
    while let Some(c) = source[index..].chars().next() {
        if matches!(c, '\'' | '"') && boundary {
            let Some(end) = closing_quote(&source[index + 1..], c) else { return true };
            index += end + 2;
            boundary = false;
            continue;
        }
        if c == '#' && boundary {
            return true;
        }
        boundary = c.is_whitespace() || matches!(c, ':' | ',' | '[' | '{' | '-');
        index += c.len_utf8();
    }
    false
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
}

/// 写成 YAML 标量：能原样写就原样写，含 `: `、` #`、首尾空白或特殊开头时加双引号。
fn encode(text: &str) -> Result<String, String> {
    if text.contains(['\n', '\r']) {
        return Err("值不能跨行".into());
    }
    let scalar = text.to_ascii_lowercase();
    let implicit = matches!(scalar.as_str(), "null" | "true" | "false" | "~" | ".nan" | ".inf")
        || scalar.replace('_', "").parse::<f64>().is_ok()
        || scalar.starts_with("0x")
        || scalar.starts_with("0o");
    let needs_quotes = implicit
        || text.is_empty()
        || text.starts_with(|c: char| c.is_whitespace() || "-?:,[]{}#&*!|>'\"%@`".contains(c))
        || text.ends_with(char::is_whitespace)
        || text.contains(": ")
        || text.contains([',', '[', ']', '{', '}'])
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
        let Some((key, _)) = key_line(text) else {
            index += 1;
            continue;
        };
        let mut end = offset + text.len();
        let mut next = index + 1;
        while next < lines.len() {
            let (next_offset, line) = lines[next];
            let trimmed = line.trim_start_matches(' ');
            if key_line(line).is_some() {
                break;
            }
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                if indent_of(line) == 0 && !trimmed.starts_with(['-', ']', '}']) {
                    break;
                }
                end = next_offset + line.len();
            }
            next += 1;
        }
        let value = read_value(&source[offset..end], base + offset);
        out.push(Property { key, range: base + offset..base + end, value });
        index = next;
    }
    out
}

#[derive(Debug)]
enum Parsed {
    Scalar(String),
    List(Vec<Spanned<Parsed>>),
    Mapping(Vec<(Spanned<String>, Spanned<Parsed>)>),
}

impl<'de> Deserialize<'de> for Parsed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Values;
        impl<'de> Visitor<'de> for Values {
            type Value = Parsed;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a property scalar, list or mapping")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Parsed, E> {
                Ok(Parsed::Scalar(value.to_owned()))
            }
            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Parsed, E> {
                Ok(Parsed::Scalar(value.to_string()))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Parsed, E> {
                Ok(Parsed::Scalar(value.to_string()))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Parsed, E> {
                Ok(Parsed::Scalar(value.to_string()))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Parsed, E> {
                Ok(Parsed::Scalar(value.to_string()))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Parsed, E> {
                Ok(Parsed::Scalar(String::new()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Parsed, A::Error> {
                let mut items = Vec::new();
                while let Some(value) = access.next_element()? {
                    items.push(value);
                }
                Ok(Parsed::List(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Parsed, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = access.next_entry()? {
                    entries.push(entry);
                }
                Ok(Parsed::Mapping(entries))
            }
        }
        deserializer.deserialize_any(Values)
    }
}

fn source_range<T>(node: &Spanned<T>, source: &str) -> Option<Range<usize>> {
    if node.referenced != node.defined {
        return None;
    }
    let span = node.referenced.span();
    let start = usize::try_from(span.byte_offset()?).ok()?;
    let end = start.checked_add(usize::try_from(span.byte_len()?).ok()?)?;
    let text = source.get(start..end)?;
    Some(start..start + text.trim_end().len())
}

fn read_value(source: &str, base: usize) -> Value {
    if unsafe_syntax(source) {
        return Value::Other;
    }
    let Ok(Parsed::Mapping(mut entries)) = serde_saphyr::from_str::<Parsed>(source) else {
        return Value::Other;
    };
    if entries.len() != 1 {
        return Value::Other;
    }
    let (_, node) = entries.remove(0);
    convert_value(node, source, base).unwrap_or(Value::Other)
}

fn convert_value(node: Spanned<Parsed>, source: &str, base: usize) -> Option<Value> {
    let local = source_range(&node, source)?;
    let range = base + local.start..base + local.end;
    Some(match node.value {
        Parsed::Scalar(text) => Value::Scalar { range, text },
        Parsed::List(items) => {
            let items = items
                .into_iter()
                .map(|item| convert_value(item, source, base))
                .collect::<Option<Vec<_>>>()?;
            let end = items.iter().filter_map(Value::range).map(|range| range.end).max().unwrap_or(range.end);
            let range = collection_range(source, range.start - base, end - base, base)?;
            Value::List { range, items }
        }
        Parsed::Mapping(entries) => {
            let entries = entries
                .into_iter()
                .map(|(key, node)| {
                    let start = source_range(&key, source)?.start;
                    if !valid_key(&key.value) || key.value == "<<" {
                        return None;
                    }
                    let value = convert_value(node, source, base)?;
                    let end = value.range()?.end;
                    Some(Property { key: key.value, range: base + start..end, value })
                })
                .collect::<Option<Vec<_>>>()?;
            let end = entries.iter().map(|entry| entry.range.end).max().unwrap_or(range.end);
            let range = collection_range(source, range.start - base, end - base, base)?;
            Value::Mapping { range, entries }
        }
    })
}

fn collection_range(source: &str, start: usize, end: usize, base: usize) -> Option<Range<usize>> {
    // Spanned collections report the opening event, not the full collection.
    if !source[start..].starts_with(['[', '{']) {
        return Some(base + start..base + end);
    }
    let mut index = start;
    let mut stack = Vec::new();
    while let Some(c) = source[index..].chars().next() {
        if matches!(c, '\'' | '"') {
            let end = closing_quote(&source[index + 1..], c)?;
            index += end + 2;
            continue;
        }
        if c == '#' && (index == start || source[..index].ends_with(char::is_whitespace)) {
            index += source[index..].find('\n').unwrap_or(source.len() - index);
            continue;
        }
        match c {
            '[' => stack.push(']'),
            '{' => stack.push('}'),
            ']' | '}' => {
                if stack.pop() != Some(c) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(base + start..base + index + 1);
                }
            }
            _ => {}
        }
        index += c.len_utf8();
    }
    None
}

fn unsafe_syntax(source: &str) -> bool {
    let mut index = 0;
    let mut boundary = true;
    while let Some(c) = source[index..].chars().next() {
        if matches!(c, '\'' | '"') && boundary {
            let Some(end) = closing_quote(&source[index + 1..], c) else { return true };
            index += end + 2;
            boundary = false;
            continue;
        }
        if c == '#' && boundary {
            index += source[index..].find('\n').unwrap_or(source.len() - index);
            boundary = true;
            continue;
        }
        if boundary && matches!(c, '&' | '*' | '!' | '|' | '>') {
            return true;
        }
        boundary = c.is_whitespace() || matches!(c, ':' | ',' | '[' | '{' | '-');
        index += c.len_utf8();
    }
    false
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
    fn structured_properties_read_nested_maps_and_lists() {
        for source in [
            "---\nconfig:\n  owner: Aero\n  groups:\n    - name: docs\n      tags: [rust, 'a,b']\n---\n\n正文\n",
            "---\nconfig: {owner: Aero, groups: [{name: docs, tags: [rust, 'a,b']}]}\n---\n正文\n",
        ] {
            let props = properties(&doc(source));
            assert_eq!(props.len(), 1);
            assert!(!matches!(props[0].value, Value::Other), "nested value must be editable: {source}");
        }
    }

    #[test]
    fn structured_properties_read_multiline_flow_collections() {
        let source = "---\nitems: [\n  'a,b',\n  {name: docs}\n]\nstatus: draft\n---\n正文\n";
        let props = properties(&doc(source));
        assert_eq!(
            props[0].value.input(),
            Some(InputValue::List(vec![
                InputValue::Scalar("a,b".into()),
                InputValue::Mapping(vec![("name".into(), InputValue::Scalar("docs".into()))])
            ]))
        );
        assert!(source[props[0].range.clone()].ends_with(']'));
    }

    #[test]
    fn structured_properties_read_collections_across_comments() {
        let source = "---\nitems:\n  - first # keep\n  # between\n  - second\n\nstatus: draft\n---\n正文\n";
        let props = properties(&doc(source));
        assert_eq!(props.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), ["items", "status"]);
        assert!(source[props[0].range.clone()].contains("second"), "comments must not truncate a collection");
    }

    #[test]
    fn properties_read_top_level_entries_in_source_order() {
        let d = doc(NOTE);
        let source = d.to_string();
        let props = properties(&d);
        let keys: Vec<&str> = props.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["title", "tags", "created", "aliases", "weird", "empty"]);
        assert_eq!(scalar(&props[0]), "我的笔记", "行尾备注不属于值");
        assert_eq!(scalar_source(&source, &props[0]), "我的笔记");
        assert_eq!(
            props[1].value.input(),
            Some(InputValue::List(vec![InputValue::Scalar("rust".into()), InputValue::Scalar("cli".into())]))
        );
        assert_eq!(scalar(&props[2]), "2026-09-14");
        assert_eq!(
            props[3].value.input(),
            Some(InputValue::List(vec![InputValue::Scalar("a".into()), InputValue::Scalar("b".into())]))
        );
        assert!(matches!(props[4].value, Value::Mapping { .. }));
        assert_eq!(scalar(&props[5]), "", "只有键没有值");
        // 区间落在文档坐标里：整条记录与它的值都能从源码里切出来。
        assert_eq!(&source[props[0].range.clone()], "title: 我的笔记  # 标题备注");
        assert_eq!(&source[props[1].range.clone()], "tags:\n  - rust\n  - cli");
    }

    #[test]
    fn structured_updates_preserve_nested_comments_and_other_bytes() {
        let source = "---\n# top\nconfig:\n  owner: Aero # owner\n  options:\n    theme: light # theme\n    tags: [rust, 'a,b']\naero:\n  id: keep\n---\n\n正文\n";
        let d = doc(source);
        let mut value = properties(&d)[0].value.input().unwrap();
        let InputValue::Mapping(entries) = &mut value else { panic!("map") };
        let InputValue::Mapping(options) = &mut entries[1].1 else { panic!("nested map") };
        options[0].1 = InputValue::Scalar("dark".into());
        let after = apply(source, set_value(&d, "config", &value).unwrap());
        assert_eq!(after, source.replace("theme: light", "theme: dark"));
    }

    #[test]
    fn structured_block_collections_add_and_remove_entries_without_rewriting_siblings() {
        let source = "---\nitems:\n  - first # keep first\n  # between\n  - second\nstatus: draft # keep status\n---\n正文\n";
        let value = InputValue::List(vec![
            InputValue::Scalar("first".into()),
            InputValue::Scalar("third".into()),
            InputValue::Mapping(vec![("name".into(), InputValue::Scalar("new".into()))]),
        ]);
        let after = apply(source, set_value(&doc(source), "items", &value).unwrap());
        assert!(
            after.contains("  - first # keep first\n  # between\n  - third\n  - {name: new}\n"),
            "{after}"
        );
        assert!(after.contains("status: draft # keep status"));
        let reduced = InputValue::List(vec![InputValue::Scalar("first".into())]);
        let after = apply(&after, set_value(&doc(&after), "items", &reduced).unwrap());
        assert!(after.contains("  - first # keep first\n  # between\nstatus:"), "{after}");
        let source = "---\nconfig:\n  keep: 'original' # keep\n  remove: old\nstatus: draft\n---\n正文\n";
        let value = InputValue::Mapping(vec![
            ("keep".into(), InputValue::Scalar("original".into())),
            ("added".into(), InputValue::List(vec![InputValue::Scalar("x".into())])),
        ]);
        let after = apply(source, set_value(&doc(source), "config", &value).unwrap());
        assert_eq!(
            after,
            "---\nconfig:\n  keep: 'original' # keep\n  added: [x]\nstatus: draft\n---\n正文\n"
        );
    }

    #[test]
    fn structured_text_inputs_do_not_become_yaml_nulls_booleans_or_numbers() {
        for text in ["null", "true", "FALSE", "001", "1.20", "1_000", "0x10", "~"] {
            let value = InputValue::List(vec![InputValue::Scalar(text.into())]);
            let after = apply("正文\n", set_value(&doc("正文\n"), "items", &value).unwrap());
            assert_eq!(properties(&doc(&after))[0].value.input(), Some(value), "text {text:?}");
            assert!(after.contains(&format!("[\"{text}\"]")), "{after}");
        }
    }

    #[test]
    fn structured_values_preserve_bom_crlf_and_body_identity() {
        let source =
            "\u{feff}---\r\nconfig: {tags: [rust], owner: 'Aero'} # keep\r\n---\r\n\r\n正文 ^body\r\n";
        let mut document = Document::from_bytes(source.as_bytes()).unwrap();
        let value = InputValue::Mapping(vec![
            (
                "tags".into(),
                InputValue::List(vec![InputValue::Scalar("rust".into()), InputValue::Scalar("cli".into())]),
            ),
            ("owner".into(), InputValue::Scalar("Aero".into())),
        ]);
        document.edit_group(set_value(&document, "config", &value).unwrap()).unwrap();
        document.reparse();
        assert_eq!(String::from_utf8(document.to_bytes()).unwrap(), source.replace("[rust]", "[rust, cli]"));
        assert!(document.undo().is_some());
        document.reparse();
        assert_eq!(String::from_utf8(document.to_bytes()).unwrap(), source);
    }

    #[test]
    fn structured_flow_changes_keep_untouched_scalar_spellings() {
        let source = "---\nitems: ['true', \"null\", 1.00] # keep\n---\n正文\n";
        let value = InputValue::List(vec![
            InputValue::Scalar("true".into()),
            InputValue::Scalar("null".into()),
            InputValue::Scalar("1".into()),
            InputValue::Scalar("new".into()),
        ]);
        let after = apply(source, set_value(&doc(source), "items", &value).unwrap());
        assert_eq!(after, "---\nitems: ['true', \"null\", 1.00, new] # keep\n---\n正文\n");
    }

    #[test]
    fn structured_values_create_empty_and_nested_collections_and_reject_duplicates() {
        for value in [
            InputValue::List(Vec::new()),
            InputValue::Mapping(Vec::new()),
            InputValue::Mapping(vec![(
                "list".into(),
                InputValue::List(vec![InputValue::Scalar("a,b".into())]),
            )]),
        ] {
            let after = apply("正文\n", set_value(&doc("正文\n"), "config", &value).unwrap());
            assert!(after.ends_with("---\n\n正文\n"));
            assert_eq!(properties(&doc(&after))[0].value.input(), Some(value));
        }
        let duplicate = InputValue::Mapping(vec![
            ("x".into(), InputValue::Scalar("a".into())),
            ("x".into(), InputValue::Scalar("b".into())),
        ]);
        assert!(set_value(&doc("正文\n"), "config", &duplicate).is_err());
        for source in [
            "---\nconfig: &ref {x: a}\n---\n",
            "---\nconfig: {x: a, x: b}\n---\n",
            "---\nconfig:\n  x: a\n  x: b\n---\n",
        ] {
            assert!(set_value(&doc(source), "config", &InputValue::Mapping(Vec::new())).is_err(), "{source}");
        }
        assert!(set_value(&doc("正文\n"), "aero", &InputValue::Mapping(Vec::new())).is_err());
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
        assert!(remove(&d, "weird").is_ok(), "可读映射可以整条删除");
        let anchored = doc("---\nweird: &anchor {nested: 1}\n---\n");
        assert!(remove(&anchored, "weird").is_err(), "锚点不能被静默删除");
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
