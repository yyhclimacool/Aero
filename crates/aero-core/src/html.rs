//! HTML 剪贴板内容转为可迁移的 Markdown，不执行脚本或读取外部资源。

/// 拒绝超出大小或深度预算的 HTML 输入。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("HTML 内容超过 2 MiB")]
    TooLarge,
    #[error("HTML 嵌套超过 256 层")]
    TooDeep,
}

use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};

/// 转换 HTML 正文与常见结构，过滤可执行内容且不读取远程资源。
pub fn to_markdown(html: &str) -> Result<String, Error> {
    if html.len() > 2 * 1024 * 1024 {
        return Err(Error::TooLarge);
    }
    let dom = html5ever::parse_document(RcDom::default(), Default::default()).one(html);
    let markdown = render(&dom.document, 0)?;
    let markdown = markdown.trim();
    Ok(if markdown.is_empty() { String::new() } else { format!("{markdown}\n") })
}

/// 保留离线打印结构，仅嵌入调用方解析的 PNG 数据，不保留外部资源地址。
pub fn print_body(html: &str, mut image: impl FnMut(&str) -> Option<String>) -> Result<String, Error> {
    if html.len() > 2 * 1024 * 1024 {
        return Err(Error::TooLarge);
    }
    let dom = html5ever::parse_document(RcDom::default(), Default::default()).one(html);
    print_node(&dom.document, 0, &mut image)
}

fn print_node(
    node: &Handle,
    depth: usize,
    image: &mut impl FnMut(&str) -> Option<String>,
) -> Result<String, Error> {
    if depth > 256 {
        return Err(Error::TooDeep);
    }
    let escaped = |text: &str| {
        text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
    };
    if let NodeData::Text { contents } = &node.data {
        return Ok(escaped(&contents.borrow()));
    }
    let tag = if let NodeData::Element { name, .. } = &node.data { name.local.as_ref() } else { "" };
    if matches!(tag, "script" | "style" | "head" | "iframe" | "object" | "template" | "svg" | "link" | "meta")
    {
        return Ok(String::new());
    }
    if tag == "img" {
        let NodeData::Element { attrs, .. } = &node.data else { unreachable!() };
        let attrs = attrs.borrow();
        let attr = |name: &str| {
            attrs.iter().find(|a| a.name.local.as_ref() == name).map(|a| a.value.as_ref()).unwrap_or("")
        };
        let alt = escaped(attr("alt"));
        return Ok(
            match image(attr("src")).filter(|data| {
                data.starts_with("data:image/png;base64,")
                    && data.bytes().all(|b| b.is_ascii_alphanumeric() || b"/:;,=+".contains(&b))
            }) {
                Some(data) => {
                    let width = attr("title")
                        .strip_prefix("aero-print-width:")
                        .and_then(|width| width.parse::<u32>().ok())
                        .unwrap_or(480)
                        .clamp(1, 480);
                    format!("<img src=\"{data}\" alt=\"{alt}\" width=\"{width}\">")
                }
                None => format!("<span>[图片：{alt}]</span>"),
            },
        );
    }
    let body = node
        .children
        .borrow()
        .iter()
        .map(|child| print_node(child, depth + 1, image))
        .collect::<Result<String, _>>()?;
    Ok(match tag {
        "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "strong" | "em" | "b" | "i" | "del" | "s"
        | "u" | "pre" | "code" | "blockquote" | "ul" | "ol" | "li" | "table" | "thead" | "tbody" | "tr"
        | "th" | "td" | "span" | "sup" | "sub" => format!("<{tag}>{body}</{tag}>"),
        "br" | "hr" => format!("<{tag}>"),
        "a" => format!("<u>{body}</u>"),
        "input" => "☐ ".into(),
        _ => body,
    })
}

fn children(node: &Handle, depth: usize) -> Result<String, Error> {
    node.children.borrow().iter().map(|child| render(child, depth + 1)).collect()
}

fn render(node: &Handle, depth: usize) -> Result<String, Error> {
    if depth > 256 {
        return Err(Error::TooDeep);
    }
    match &node.data {
        NodeData::Text { contents } => Ok(escape(&whitespace(&contents.borrow()))),
        NodeData::Document => children(node, depth),
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref();
            if matches!(tag, "script" | "style" | "head" | "iframe" | "object" | "template") {
                return Ok(String::new());
            }
            let attr = |key: &str| {
                attrs.borrow().iter().find(|a| a.name.local.as_ref() == key).map(|a| a.value.to_string())
            };
            match tag {
                "pre" => {
                    let text = raw_text(node, depth)?;
                    let fence = "`".repeat(3.max(longest_ticks(&text) + 1));
                    Ok(format!("{fence}\n{}\n{fence}\n\n", text.trim_end_matches('\n')))
                }
                "code" => {
                    let text = raw_text(node, depth)?;
                    let fence = "`".repeat(1.max(longest_ticks(&text) + 1));
                    Ok(format!("{fence} {} {fence}", whitespace(&text)))
                }
                "br" => Ok("\n".into()),
                "hr" => Ok("---\n\n".into()),
                "table" => table(node, depth),
                "ul" | "ol" => {
                    let mut out = String::new();
                    let mut index = attr("start").and_then(|value| value.parse::<usize>().ok()).unwrap_or(1);
                    for child in node.children.borrow().iter() {
                        if !matches!(&child.data, NodeData::Element { name, .. } if name.local.as_ref() == "li")
                        {
                            continue;
                        }
                        let body = children(child, depth + 1)?;
                        let marker = if tag == "ol" { format!("{index}. ") } else { "- ".into() };
                        out.push_str(&marker);
                        out.push_str(&body.trim().replace('\n', &format!("\n{}", " ".repeat(marker.len()))));
                        out.push('\n');
                        index = index.saturating_add(1);
                    }
                    out.push('\n');
                    Ok(format!("\n{out}"))
                }
                "img" => {
                    let alt = escape(&attr("alt").unwrap_or_default());
                    Ok(match attr("src").as_deref().and_then(destination) {
                        Some(url) => format!("![{alt}](<{url}>)"),
                        None => alt,
                    })
                }
                _ => {
                    let body = children(node, depth)?;
                    Ok(match tag {
                        "p" | "div" | "section" | "article" => format!("{}\n\n", body.trim()),
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => format!(
                            "{} {}\n\n",
                            "#".repeat(tag.as_bytes()[1] as usize - b'0' as usize),
                            body.trim()
                        ),
                        "strong" | "b" => formatted(&body, "**"),
                        "em" | "i" => formatted(&body, "*"),
                        "s" | "del" | "strike" => formatted(&body, "~~"),
                        "blockquote" => format!("> {}\n\n", body.trim().replace('\n', "\n> ")),
                        "a" => match attr("href").as_deref().and_then(destination) {
                            Some(url) => format!("[{}](<{url}>)", body.trim()),
                            None => body,
                        },
                        _ => body,
                    })
                }
            }
        }
        _ => Ok(String::new()),
    }
}

fn raw_text(node: &Handle, depth: usize) -> Result<String, Error> {
    if depth > 256 {
        return Err(Error::TooDeep);
    }
    if let NodeData::Text { contents } = &node.data {
        return Ok(contents.borrow().to_string());
    }
    node.children.borrow().iter().map(|child| raw_text(child, depth + 1)).collect()
}

fn whitespace(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if matches!(c, '\\' | '*' | '_' | '[' | ']' | '`' | '#' | '|' | '<' | '>') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn formatted(text: &str, marker: &str) -> String {
    let body = text.trim();
    if body.is_empty() {
        return text.into();
    }
    format!(
        "{}{marker}{body}{marker}{}",
        if text.starts_with(char::is_whitespace) { " " } else { "" },
        if text.ends_with(char::is_whitespace) { " " } else { "" }
    )
}

fn longest_ticks(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or_default()
}

fn destination(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    match url::Url::parse(text) {
        Ok(url) if !matches!(url.scheme(), "http" | "https" | "mailto") => return None,
        Err(url::ParseError::RelativeUrlWithoutBase) | Ok(_) => {}
        Err(_) => return None,
    }
    Some(text.replace('<', "%3C").replace('>', "%3E").replace(' ', "%20"))
}

fn table(node: &Handle, depth: usize) -> Result<String, Error> {
    fn rows(node: &Handle, depth: usize, out: &mut Vec<Vec<String>>) -> Result<(), Error> {
        if depth > 256 {
            return Err(Error::TooDeep);
        }
        if matches!(&node.data, NodeData::Element { name, .. } if name.local.as_ref() == "tr") {
            let mut row = Vec::new();
            for cell in node.children.borrow().iter() {
                if matches!(&cell.data, NodeData::Element { name, .. } if matches!(name.local.as_ref(), "th" | "td"))
                {
                    row.push(children(cell, depth + 1)?.trim().replace('\n', "<br>"));
                }
            }
            out.push(row);
        } else {
            for child in node.children.borrow().iter() {
                rows(child, depth + 1, out)?;
            }
        }
        Ok(())
    }
    let mut values = Vec::new();
    rows(node, depth, &mut values)?;
    let columns = values.iter().map(Vec::len).max().unwrap_or_default();
    let mut out = String::new();
    for (ix, mut row) in values.into_iter().enumerate() {
        row.resize(columns, String::new());
        out.push_str(&format!("| {} |\n", row.join(" | ")));
        if ix == 0 {
            out.push_str(&format!("| {} |\n", vec!["---"; columns].join(" | ")));
        }
    }
    out.push('\n');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_html_preserves_structure_without_active_content_or_remote_resources() {
        let html = "<style>@import 'https://invalid'</style><script>bad()</script><h1>Title</h1><p onclick='bad()'><strong>bold</strong><a href='https://invalid'>link</a></p><table><tr><th>A</th></tr><tr><td>1</td></tr></table><img src='https://invalid/img.png' alt='remote'>";
        let printed = print_body(html, |_| None).unwrap();
        assert!(printed.contains("<h1>Title</h1>"));
        assert!(printed.contains("<strong>bold</strong>"));
        assert!(printed.contains("<table>") && printed.contains("<td>1</td>"));
        assert!(printed.contains("remote"));
        for forbidden in ["https://", "onclick", "script", "@import", "<img"] {
            assert!(!printed.contains(forbidden), "{printed}");
        }
    }

    #[test]
    fn print_html_only_embeds_resolved_png_data() {
        let printed = print_body("<img src='local.png' alt='local'><img src='secret' alt='other'>", |path| {
            (path == "local.png").then(|| "data:image/png;base64,AQ==".into())
        })
        .unwrap();
        assert!(printed.contains("src=\"data:image/png;base64,AQ==\""));
        assert!(!printed.contains("secret"));
        assert!(printed.contains("other"));
    }

    #[test]
    fn html_preserves_headings_paragraphs_formatting_links_and_entities() {
        let html = "<h2>中文 &amp; Aero</h2><p>用 <strong>Rust</strong> 和 <em>GPUI</em>，<a href=\"https://example.com/a?q=1&amp;x=2\">资料</a>。</p>";
        assert_eq!(
            to_markdown(html).unwrap(),
            "## 中文 & Aero\n\n用 **Rust** 和 *GPUI*，[资料](<https://example.com/a?q=1&x=2>)。\n"
        );
    }

    #[test]
    fn html_preserves_lists_quotes_code_and_tables() {
        assert_eq!(
            to_markdown("<ul><li>一</li><li>二</li></ul><blockquote><p>引用</p></blockquote>").unwrap(),
            "- 一\n- 二\n\n> 引用\n"
        );
        assert_eq!(
            to_markdown("<pre><code>a &lt; b\n```\n</code></pre>").unwrap(),
            "````\na < b\n```\n````\n"
        );
        assert_eq!(
            to_markdown("<table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>").unwrap(),
            "| A | B |\n| --- | --- |\n| 1 | 2 |\n"
        );
    }

    #[test]
    fn html_drops_scripts_styles_handlers_and_unsafe_link_schemes() {
        let html = "<script>alert(1)</script><style>body{color:red}</style><p onclick=\"bad()\"><a href=\"javascript:alert(1)\">安全文字</a> <img src=\"data:text/html,bad\" alt=\"图片\"></p>";
        assert_eq!(to_markdown(html).unwrap(), "安全文字 图片\n");
        assert_eq!(to_markdown("<p>原文 *a* [b] \\</p>").unwrap(), "原文 \\*a\\* \\[b\\] \\\\\n");
    }

    #[test]
    fn html_keeps_word_spacing_and_nested_list_structure() {
        assert_eq!(to_markdown("<p>a<strong> b </strong>c</p>").unwrap(), "a **b** c\n");
        assert_eq!(
            to_markdown("<ol start=\"5\"><li>outer<ul><li>inner</li></ul></li><li>last</li></ol>").unwrap(),
            "5. outer\n   - inner\n6. last\n"
        );
        assert!(matches!(
            to_markdown(&format!("{}x{}", "<div>".repeat(260), "</div>".repeat(260))),
            Err(Error::TooDeep)
        ));
    }

    #[test]
    fn html_handles_fragments_relative_urls_and_empty_content() {
        assert_eq!(
            to_markdown(
                "<!--StartFragment--><p><a href=\"note.md#标题\">本地</a><br>下一行</p><!--EndFragment-->"
            )
            .unwrap(),
            "[本地](<note.md#标题>)\n下一行\n"
        );
        assert!(to_markdown("<script>x</script>").unwrap().is_empty());
        assert!(matches!(to_markdown(&"x".repeat(2 * 1024 * 1024 + 1)), Err(Error::TooLarge)));
    }
}
