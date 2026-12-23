//! 当前笔记的一跳 Wikilink 关系，按路径去重并保留入链、出链方向。

use aero_core::{Workspace, WorkspacePath};

const LIMIT: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Neighbor {
    pub path: WorkspacePath,
    pub title: String,
    pub incoming: bool,
    pub outgoing: bool,
}

#[derive(Default)]
pub struct Graph {
    pub title: String,
    pub neighbors: Vec<Neighbor>,
    pub truncated: bool,
}

pub fn scan(workspace: &Workspace, note: &WorkspacePath) -> Result<Graph, String> {
    use aero_core::links::{self, Resolution, Resolver};
    use std::collections::BTreeMap;

    let (target, _) = workspace.read(note).map_err(|error| error.to_string())?;
    let mut graph = Graph { title: target.title_or(note.stem()), ..Default::default() };
    let mut resolver = Resolver::default();
    let mut sources = Vec::new();
    for path in workspace.notes().map_err(|error| error.to_string())? {
        let (doc, _) = match workspace.read(&path) {
            Ok(source) => source,
            Err(_) if !workspace.exists(&path) => continue,
            Err(error) => return Err(error.to_string()),
        };
        let title = doc.title_or(path.stem());
        resolver.insert(path.clone(), Some(&title), &doc.front_matter_aliases());
        resolver.register_identity(&path, &doc);
        sources.push((path, title, links::scan(&doc.to_string())));
    }
    let titles: BTreeMap<_, _> =
        sources.iter().map(|(path, title, _)| (path.clone(), title.clone())).collect();
    let mut neighbors: BTreeMap<WorkspacePath, Neighbor> = BTreeMap::new();
    for (source, _, links) in sources {
        for link in links {
            let Resolution::Resolved { path, .. } =
                resolver.resolve(&link.target, link.fragment.as_deref(), source.parent())
            else {
                continue;
            };
            if source == path {
                continue;
            }
            let neighbor = if &source == note {
                &path
            } else if &path == note {
                &source
            } else {
                continue;
            };
            let entry = neighbors.entry(neighbor.clone()).or_insert_with(|| Neighbor {
                path: neighbor.clone(),
                title: titles[neighbor].clone(),
                incoming: false,
                outgoing: false,
            });
            entry.incoming |= &path == note;
            entry.outgoing |= &source == note;
        }
    }
    graph.truncated = neighbors.len() > LIMIT;
    graph.neighbors = neighbors.into_values().take(LIMIT).collect();
    Ok(graph)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_keeps_resolved_one_hop_neighbors_and_merges_both_directions() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("center.md", "---\ntitle: 中心\n---\n\n[[a]] [[a#标题]] [[both]] [[center]] [[unknown]]\n"),
            ("a.md", "[[far]]\n"),
            ("b.md", "[[中心]]\n"),
            ("both.md", "[[center]]\n"),
            ("far.md", "正文\n"),
            ("code.md", "`[[center]]`\n\n```\n[[center]]\n```\n"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        let graph = scan(&workspace, &WorkspacePath::new("center.md").unwrap()).unwrap();
        assert_eq!(graph.title, "中心");
        let neighbors: Vec<_> =
            graph.neighbors.iter().map(|n| (n.path.as_str(), n.incoming, n.outgoing)).collect();
        assert_eq!(neighbors, vec![("a.md", false, true), ("b.md", true, false), ("both.md", true, true)]);
        assert!(!graph.truncated);
    }

    #[test]
    fn graph_refuses_ambiguous_names_and_reports_its_display_limit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("center.md"), "[[别名]]\n").unwrap();
        for name in ["one.md", "two.md"] {
            std::fs::write(dir.path().join(name), "---\naliases: [别名]\n---\n\n正文\n").unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        let note = WorkspacePath::new("center.md").unwrap();
        assert!(scan(&workspace, &note).unwrap().neighbors.is_empty());
        for ix in 0..10 {
            std::fs::write(dir.path().join(format!("source-{ix}.md")), "[[center]]\n").unwrap();
        }
        let graph = scan(&workspace, &note).unwrap();
        assert_eq!(graph.neighbors.len(), 8);
        assert!(graph.truncated);
    }
}
