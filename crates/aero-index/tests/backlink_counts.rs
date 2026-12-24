use std::sync::Arc;

use aero_core::{Workspace, WorkspacePath, index::MemoryFullTextIndex};
use aero_index::{Indexer, Meta};

#[test]
fn backlink_totals_and_block_filters_are_independent_of_the_page_limit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("target.md"), "body ^one\n\nsecond ^two\n\n[[target]]\n").unwrap();
    let source = format!(
        "{}\n[[target#^one]] [[target#^one]] [[target#^two]] [[target#heading]]\n",
        "[[target]] ".repeat(205)
    );
    std::fs::write(dir.path().join("source.md"), &source).unwrap();
    let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
    let mut index = Indexer::with_parts(
        workspace,
        Meta::open(&dir.path().join("meta.sqlite")).unwrap(),
        Box::new(MemoryFullTextIndex::default()),
    );
    assert!(index.sync_all(|_, _| {}).errors.is_empty());
    let target = WorkspacePath::new("target.md").unwrap();
    let all = index.backlinks(&target, None, 200).unwrap();
    assert_eq!(all.total, 209);
    assert_eq!(all.matched, 209);
    assert_eq!(all.hits.len(), 200);
    let block = index.backlinks(&target, Some("^one"), 1).unwrap();
    assert_eq!(block.total, 209);
    assert_eq!(block.matched, 2);
    assert_eq!(block.hits.len(), 1);
    assert_eq!(&source[block.hits[0].range.clone()], "[[target#^one]]");
    let missing = index.backlinks(&target, Some("^missing"), 200).unwrap();
    assert_eq!(missing.total, 209);
    assert_eq!(missing.matched, 0);
    assert!(missing.hits.is_empty());
    let source_path = WorkspacePath::new("source.md").unwrap();
    std::fs::write(dir.path().join("source.md"), "[[target#^two]]\n").unwrap();
    index.index_note(&source_path).unwrap();
    let updated = index.backlinks(&target, Some("^one"), 200).unwrap();
    assert_eq!(updated.total, 1);
    assert_eq!(updated.matched, 0);
    std::fs::remove_file(dir.path().join("source.md")).unwrap();
    index.remove_note(&source_path).unwrap();
    assert_eq!(index.backlinks(&target, None, 200).unwrap().total, 0);
}

#[test]
fn backlink_pages_walk_every_hit_once_and_keep_the_same_totals() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("target.md"), "body\n").unwrap();
    std::fs::write(dir.path().join("source.md"), "[[target]] ".repeat(205)).unwrap();
    let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
    let mut index = Indexer::with_parts(
        workspace,
        Meta::open(&dir.path().join("meta.sqlite")).unwrap(),
        Box::new(MemoryFullTextIndex::default()),
    );
    assert!(index.sync_all(|_, _| {}).errors.is_empty());
    let target = WorkspacePath::new("target.md").unwrap();

    let first = index.backlinks_page(&target, None, 100, 0).unwrap();
    let second = index.backlinks_page(&target, None, 100, 100).unwrap();
    let third = index.backlinks_page(&target, None, 100, 200).unwrap();
    let past_the_end = index.backlinks_page(&target, None, 100, 205).unwrap();
    for page in [&first, &second, &third, &past_the_end] {
        assert_eq!((page.total, page.matched), (205, 205));
    }
    assert_eq!(first.hits.len(), 100);
    assert_eq!(second.hits.len(), 100);
    assert_eq!(third.hits.len(), 5);
    assert!(past_the_end.hits.is_empty());

    let mut ranges: Vec<_> = first
        .hits
        .iter()
        .chain(&second.hits)
        .chain(&third.hits)
        .map(|hit| (hit.range.start, hit.range.end))
        .collect();
    ranges.sort();
    ranges.dedup();
    assert_eq!(ranges.len(), 205, "分页之间不能重复或漏掉引用");

    // 旧接口仍是第一页，调用方不用跟着改。
    assert_eq!(index.backlinks(&target, None, 100).unwrap().hits, first.hits);
    // 块筛选同样按偏移翻页，total 仍是整篇的计数。
    let block_second = index.backlinks_page(&target, Some("^none"), 10, 10).unwrap();
    assert_eq!((block_second.total, block_second.matched), (205, 0));
    assert!(block_second.hits.is_empty());
}
