//! Immutable disk parses bounded by 128 entries and 32 MiB of estimated retained storage.
use aero_core::{
    Block, BlockKind, CalloutKind, Document, FileStamp, Workspace, WorkspaceError, WorkspacePath,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
};

const MAX_ENTRIES: usize = 128;
const MAX_BYTES: usize = 32 * 1024 * 1024;
#[derive(Default)]
struct Cache {
    entries: VecDeque<Entry>,
    bytes: usize,
}
#[derive(Clone)]
struct ParsedSnapshot {
    document: Arc<Document>,
    bytes: usize,
}
impl ParsedSnapshot {
    fn new(document: Document) -> Self {
        let mut bytes = std::mem::size_of::<Document>() + 2 * document.len().max(1024);
        bytes += document.blocks().roots.capacity() * std::mem::size_of::<Block>();
        for (_, block) in document.blocks().iter() {
            bytes += block.children.capacity() * std::mem::size_of::<Block>();
            bytes += 4 * (std::mem::size_of::<usize>() + std::mem::size_of::<aero_core::Bias>());
            bytes += block.persisted_id.as_ref().map_or(0, |id| id.len() + 2 * std::mem::size_of::<usize>());
            bytes += block.attrs.id.as_ref().map_or(0, String::capacity);
            bytes += block.attrs.classes.capacity() * std::mem::size_of::<String>();
            bytes += block.attrs.classes.iter().map(String::capacity).sum::<usize>();
            bytes += block.attrs.pairs.capacity() * std::mem::size_of::<(String, String)>();
            bytes +=
                block.attrs.pairs.iter().map(|(key, value)| key.capacity() + value.capacity()).sum::<usize>();
            bytes += match &block.kind {
                BlockKind::CodeFence { info } => info.capacity(),
                BlockKind::Directive { name } | BlockKind::FootnoteDefinition { name } => name.capacity(),
                BlockKind::Callout { kind, title, .. } => {
                    title.as_ref().map_or(0, String::capacity)
                        + match kind {
                            CalloutKind::Other(name) => name.capacity(),
                            _ => 0,
                        }
                }
                _ => 0,
            };
        }
        for span in document.parsed_embeds().unwrap_or_default() {
            bytes += 2 * std::mem::size_of_val(span)
                + span.target.capacity()
                + span.fragment.as_ref().map_or(0, String::capacity)
                + span.parameter.as_ref().map_or(0, String::capacity);
        }
        for span in document.parsed_links().unwrap_or_default() {
            bytes += 2 * std::mem::size_of_val(span)
                + span.target.capacity()
                + span.alias.as_ref().map_or(0, String::capacity)
                + span.fragment.as_ref().map_or(0, String::capacity);
        }
        bytes += document.report.clamped_nodes.capacity()
            * std::mem::size_of::<(String, std::ops::Range<usize>, std::ops::Range<usize>)>();
        bytes += document.report.clamped_nodes.iter().map(|(name, _, _)| name.capacity()).sum::<usize>();
        Self { document: Arc::new(document), bytes }
    }
}
type SharedRead = Arc<OnceLock<Result<ParsedSnapshot, std::str::Utf8Error>>>;
struct Entry {
    workspace: String,
    path: WorkspacePath,
    stamp: FileStamp,
    bytes: usize,
    read: SharedRead,
}
fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}
impl Cache {
    fn retain(&mut self, entry: Entry) {
        if entry.bytes > MAX_BYTES {
            return;
        }
        while self.entries.len() >= MAX_ENTRIES || self.bytes + entry.bytes > MAX_BYTES {
            let Some(old) = self.entries.pop_front() else { break };
            self.bytes -= old.bytes;
        }
        self.bytes += entry.bytes;
        self.entries.push_back(entry);
    }

    fn cell(&mut self, workspace: &str, path: &WorkspacePath, stamp: FileStamp) -> SharedRead {
        if let Some(index) =
            self.entries.iter().position(|entry| entry.workspace == workspace && &entry.path == path)
        {
            let mut entry = self.entries.remove(index).unwrap();
            self.bytes -= entry.bytes;
            if entry.stamp == stamp {
                let read = entry.read.clone();
                if let Some(Ok(parsed)) = read.get() {
                    entry.bytes = parsed.bytes;
                }
                self.retain(entry);
                return read;
            }
        }
        let read: SharedRead = Arc::new(OnceLock::new());
        if stamp.size <= MAX_BYTES as u64 {
            self.retain(Entry {
                workspace: workspace.into(),
                path: path.clone(),
                stamp,
                bytes: stamp.size as usize,
                read: read.clone(),
            });
        }
        read
    }

    fn finish(&mut self, read: &SharedRead, bytes: usize) {
        let Some(index) = self.entries.iter().position(|entry| Arc::ptr_eq(&entry.read, read)) else {
            return;
        };
        let mut entry = self.entries.remove(index).unwrap();
        self.bytes -= entry.bytes;
        entry.bytes = bytes;
        self.retain(entry);
    }
}

pub(crate) fn parse(
    workspace: &Workspace,
    path: &WorkspacePath,
    bytes: Vec<u8>,
    stamp: FileStamp,
) -> Result<Arc<Document>, std::str::Utf8Error> {
    let read = cache().lock().expect("source cache lock poisoned").cell(workspace.id(), path, stamp);
    let mut initialized = false;
    let result = read.get_or_init(|| {
        initialized = true;
        Document::from_bytes(&bytes).map(ParsedSnapshot::new)
    });
    if initialized && let Ok(parsed) = result {
        cache().lock().expect("source cache lock poisoned").finish(&read, parsed.bytes);
    }
    result.as_ref().map(|parsed| parsed.document.clone()).map_err(|error| *error)
}

pub(crate) fn load(
    workspace: &Workspace,
    path: &WorkspacePath,
) -> Result<(Arc<Document>, FileStamp), WorkspaceError> {
    workspace.validate_local_path(path)?;
    let (bytes, stamp) = workspace.read_bytes(path)?;
    let document = parse(workspace, path, bytes, stamp)
        .map_err(|_| WorkspaceError::Utf8 { path: workspace.fs_path(path) })?;
    Ok((document, stamp))
}

pub(super) fn read(workspace: &Workspace, path: &WorkspacePath) -> Result<Arc<Document>, String> {
    load(workspace, path).map(|(document, _)| document).map_err(|error| error.to_string())
}

pub(super) fn invalidate(workspace: &str, paths: &[WorkspacePath]) {
    let mut cache = cache().lock().expect("source cache lock poisoned");
    cache.entries.retain(|entry| entry.workspace != workspace || !paths.contains(&entry.path));
    cache.bytes = cache.entries.iter().map(|entry| entry.bytes).sum();
}

#[cfg(test)]
pub(crate) fn cached(workspace: &str, path: &WorkspacePath) -> Option<Arc<Document>> {
    let cache = cache().lock().expect("source cache lock poisoned");
    let entry = cache.entries.iter().find(|entry| entry.workspace == workspace && &entry.path == path)?;
    entry.read.get()?.as_ref().ok().map(|parsed| parsed.document.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn stamp(now: SystemTime, size: u64) -> FileStamp {
        FileStamp { mtime: now, size, hash: 0 }
    }

    #[test]
    fn source_cache_enforces_entry_and_byte_limits_and_preserves_active_readers() {
        let mut cache = Cache::default();
        let now = SystemTime::UNIX_EPOCH;
        let path = WorkspacePath::new("first.md").unwrap();
        let first = cache.cell("workspace", &path, stamp(now, 10));
        assert!(first.set(Ok(ParsedSnapshot::new(Document::from_text("active")))).is_ok());
        for i in 0..MAX_ENTRIES {
            cache.cell("workspace", &WorkspacePath::new(&format!("entry-{i}.md")).unwrap(), stamp(now, 10));
        }
        assert_eq!(cache.entries.len(), MAX_ENTRIES);
        assert!(!Arc::ptr_eq(&first, &cache.cell("workspace", &path, stamp(now, 10))));
        assert_eq!(first.get().unwrap().as_ref().unwrap().document.to_string(), "active");
        let large = WorkspacePath::new("large.md").unwrap();
        let full = cache.cell("workspace", &large, stamp(now, MAX_BYTES as u64));
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.bytes, MAX_BYTES);
        assert!(Arc::ptr_eq(&full, &cache.cell("workspace", &large, stamp(now, MAX_BYTES as u64))));
        let refreshed = cache.cell("workspace", &large, stamp(now, 20));
        assert!(!Arc::ptr_eq(&full, &refreshed));
        assert_eq!(cache.bytes, 20);
        let uncached = WorkspacePath::new("oversized.md").unwrap();
        let first_large = cache.cell("workspace", &uncached, stamp(now, MAX_BYTES as u64 + 1));
        let second_large = cache.cell("workspace", &uncached, stamp(now, MAX_BYTES as u64 + 1));
        assert!(!Arc::ptr_eq(&first_large, &second_large));
        assert_eq!(cache.bytes, 20);
        assert_eq!(cache.entries.len(), 1);
    }
    #[test]
    fn cached_documents_account_for_their_block_tree() {
        let source = "paragraph\n\n".repeat(4000);
        let doc = ParsedSnapshot::new(Document::from_text(&source));
        let mut cache = Cache::default();
        let path = WorkspacePath::new("large.md").unwrap();
        let now = SystemTime::UNIX_EPOCH;
        let first = cache.cell("workspace", &path, stamp(now, source.len() as u64));
        assert!(first.set(Ok(doc)).is_ok());
        let second = cache.cell("workspace", &path, stamp(now, source.len() as u64));
        assert!(Arc::ptr_eq(&first, &second));
        assert!(cache.bytes > source.len(), "a parsed block tree must be charged, not just source bytes");
    }

    #[test]
    fn callout_titles_are_included_in_retained_storage() {
        let title = "x".repeat(8192);
        let small = ParsedSnapshot::new(Document::from_text("> [!NOTE]\n> body\n"));
        let large = ParsedSnapshot::new(Document::from_text(&format!("> [!NOTE] {title}\n> body\n")));
        assert!(
            large.bytes - small.bytes
                >= 2 * (large.document.len().max(1024) - small.document.len().max(1024)) + title.len(),
            "the title owns storage in addition to the Rope estimate"
        );
    }

    #[test]
    fn completed_snapshot_charge_evicts_without_invalidating_readers() {
        let mut cache = Cache::default();
        let path = WorkspacePath::new("source.md").unwrap();
        let first = cache.cell("workspace", &path, stamp(SystemTime::UNIX_EPOCH, 6));
        assert!(first.set(Ok(ParsedSnapshot::new(Document::from_text("active")))).is_ok());
        cache.finish(&first, MAX_BYTES + 1);
        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);
        assert_eq!(first.get().unwrap().as_ref().unwrap().document.to_string(), "active");
    }

    #[test]
    fn content_changes_with_the_same_metadata_do_not_reuse_a_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path()).unwrap();
        let path = WorkspacePath::new("source.md").unwrap();
        workspace.create_bytes(&path, b"first").unwrap();
        let original = std::fs::metadata(workspace.fs_path(&path)).unwrap();
        let first = read(&workspace, &path).unwrap();
        std::fs::write(workspace.fs_path(&path), b"other").unwrap();
        std::fs::File::open(workspace.fs_path(&path))
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(original.modified().unwrap()))
            .unwrap();
        let next = read(&workspace, &path).unwrap();
        assert_eq!(next.to_string(), "other");
        assert!(!Arc::ptr_eq(&first, &next));
    }

    #[test]
    fn identical_revisions_share_one_parse_and_invalidation_replaces_it() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path()).unwrap();
        let path = WorkspacePath::new("source.md").unwrap();
        workspace.create_bytes(&path, b"first").unwrap();
        let first = read(&workspace, &path).unwrap();
        let second = read(&workspace, &path).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        workspace.write_bytes(&path, b"new revision").unwrap();
        invalidate(workspace.id(), std::slice::from_ref(&path));
        let next = read(&workspace, &path).unwrap();
        assert!(!Arc::ptr_eq(&first, &next));
        assert_eq!(next.to_string(), "new revision");
    }
}
