//! 局部笔记关系、有限多跳遍历与视图坐标，不改写笔记。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use aero_core::{Workspace, WorkspacePath};
use gpui_kit::{Point, point};

pub const DEFAULT_DEPTH: usize = 2;
pub const NODE_LIMIT: usize = 64;
pub const EDGE_LIMIT: usize = 256;
pub const NODE_WIDTH: f32 = 92.;
pub const NODE_HEIGHT: f32 = 44.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Neighbor {
    pub path: WorkspacePath,
    pub title: String,
    pub distance: usize,
    pub incoming: bool,
    pub outgoing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub source: WorkspacePath,
    pub target: WorkspacePath,
}

#[derive(Default)]
pub struct Graph {
    pub title: String,
    pub neighbors: Vec<Neighbor>,
    pub edges: Vec<Edge>,
    pub truncated: bool,
}

pub fn scan(workspace: &Workspace, note: &WorkspacePath, depth: usize) -> Result<Graph, String> {
    use aero_core::links::{self, Resolution, Resolver};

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
        let text = doc.to_string();
        let mut relative = links::markdown_note_paths(&text, path.parent());
        relative.extend(links::pointers(&text).into_iter().filter_map(|link| {
            let pointer = link.pointer?;
            if url::Url::parse(&pointer.path).is_ok() {
                return None;
            }
            links::resolve_relative(path.parent(), &pointer.path)
        }));
        sources.push((path, title, links::scan(&text), relative));
    }
    let titles: BTreeMap<_, _> =
        sources.iter().map(|(path, title, _, _)| (path.clone(), title.clone())).collect();
    let title = titles.get(note).ok_or("中心笔记不存在或已被忽略")?.clone();
    let paths: BTreeMap<_, _> =
        titles.keys().map(|path| (path.as_str().to_lowercase(), path.clone())).collect();
    let mut edges = BTreeSet::new();
    for (source, _, wiki, relative) in sources {
        for link in wiki {
            if let Resolution::Resolved { path, .. } =
                resolver.resolve(&link.target, link.fragment.as_deref(), source.parent())
                && path != source
            {
                edges.insert((source.clone(), path));
            }
        }
        for target in relative {
            let key = target.to_lowercase();
            if let Some(path) = paths.get(&key).or_else(|| {
                std::path::Path::new(&key)
                    .extension()
                    .is_none()
                    .then(|| paths.get(&format!("{key}.md")))
                    .flatten()
            }) && path != &source
            {
                edges.insert((source.clone(), path.clone()));
            }
        }
    }
    let mut adjacent: BTreeMap<WorkspacePath, BTreeSet<WorkspacePath>> = BTreeMap::new();
    for (source, target) in &edges {
        adjacent.entry(source.clone()).or_default().insert(target.clone());
        adjacent.entry(target.clone()).or_default().insert(source.clone());
    }
    let mut distances = BTreeMap::from([(note.clone(), 0)]);
    let mut queue = VecDeque::from([note.clone()]);
    let mut truncated = false;
    while let Some(path) = queue.pop_front() {
        let distance = distances[&path];
        if distance >= depth {
            continue;
        }
        for neighbor in adjacent.get(&path).into_iter().flatten() {
            if distances.contains_key(neighbor) {
                continue;
            }
            if distances.len() == NODE_LIMIT {
                truncated = true;
                continue;
            }
            distances.insert(neighbor.clone(), distance + 1);
            queue.push_back(neighbor.clone());
        }
    }
    let mut neighbors: Vec<_> = distances
        .iter()
        .filter(|(path, _)| *path != note)
        .map(|(path, &distance)| Neighbor {
            path: path.clone(),
            title: titles[path].clone(),
            distance,
            incoming: edges.contains(&(path.clone(), note.clone())),
            outgoing: edges.contains(&(note.clone(), path.clone())),
        })
        .collect();
    neighbors.sort_by(|a, b| (a.distance, &a.path).cmp(&(b.distance, &b.path)));
    let mut visible: Vec<_> = edges
        .into_iter()
        .filter(|(source, target)| distances.contains_key(source) && distances.contains_key(target))
        .collect();
    visible.sort_by(|a, b| {
        let priority = |edge: &(WorkspacePath, WorkspacePath)| {
            (&edge.0 != note && &edge.1 != note, distances[&edge.0].max(distances[&edge.1]))
        };
        (priority(a), a).cmp(&(priority(b), b))
    });
    truncated |= visible.len() > EDGE_LIMIT;
    let edges =
        visible.into_iter().take(EDGE_LIMIT).map(|(source, target)| Edge { source, target }).collect();
    Ok(Graph { title, neighbors, edges, truncated })
}

pub fn positions(graph: &Graph, center: &WorkspacePath) -> BTreeMap<WorkspacePath, Point<f32>> {
    let mut positions = BTreeMap::from([(center.clone(), point(0.5, 0.5))]);
    let max = graph.neighbors.iter().map(|node| node.distance).max().unwrap_or(1);
    for distance in 1..=max {
        let nodes: Vec<_> = graph.neighbors.iter().filter(|node| node.distance == distance).collect();
        let radius = if max == 1 { 0.38 } else { 0.18 + 0.20 * (distance - 1) as f32 / (max - 1) as f32 };
        for (index, node) in nodes.iter().enumerate() {
            let angle = std::f32::consts::TAU * index as f32 / nodes.len() as f32
                + (distance - 1) as f32 * std::f32::consts::FRAC_PI_2;
            positions
                .insert(node.path.clone(), point(0.5 + radius * angle.cos(), 0.5 + radius * angle.sin()));
        }
    }
    positions
}

struct Drag {
    path: WorkspacePath,
    origin: Point<f32>,
    pointer: Point<f32>,
    moved: bool,
}

pub struct Viewport {
    positions: BTreeMap<WorkspacePath, Point<f32>>,
    zoom: f32,
    offset: Point<f32>,
    drag: Option<Drag>,
}

impl Default for Viewport {
    fn default() -> Self {
        Self { positions: BTreeMap::new(), zoom: 1., offset: point(0., 0.), drag: None }
    }
}

impl Viewport {
    pub fn position(&self, path: &WorkspacePath, initial: Point<f32>) -> Point<f32> {
        self.positions.get(path).copied().unwrap_or(initial)
    }

    pub fn screen(&self, world: Point<f32>) -> Point<f32> {
        let center = point(0.5, 0.5);
        (world - center) * self.zoom + center + self.offset
    }

    fn world(&self, screen: Point<f32>) -> Point<f32> {
        let center = point(0.5, 0.5);
        (screen - center - self.offset) / self.zoom + center
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn zoom_at(&mut self, factor: f32, anchor: Point<f32>) {
        let zoom = (self.zoom * factor).clamp(0.5, 3.);
        let center = point(0.5, 0.5);
        self.offset = anchor - center - (anchor - center - self.offset) * (zoom / self.zoom);
        self.zoom = zoom;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn retain(&mut self, center: &WorkspacePath, graph: &Graph) {
        self.positions
            .retain(|path, _| path == center || graph.neighbors.iter().any(|node| &node.path == path));
    }

    pub fn start_drag(&mut self, path: WorkspacePath, origin: Point<f32>, pointer: Point<f32>) {
        self.drag = Some(Drag { path, origin, pointer, moved: false });
    }

    pub fn update_drag(&mut self, pointer: Point<f32>, size: Point<f32>) -> bool {
        let Some(drag) = &mut self.drag else { return false };
        let delta = pointer - drag.pointer;
        let dx = delta.x * size.x;
        let dy = delta.y * size.y;
        if !drag.moved && dx * dx + dy * dy < 16. {
            return false;
        }
        drag.moved = true;
        let path = drag.path.clone();
        let world = drag.origin + delta / self.zoom;
        let screen = self.screen(world);
        let margin = point((NODE_WIDTH / 2. / size.x).min(0.5), (NODE_HEIGHT / 2. / size.y).min(0.5));
        let screen = point(screen.x.clamp(margin.x, 1. - margin.x), screen.y.clamp(margin.y, 1. - margin.y));
        self.positions.insert(path, self.world(screen));
        true
    }

    pub fn finish_drag(&mut self) -> Option<WorkspacePath> {
        let drag = self.drag.take()?;
        (!drag.moved).then_some(drag.path)
    }

    pub fn cancel_drag(&mut self) {
        self.drag = None;
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_includes_markdown_links_and_effective_references_but_not_images_or_code() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        for (name, text) in [
            (
                "center.md",
                "[one](folder/a.md#heading) [same](folder/a.md) [ref][doc]\n\n[doc]: b.md \"标题\"\n\n![picture](image.md) ![alt [hidden](hidden.md)](x.png)\n\n`[code](code.md)`\n\n```\n[code](code.md)\n```\n\n[web](https://example.com)\n",
            ),
            ("folder/a.md", "[center](../center.md)\n"),
            ("b.md", "正文\n"),
            ("incoming.md", "[ref][center]\n\n[center]: center.md\n"),
            ("image.md", "图片不是笔记链接\n"),
            ("hidden.md", "图片 alt 里的链接不计\n"),
            ("code.md", "代码不计\n"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        let graph = scan(&workspace, &WorkspacePath::new("center.md").unwrap(), DEFAULT_DEPTH).unwrap();
        let paths: Vec<_> = graph.neighbors.iter().map(|node| node.path.as_str()).collect();
        assert_eq!(paths, ["b.md", "folder/a.md", "incoming.md"]);
        assert_eq!(graph.edges.len(), 4);
    }

    #[test]
    fn graph_markdown_paths_are_relative_and_do_not_turn_attachments_into_notes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        for (name, text) in [
            (
                "folder/center.md",
                "[local](local.md) [missing](missing.md) [download](report.pdf) [root](../root.md#h)\n",
            ),
            ("folder/local.md", "正文\n"),
            ("missing.md", "根目录中的同名笔记不应被误选\n"),
            ("folder/report.pdf.md", "附件名不能自动补成笔记\n"),
            ("root.md", "正文\n"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        let graph = scan(&workspace, &WorkspacePath::new("folder/center.md").unwrap(), 1).unwrap();
        assert_eq!(
            graph.neighbors.iter().map(|node| node.path.as_str()).collect::<Vec<_>>(),
            ["folder/local.md", "root.md"]
        );
    }

    #[test]
    fn graph_two_hops_follow_both_directions_and_stop_before_a_third_hop() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("center.md", "[[a]]\n"),
            ("a.md", "[[b]]\n"),
            ("b.md", "[[c]] [[center]]\n"),
            ("c.md", "[[d]]\n"),
            ("d.md", "正文\n"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        let center = WorkspacePath::new("center.md").unwrap();
        let graph = scan(&workspace, &center, 2).unwrap();
        assert_eq!(
            graph.neighbors.iter().map(|node| (node.path.as_str(), node.distance)).collect::<Vec<_>>(),
            [("a.md", 1), ("b.md", 1), ("c.md", 2)]
        );
        assert!(
            scan(&workspace, &center, 3).unwrap().neighbors.iter().any(|node| node.path.as_str() == "d.md")
        );
        assert!(
            !scan(&workspace, &center, 1).unwrap().neighbors.iter().any(|node| node.path.as_str() == "c.md")
        );
    }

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
        let graph = scan(&workspace, &WorkspacePath::new("center.md").unwrap(), 1).unwrap();
        assert_eq!(graph.title, "中心");
        assert_eq!(
            graph.neighbors.iter().map(|n| (n.path.as_str(), n.incoming, n.outgoing)).collect::<Vec<_>>(),
            [("a.md", false, true), ("b.md", true, false), ("both.md", true, true)]
        );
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
        assert!(scan(&workspace, &note, 1).unwrap().neighbors.is_empty());
        for index in 0..70 {
            std::fs::write(dir.path().join(format!("source-{index}.md")), "[[center]]\n").unwrap();
        }
        let graph = scan(&workspace, &note, 1).unwrap();
        assert_eq!(graph.neighbors.len(), 63);
        assert!(graph.truncated);
    }

    #[test]
    fn graph_pointer_labels_are_not_targets_and_external_pointers_are_excluded() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        std::fs::create_dir(dir.path().join("https:")).unwrap();
        std::fs::write(
            dir.path().join("center.md"),
            "[[显示名]](folder/target.md#heading) [[外链]](https://remote)\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("folder/target.md"), "---\ntitle: 真实目标\n---\n正文\n").unwrap();
        std::fs::write(dir.path().join("https:/remote.md"), "不能把外部地址猜成此文件\n").unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let graph = scan(&workspace, &WorkspacePath::new("center.md").unwrap(), 1).unwrap();
        assert_eq!(
            graph.neighbors.iter().map(|node| (node.path.as_str(), node.title.as_str())).collect::<Vec<_>>(),
            [("folder/target.md", "真实目标")]
        );
    }

    #[test]
    fn graph_three_hop_layout_keeps_simple_chain_nodes_clickable() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in
            [("center.md", "[[a]]\n"), ("a.md", "[[b]]\n"), ("b.md", "[[c]]\n"), ("c.md", "正文\n")]
        {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        let center = WorkspacePath::new("center.md").unwrap();
        let graph = scan(&workspace, &center, 3).unwrap();
        let positions = positions(&graph, &center);
        let nodes: Vec<_> = positions.values().collect();
        for (index, a) in nodes.iter().enumerate() {
            for b in &nodes[index + 1..] {
                assert!(
                    (a.x - b.x).abs() * 720. >= NODE_WIDTH || (a.y - b.y).abs() * 360. >= NODE_HEIGHT,
                    "初始布局不能让简单三跳链的节点互相遮挡"
                );
            }
        }
    }

    #[test]
    fn graph_limits_dense_edges_without_losing_the_center_links() {
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<_> = (0..24).map(|index| format!("n{index}")).collect();
        for name in &names {
            let links = names
                .iter()
                .filter(|other| *other != name)
                .map(|other| format!("[[{other}]] "))
                .collect::<String>();
            std::fs::write(dir.path().join(format!("{name}.md")), links).unwrap();
        }
        let workspace = Workspace::open(dir.path()).unwrap();
        let note = WorkspacePath::new("n0.md").unwrap();
        let graph = scan(&workspace, &note, 1).unwrap();
        assert_eq!(graph.neighbors.len(), 23);
        assert_eq!(graph.edges.len(), 256);
        assert!(graph.truncated);
        assert_eq!(
            graph.edges.iter().filter(|edge| edge.source == note || edge.target == note).count(),
            46,
            "截断应优先保留中心的全部入链和出链"
        );
    }

    #[test]
    fn viewport_keeps_zoom_anchor_and_distinguishes_drag_from_click() {
        let path = WorkspacePath::new("a.md").unwrap();
        let mut viewport = Viewport::default();
        let anchor = point(0.75, 0.25);
        viewport.zoom_at(2., anchor);
        assert_eq!(viewport.screen(anchor), anchor);
        viewport.start_drag(path.clone(), point(0.5, 0.5), point(0.5, 0.5));
        assert!(!viewport.update_drag(point(0.501, 0.5), point(600., 300.)));
        assert_eq!(viewport.finish_drag(), Some(path.clone()));
        viewport.start_drag(path.clone(), point(0.5, 0.5), point(0.5, 0.5));
        assert!(viewport.update_drag(point(0.6, 0.6), point(600., 300.)));
        let moved = viewport.position(&path, point(0., 0.));
        assert!((moved.x - 0.55).abs() < 0.0001 && (moved.y - 0.55).abs() < 0.0001);
        assert_eq!(viewport.finish_drag(), None);
        viewport.reset();
        assert_eq!(viewport.zoom(), 1.);
        assert_eq!(viewport.position(&path, point(0.5, 0.5)), point(0.5, 0.5));
    }
}
