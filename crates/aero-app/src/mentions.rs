//! 未链接提及：扫全库正文，找当前笔记的名字（文件名、front matter 标题、别名）在别的笔记里
//! 出现、但没有链接过来的地方。读的是磁盘上的版本，未保存的编辑要落盘后才会出现。

use std::ops::Range;

use aero_core::{Workspace, WorkspacePath};

/// 一页最多列多少条；名字太常见时全库命中会很多。
const LIMIT: usize = 200;

/// 一处未链接提及。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    /// 来源笔记。
    pub path: WorkspacePath,
    /// 来源笔记的标题（front matter `title`，没有则用文件名）。
    pub title: String,
    /// 命中文字在来源笔记里的字节区间。
    pub range: Range<usize>,
    /// 命中的名字。
    pub name: String,
    /// 命中所在块的纯文本。
    pub body: String,
    /// 命中所在块的 Markdown 源码（截断）。
    pub source: String,
    /// 点击前校验来源是否仍是扫描时的版本，避免旧偏移定位到别的块。
    pub source_hash: u64,
}

#[derive(Default)]
pub struct MentionPage {
    pub hits: Vec<Mention>,
    /// 还有命中没列出来。
    pub truncated: bool,
}

/// 全库扫一遍 `note` 的未链接提及；`note` 自己不参与。
pub fn scan(workspace: &Workspace, note: &WorkspacePath) -> Result<MentionPage, String> {
    let (target, _) = workspace.read(note).map_err(|e| e.to_string())?;
    let mut names = vec![note.stem().to_owned()];
    if let Some((_, title)) = target.front_matter_title() {
        names.push(title);
    }
    names.extend(target.front_matter_aliases());
    let mut page = MentionPage::default();
    for path in workspace.notes().map_err(|e| e.to_string())? {
        if &path == note {
            continue;
        }
        let (doc, stamp) = match workspace.read(&path) {
            Ok(source) => source,
            Err(_) if !workspace.exists(&path) => continue,
            Err(error) => return Err(error.to_string()),
        };
        for mention in aero_core::mentions::mentions(&doc.to_string(), &names) {
            if page.hits.len() == LIMIT {
                page.truncated = true;
                return Ok(page);
            }
            let Some(block) = doc.block_at(mention.range.start) else { continue };
            let raw = doc.slice(doc.content_range(block)).to_string();
            page.hits.push(Mention {
                title: doc.title_or(path.stem()),
                path: path.clone(),
                range: mention.range,
                name: mention.name,
                body: aero_core::index::plain_text(&doc.block_text(block), &block.kind),
                source: snippet(&raw),
                source_hash: stamp.hash,
            });
        }
    }
    Ok(page)
}

/// 片段最多保留大约一段的源码，按字符边界截断。
fn snippet(text: &str) -> String {
    const MAX: usize = 400;
    let text = text.trim();
    if text.len() <= MAX {
        return text.to_owned();
    }
    let mut end = MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use aero_core::{Workspace, WorkspacePath};

    fn workspace(notes: &[(&str, &str)]) -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in notes {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        (dir, workspace)
    }

    #[test]
    fn scan_lists_unlinked_mentions_by_stem_title_and_alias() {
        let (_dir, workspace) = workspace(&[
            ("rust.md", "---\ntitle: Rust 笔记\naliases:\n  - 锈\n---\n\n正文提到 Rust 笔记。\n"),
            ("a.md", "我喜欢 Rust 笔记，也用 [[rust]]。代码里的 `Rust 笔记` 不算。\n"),
            ("b.md", "---\ntitle: Rust 笔记\n---\n\nfront matter 里的不算。\n"),
            ("c.md", "提到 锈 语言。\n"),
        ]);
        let page = scan(&workspace, &WorkspacePath::new("rust.md").unwrap()).unwrap();
        assert!(!page.truncated);
        let found: Vec<(String, String)> =
            page.hits.iter().map(|hit| (hit.path.to_string(), hit.name.clone())).collect();
        assert_eq!(
            found,
            vec![("a.md".to_owned(), "Rust 笔记".to_owned()), ("c.md".to_owned(), "锈".to_owned())]
        );
        let hit = &page.hits[0];
        assert_eq!(hit.title, "a");
        assert_eq!(hit.source, "我喜欢 Rust 笔记，也用 [[rust]]。代码里的 `Rust 笔记` 不算。");
        assert!(hit.body.contains("Rust 笔记"));
        assert_ne!(hit.source_hash, 0);
        assert!(hit.range.start < hit.range.end);
    }

    #[test]
    fn scan_reports_unreadable_sources_instead_of_silently_claiming_no_mentions() {
        let (dir, workspace) = workspace(&[("rust.md", "正文\n")]);
        std::fs::write(dir.path().join("broken.md"), [0xff, 0xfe, 0x00]).unwrap();
        let error =
            scan(&workspace, &WorkspacePath::new("rust.md").unwrap()).err().expect("无效 UTF-8 必须报错");
        assert!(error.contains("broken.md"), "{error}");
    }

    #[test]
    fn scan_stops_at_the_limit_and_says_so() {
        let text = "rust ".repeat(LIMIT + 5);
        let (_dir, workspace) = workspace(&[("rust.md", "正文\n"), ("a.md", &text)]);
        let page = scan(&workspace, &WorkspacePath::new("rust.md").unwrap()).unwrap();
        assert_eq!(page.hits.len(), LIMIT);
        assert!(page.truncated);
    }
}
