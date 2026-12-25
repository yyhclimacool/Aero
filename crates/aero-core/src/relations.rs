//! Logical parent/order relationships are derived from file-owned metadata.
use crate::identity::{self, Metadata, Patch};
use crate::transaction::FileChange;
use crate::{Document, Workspace, WorkspacePath};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct Note {
    pub path: WorkspacePath,
    pub title: String,
    pub metadata: Result<Metadata, String>,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub path: WorkspacePath,
    pub depth: usize,
    pub issue: Option<String>,
}

pub fn rows(notes: &[Note]) -> Vec<Row> {
    let mut owners: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, note) in notes.iter().enumerate() {
        if let Ok(meta) = &note.metadata
            && let Some(id) = &meta.id
        {
            owners.entry(id).or_default().push(index);
        }
    }
    let mut children: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    let mut issues = HashMap::new();
    for (index, note) in notes.iter().enumerate() {
        let paired = (!note.path.parent().is_empty()).then(|| format!("{}.md", note.path.parent()));
        let parent = paired
            .as_ref()
            .and_then(|path| notes.iter().position(|note| note.path.as_str().eq_ignore_ascii_case(path)));
        match &note.metadata {
            Err(error) => {
                issues.insert(index, format!("元数据冲突：{error}"));
            }
            Ok(meta) => {
                if meta.id.as_deref().is_some_and(|id| owners[id].len() > 1) {
                    issues.insert(index, "文档 ID 重复".into());
                }
                if meta.parent.is_some() {
                    issues.insert(index, "旧笔记层级可通过迁移预览整理".into());
                }
            }
        }
        children.entry(parent).or_default().push(index);
    }
    for group in children.values_mut() {
        group.sort_by(|&a, &b| {
            let order = |i: usize| notes[i].metadata.as_ref().ok().and_then(|m| m.order);
            sibling_order(
                (order(a), &notes[a].title, &notes[a].path),
                (order(b), &notes[b].title, &notes[b].path),
            )
        });
    }
    fn walk(
        parent: Option<usize>,
        depth: usize,
        notes: &[Note],
        children: &HashMap<Option<usize>, Vec<usize>>,
        issues: &HashMap<usize, String>,
        seen: &mut HashSet<usize>,
        result: &mut Vec<Row>,
    ) {
        for &index in children.get(&parent).into_iter().flatten() {
            if !seen.insert(index) {
                continue;
            }
            result.push(Row { path: notes[index].path.clone(), depth, issue: issues.get(&index).cloned() });
            walk(Some(index), depth + 1, notes, children, issues, seen, result);
        }
    }
    let mut result = Vec::new();
    walk(None, 0, notes, &children, &issues, &mut HashSet::new(), &mut result);
    result
}

fn sibling_order(
    (left_order, left_title, left_path): (Option<i64>, &str, &WorkspacePath),
    (right_order, right_title, right_path): (Option<i64>, &str, &WorkspacePath),
) -> Ordering {
    left_order
        .is_none()
        .cmp(&right_order.is_none())
        .then(left_order.cmp(&right_order))
        .then_with(|| natural(left_title).cmp(&natural(right_title)))
        .then(left_path.cmp(right_path))
}

const ORDER_STEP: i64 = 1024;

fn numbered_order(index: usize) -> Result<i64, String> {
    i64::try_from(index)
        .ok()
        .and_then(|index| index.checked_add(1)?.checked_mul(ORDER_STEP))
        .ok_or_else(|| "同级顺序超出范围".into())
}

fn natural(value: &str) -> String {
    let mut result = String::new();
    let mut digits = String::new();
    for ch in value.to_lowercase().chars().chain(std::iter::once('\0')) {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            if !digits.is_empty() {
                let significant = digits.trim_start_matches('0');
                result.push_str(&format!("{:020}{}", significant.len(), significant));
                digits.clear();
            }
            result.push(ch);
        }
    }
    result
}

pub fn child(
    workspace: &Workspace,
    parent_path: &WorkspacePath,
    parent: &Document,
) -> Result<(WorkspacePath, Vec<FileChange>), String> {
    child_at(workspace, parent_path, parent, parent.len()..parent.len())
}

pub fn child_at(
    workspace: &Workspace,
    parent_path: &WorkspacePath,
    parent: &Document,
    range: std::ops::Range<usize>,
) -> Result<(WorkspacePath, Vec<FileChange>), String> {
    let before = workspace.read_bytes(parent_path).map_err(|e| e.to_string())?.0;
    if before != parent.to_bytes() {
        return Err("父文档版本已变化，请重新执行".into());
    }
    let (parent_id, edits) = identity::ensure(parent)?;
    let child_dir = parent_path.children_dir().ok_or("父文档不是 Markdown 笔记")?;
    workspace.validate_local_path(&child_dir).map_err(|e| e.to_string())?;
    let mut parent = parent.clone();
    let mut observed = Vec::new();
    let mut siblings = Vec::new();
    let mut ids = HashSet::new();
    for path in workspace.notes().map_err(|e| e.to_string())? {
        let (bytes, _) = workspace.read_bytes(&path).map_err(|e| e.to_string())?;
        let doc = Document::from_bytes(&bytes).map_err(|e| e.to_string())?;
        let meta = identity::read(&doc).map_err(|e| format!("{path}：{e}"))?;
        if let Some(id) = &meta.id
            && !ids.insert(id.clone())
        {
            return Err("文档 ID 重复，请先解决冲突".into());
        }
        if &path != parent_path {
            if path.parent().eq_ignore_ascii_case(child_dir.as_str()) {
                siblings.push((observed.len(), meta.order, doc.title_or(path.stem()), path.clone()));
            }
            observed.push(FileChange { path, before: Some(bytes.clone()), after: Some(bytes) });
        }
    }
    if !edits.is_empty() && ids.contains(&parent_id) {
        return Err("新分配的父文档 ID 已存在，请重试".into());
    }
    // Ordered notes already precede all unordered notes. Preserve their
    // existing values unless the tail has run out of available order numbers.
    let last = siblings.iter().filter_map(|(_, order, _, _)| *order).max().unwrap_or_default().max(0);
    let unordered = siblings.iter().filter(|(_, order, _, _)| order.is_none()).count();
    let renumber = last.checked_add(numbered_order(unordered)?).is_none();
    let mut order = if renumber { 0 } else { last };
    if !renumber {
        siblings.retain(|(_, order, _, _)| order.is_none());
    }
    siblings.sort_by(|a, b| sibling_order((a.1, &a.2, &a.3), (b.1, &b.2, &b.3)));
    for (change, _, _, _) in siblings {
        order = order.checked_add(ORDER_STEP).ok_or("同级顺序超出范围")?;
        let change = &mut observed[change];
        let bytes = change.before.as_deref().ok_or("同级文档已不存在")?;
        let mut doc = Document::from_bytes(bytes).map_err(|e| e.to_string())?;
        let edits = identity::prepare(&doc, &Patch { order: Some(order), ..Patch::default() })?;
        doc.edit_group(edits).map_err(|e| e.to_string())?;
        change.after = Some(doc.to_bytes());
    }
    let order = order.checked_add(ORDER_STEP).ok_or("同级顺序超出范围")?;
    let path = (0..)
        .map(|i| {
            let name = if i == 0 { "未命名.md".to_owned() } else { format!("未命名 {i}.md") };
            WorkspacePath::new(&format!("{child_dir}/{name}")).unwrap()
        })
        .find(|path| !workspace.exists(path))
        .unwrap();
    let mut child = Document::default();
    let id = std::iter::repeat_with(identity::new_document_id)
        .find(|id| id != &parent_id && !ids.contains(id))
        .expect("document ID space is not exhausted");
    let child_edits =
        identity::prepare(&child, &Patch { id: Some(id.clone()), parent: None, order: Some(order) })?;
    child.edit_group(child_edits).map_err(|e| e.to_string())?;
    let link = format!("[[id:{id}|{}]]", path.stem());
    let link = if range.is_empty() && range.start == parent.len() { format!("\n\n{link}\n") } else { link };
    if edits.iter().any(|edit| edit.range.end > range.start) {
        return Err("不能在文档元数据中创建子文档".into());
    }
    parent.edit(crate::Edit::replace(range, link)).map_err(|e| e.to_string())?;
    parent.edit_group(edits).map_err(|e| e.to_string())?;
    observed.extend([
        FileChange { path: parent_path.clone(), before: Some(before), after: Some(parent.to_bytes()) },
        FileChange { path: path.clone(), before: None, after: Some(child.to_bytes()) },
    ]);
    Ok((path, observed))
}

/// Reparent/reorder only metadata. All managed notes are readable and checked
/// before planning, so an unreadable sibling can never be silently skipped.
pub fn reparent(
    workspace: &Workspace,
    path: &WorkspacePath,
    parent: Option<&WorkspacePath>,
    before: Option<&WorkspacePath>,
) -> Result<Vec<FileChange>, String> {
    let mut docs = std::collections::BTreeMap::new();
    let mut originals = std::collections::BTreeMap::new();
    let mut metas = std::collections::BTreeMap::new();
    let mut ids = HashMap::new();
    for path in workspace.notes().map_err(|e| e.to_string())? {
        let (bytes, _) = workspace.read_bytes(&path).map_err(|e| e.to_string())?;
        let doc = Document::from_bytes(&bytes).map_err(|e| format!("{path}：{e}"))?;
        let meta = identity::read(&doc).map_err(|e| format!("{path}：{e}"))?;
        if let Some(id) = &meta.id
            && ids.insert(id.clone(), path.clone()).is_some()
        {
            return Err("文档 ID 重复，请先解决冲突".into());
        }
        originals.insert(path.clone(), bytes);
        metas.insert(path.clone(), meta);
        docs.insert(path, doc);
    }
    if !docs.contains_key(path) {
        return Err("目标文档已不存在".into());
    }
    if parent == Some(path) {
        return Err("文档不能成为自己的子文档".into());
    }
    let target_dir = match parent {
        Some(parent) if parent.is_note() => parent.children_dir().expect("note child directory").to_string(),
        Some(folder) => {
            workspace.validate_local_path(folder).map_err(|e| e.to_string())?;
            if !workspace.fs_path(folder).is_dir() {
                return Err("目标目录已不存在".into());
            }
            folder.to_string()
        }
        None => String::new(),
    };
    if path.children_dir().is_some_and(|children| {
        children.as_str() == target_dir || target_dir.starts_with(&format!("{children}/"))
    }) {
        return Err("不能把笔记移入自己的子目录".into());
    }
    if let Some(parent) = parent.filter(|path| path.is_note()) {
        let doc = docs.get_mut(parent).ok_or("父文档已不存在")?;
        let (_, edits) = identity::ensure(doc)?;
        doc.edit_group(edits).map_err(|e| e.to_string())?;
        doc.reparse();
    }
    let mut siblings: Vec<_> = metas
        .iter()
        .filter(|(p, _)| *p != path && p.parent().eq_ignore_ascii_case(&target_dir))
        .map(|(p, m)| (p.clone(), m.order, docs[p].title_or(p.stem())))
        .collect();
    siblings.sort_by(|a, b| sibling_order((a.1, &a.2, &a.0), (b.1, &b.2, &b.0)));
    let insert = match before {
        Some(before) => siblings.iter().position(|s| &s.0 == before).ok_or("排序目标不是同级文档")?,
        None => siblings.len(),
    };
    siblings.insert(insert, (path.clone(), None, String::new()));
    let gap_order = if siblings.iter().enumerate().all(|(i, s)| i == insert || s.1.is_some()) {
        let previous = insert.checked_sub(1).and_then(|i| siblings[i].1);
        let next = siblings.get(insert + 1).and_then(|s| s.1);
        match (previous, next) {
            (Some(a), Some(b)) => {
                b.checked_sub(a).filter(|gap| *gap > 1).and_then(|gap| a.checked_add(gap / 2))
            }
            (Some(a), None) => a.checked_add(ORDER_STEP),
            (None, Some(b)) => b.checked_sub(ORDER_STEP),
            (None, None) => Some(ORDER_STEP),
        }
    } else {
        None
    };
    for (index, (sibling, _, _)) in siblings.iter().enumerate() {
        if gap_order.is_some() && sibling != path {
            continue;
        }
        let doc = docs.get_mut(sibling).unwrap();
        let patch = Patch {
            id: if sibling == path && metas[path].id.is_none() {
                Some(identity::new_document_id())
            } else {
                None
            },
            parent: (sibling == path).then_some(None),
            order: Some(match gap_order {
                Some(order) => order,
                None => numbered_order(index)?,
            }),
        };
        let edits = identity::prepare(doc, &patch)?;
        doc.edit_group(edits).map_err(|e| e.to_string())?;
        doc.reparse();
    }
    Ok(docs
        .into_iter()
        .map(|(path, doc)| {
            let before = originals.remove(&path).unwrap();
            let after = doc.to_bytes();
            FileChange { path, before: Some(before), after: Some(after) }
        })
        .collect())
}

pub fn reparent_plan(
    workspace: &Workspace,
    path: &WorkspacePath,
    parent: Option<&WorkspacePath>,
    before: Option<&WorkspacePath>,
) -> Result<crate::rename::PathPlan, String> {
    let changes = reparent(workspace, path, parent, before)?;
    let target = match parent {
        Some(parent) => WorkspacePath::new(&format!(
            "{}/{}",
            parent.children_dir().unwrap_or_else(|| parent.clone()),
            path.file_name()
        )),
        None => WorkspacePath::new(path.file_name()),
    }
    .map_err(|e| e.to_string())?;
    let mut map = std::collections::BTreeMap::new();
    if &target != path {
        map.insert(path.clone(), target);
    }
    crate::rename::PathPlan::prepare(workspace, map, changes)
}

pub fn migration(workspace: &Workspace) -> Result<crate::rename::PathPlan, String> {
    use std::collections::BTreeMap;
    let mut notes = BTreeMap::new();
    let mut ids = HashMap::new();
    for path in workspace.notes().map_err(|e| e.to_string())? {
        let (bytes, _) = workspace.read_bytes(&path).map_err(|e| e.to_string())?;
        let doc = Document::from_bytes(&bytes).map_err(|e| e.to_string())?;
        let meta = identity::read(&doc)?;
        if let Some(id) = &meta.id
            && ids.insert(id.clone(), path.clone()).is_some()
        {
            return Err("旧层级有重复文档 ID，请先整理".into());
        }
        notes.insert(path, (bytes, doc, meta));
    }
    fn target(
        path: &WorkspacePath,
        notes: &BTreeMap<WorkspacePath, (Vec<u8>, Document, Metadata)>,
        ids: &HashMap<String, WorkspacePath>,
        visiting: &mut HashSet<WorkspacePath>,
        cache: &mut BTreeMap<WorkspacePath, WorkspacePath>,
    ) -> Result<WorkspacePath, String> {
        if let Some(path) = cache.get(path) {
            return Ok(path.clone());
        }
        if !visiting.insert(path.clone()) {
            return Err("旧笔记层级成环，未迁移".into());
        }
        let mapped = if let Some(id) = &notes[path].2.parent {
            let parent = ids.get(id).ok_or("旧层级的父文档缺失，未迁移")?;
            let parent = target(parent, notes, ids, visiting, cache)?;
            WorkspacePath::new(&format!(
                "{}/{}",
                parent.children_dir().ok_or("父文档路径无效")?,
                path.file_name()
            ))
            .map_err(|e| e.to_string())?
        } else {
            path.clone()
        };
        visiting.remove(path);
        cache.insert(path.clone(), mapped.clone());
        Ok(mapped)
    }
    let mut cache = BTreeMap::new();
    let mut patches = Vec::new();
    for (path, (bytes, doc, meta)) in &notes {
        target(path, &notes, &ids, &mut HashSet::new(), &mut cache)?;
        if meta.parent.is_some() {
            let mut doc = doc.clone();
            let edits = identity::prepare(&doc, &Patch { parent: Some(None), ..Default::default() })?;
            doc.edit_group(edits).map_err(|e| e.to_string())?;
            patches.push(FileChange {
                path: path.clone(),
                before: Some(bytes.clone()),
                after: Some(doc.to_bytes()),
            });
        }
    }
    cache.retain(|from, to| from != to);
    crate::rename::PathPlan::prepare(workspace, cache, patches)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disk_hierarchy_uses_paired_directories_without_parent_metadata() {
        let notes =
            ["project.md", "project/requirements.md", "project/requirements/design.md", "folder/plain.md"]
                .into_iter()
                .map(|path| Note {
                    path: WorkspacePath::new(path).unwrap(),
                    title: path.into(),
                    metadata: Ok(Metadata::default()),
                })
                .collect::<Vec<_>>();
        let rows = rows(&notes);
        assert_eq!(
            rows.iter().find(|row| row.path.as_str() == "project/requirements/design.md").unwrap().depth,
            2
        );
        assert_eq!(rows.iter().find(|row| row.path.as_str() == "project/requirements.md").unwrap().depth, 1);
        assert_eq!(rows.len(), 4);
    }

    #[test]
    fn disk_hierarchy_ignores_legacy_parent_until_explicit_migration() {
        let id = identity::new_document_id();
        let notes = vec![
            Note {
                path: WorkspacePath::new("parent.md").unwrap(),
                title: "parent".into(),
                metadata: Ok(Metadata { id: Some(id.clone()), ..Default::default() }),
            },
            Note {
                path: WorkspacePath::new("child.md").unwrap(),
                title: "child".into(),
                metadata: Ok(Metadata { parent: Some(id), ..Default::default() }),
            },
        ];
        assert_eq!(rows(&notes).iter().find(|row| row.path.as_str() == "child.md").unwrap().depth, 0);
    }

    #[test]
    fn migration_preview_preserves_bytes_and_commit_moves_nested_resources_with_undo() {
        let root = tempfile::tempdir().unwrap();
        let journal = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path()).unwrap();
        let parent_id = identity::new_document_id();
        let child_id = identity::new_document_id();
        let parent = WorkspacePath::new("parent.md").unwrap();
        let child = WorkspacePath::new("child.md").unwrap();
        let grand = WorkspacePath::new("grand.md").unwrap();
        let bytes = format!(
            "---\naero: {{id: {child_id}, parent: {parent_id}, order: 1024}}\n---\n[parent](parent.md)\n"
        );
        workspace
            .create_bytes(
                &parent,
                format!("---\naero: {{id: {parent_id}}}\n---\n[child](child.md)\n").as_bytes(),
            )
            .unwrap();
        workspace.create_bytes(&child, bytes.as_bytes()).unwrap();
        workspace
            .create_bytes(&grand, format!("---\naero: {{parent: {child_id}}}\n---\ngrand\n").as_bytes())
            .unwrap();
        workspace.create_bytes(&WorkspacePath::new("child.assets/image.png").unwrap(), b"image").unwrap();
        std::fs::create_dir_all(root.path().join("child/empty")).unwrap();
        let plan = migration(&workspace).unwrap();
        assert_eq!(workspace.read_bytes(&child).unwrap().0, bytes.as_bytes());
        assert!(!root.path().join("parent").exists());
        plan.validate(&workspace, false).unwrap();
        crate::transaction::Transaction::prepare_paths(
            &workspace,
            journal.path(),
            plan.changes().to_vec(),
            plan.directories(),
        )
        .unwrap()
        .commit(&workspace)
        .unwrap();
        plan.validate(&workspace, true).unwrap();
        assert!(root.path().join("parent/child/empty").is_dir());
        assert_eq!(std::fs::read(root.path().join("parent/child.assets/image.png")).unwrap(), b"image");
        assert!(root.path().join("parent/child/grand.md").is_file());
        let doc = workspace.read(&WorkspacePath::new("parent/child.md").unwrap()).unwrap().0;
        assert_eq!(identity::read(&doc).unwrap().parent, None);
        assert_eq!(identity::read(&doc).unwrap().id.as_deref(), Some(child_id.as_str()));
        assert!(doc.to_string().contains("../parent.md"));
        crate::transaction::Transaction::prepare_paths(
            &workspace,
            journal.path(),
            plan.changes().iter().map(FileChange::reverse).collect(),
            &plan.directories().iter().map(crate::transaction::DirectoryChange::reverse).collect::<Vec<_>>(),
        )
        .unwrap()
        .commit(&workspace)
        .unwrap();
        plan.validate(&workspace, false).unwrap();
        assert_eq!(workspace.read_bytes(&child).unwrap().0, bytes.as_bytes());
        assert!(!root.path().join("parent").exists());
    }

    #[test]
    fn reparent_into_an_ordinary_directory_preserves_directory_placement() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path()).unwrap();
        let source = WorkspacePath::new("source.md").unwrap();
        let folder = WorkspacePath::new("folder").unwrap();
        workspace.create_bytes(&source, b"body").unwrap();
        workspace.create_bytes(&WorkspacePath::new("folder/peer.md").unwrap(), b"peer").unwrap();
        let plan = reparent_plan(
            &workspace,
            &source,
            Some(&folder),
            Some(&WorkspacePath::new("folder/peer.md").unwrap()),
        )
        .unwrap();
        assert_eq!(plan.moves().get(&source), Some(&WorkspacePath::new("folder/source.md").unwrap()));
    }

    #[test]
    fn migration_rejects_missing_parents_cycles_and_collisions_without_writes() {
        for kind in ["missing", "cycle", "collision"] {
            let root = tempfile::tempdir().unwrap();
            let workspace = Workspace::open(root.path()).unwrap();
            let id = identity::new_document_id();
            let path = WorkspacePath::new("child.md").unwrap();
            let bytes = format!("---\naero: {{id: {id}, parent: {id}}}\n---\nbody");
            workspace.create_bytes(&path, bytes.as_bytes()).unwrap();
            if kind != "cycle" {
                workspace
                    .write_bytes(&path, format!("---\naero: {{parent: {id}}}\n---\nbody").as_bytes())
                    .unwrap();
            }
            if kind == "collision" {
                workspace
                    .create_bytes(
                        &WorkspacePath::new("parent.md").unwrap(),
                        format!("---\naero: {{id: {id}}}\n---\n").as_bytes(),
                    )
                    .unwrap();
                workspace.create_bytes(&WorkspacePath::new("parent/child.md").unwrap(), b"keep").unwrap();
            }
            let before = workspace.read_bytes(&path).unwrap().0;
            assert!(migration(&workspace).is_err(), "{kind}");
            assert_eq!(workspace.read_bytes(&path).unwrap().0, before);
        }
    }

    #[test]
    fn reorder_uses_existing_gap_without_writing_unaffected_siblings() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path()).unwrap();
        let paths: Vec<_> = ["a", "b", "c"]
            .into_iter()
            .map(|name| WorkspacePath::new(&format!("{name}.md")).unwrap())
            .collect();
        for (i, path) in paths.iter().enumerate() {
            workspace
                .create_bytes(
                    path,
                    format!(
                        "---\naero: {{id: {}, order: {}}}\n---\n{}",
                        identity::new_document_id(),
                        (i + 1) * 1024,
                        path.stem()
                    )
                    .as_bytes(),
                )
                .unwrap();
        }
        let changes = reparent(&workspace, &paths[2], None, Some(&paths[1])).unwrap();
        assert_eq!(changes.iter().filter(|c| c.before != c.after).count(), 1);
        let changed = changes.iter().find(|c| c.path == paths[2]).unwrap();
        assert_eq!(
            identity::read(&Document::from_bytes(changed.after.as_ref().unwrap()).unwrap()).unwrap().order,
            Some(1536)
        );
    }
    #[test]
    fn child_creation_captures_command_location_and_undo_restores_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let journal = tempfile::tempdir().unwrap();
        let parent_path = WorkspacePath::new("folder/parent.md").unwrap();
        let original = "before /子文档 after\n";
        workspace.create_bytes(&parent_path, original.as_bytes()).unwrap();
        let parent = Document::from_text(original);
        let start = original.find('/').unwrap();
        let (path, changes) =
            child_at(&workspace, &parent_path, &parent, start..start + "/子文档".len()).unwrap();
        assert_eq!(path.as_str(), "folder/parent/未命名.md");
        crate::transaction::Transaction::prepare(&workspace, journal.path(), changes.clone())
            .unwrap()
            .commit(&workspace)
            .unwrap();
        let (child, _) = workspace.read(&path).unwrap();
        let child = identity::read(&child).unwrap();
        let (parent, _) = workspace.read(&parent_path).unwrap();
        assert_eq!(child.parent, None);
        assert!(identity::read(&parent).unwrap().id.is_some());
        assert!(parent.to_string().contains(&format!("before [[id:{}|未命名]] after", child.id.unwrap())));
        crate::transaction::Transaction::prepare(
            &workspace,
            journal.path(),
            changes.iter().map(FileChange::reverse).collect(),
        )
        .unwrap()
        .commit(&workspace)
        .unwrap();
        assert_eq!(workspace.read_bytes(&parent_path).unwrap().0, original.as_bytes());
        assert!(!workspace.exists(&path));
    }

    #[test]
    fn child_creation_rejects_invalid_managed_metadata_before_any_write() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let parent = WorkspacePath::new("parent.md").unwrap();
        workspace.create_bytes(&parent, b"parent").unwrap();
        workspace.create_bytes(&WorkspacePath::new("bad.md").unwrap(), b"---\naero: invalid\n---\n").unwrap();
        assert!(child(&workspace, &parent, &Document::from_text("parent")).is_err());
        assert_eq!(workspace.notes().unwrap().len(), 2);
    }

    #[test]
    fn legacy_parents_are_visible_without_controlling_disk_hierarchy() {
        let parent = identity::new_document_id();
        let note = |name: &str, id: Option<String>, parent: Option<String>, order| Note {
            path: WorkspacePath::new(&format!("{name}.md")).unwrap(),
            title: name.into(),
            metadata: Ok(Metadata { id, parent, order }),
        };
        let notes = vec![
            note("n10", None, None, None),
            note("n2", None, None, None),
            note("child", None, Some(parent.clone()), Some(1024)),
        ];
        let missing = rows(&notes);
        assert!(missing.iter().any(|r| r.issue.as_deref().is_some_and(|issue| issue.contains("迁移"))));
        let mut restored = notes;
        restored.push(note("parent", Some(parent.clone()), None, None));
        let result = rows(&restored);
        assert_eq!(result.iter().find(|r| r.path.stem() == "child").unwrap().depth, 0);
        assert!(
            result.iter().position(|r| r.path.stem() == "n2").unwrap()
                < result.iter().position(|r| r.path.stem() == "n10").unwrap()
        );
        restored.push(note("cycle", Some("cycle".into()), Some("cycle".into()), None));
        assert_eq!(rows(&restored).len(), restored.len());
    }
}
