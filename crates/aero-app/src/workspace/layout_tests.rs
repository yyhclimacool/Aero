//! 标签页、收藏、三栏宽度与分割线的回归（`ui_design.md` 2.1 / 2.3 / 4.1）。

use aero_core::WorkspacePath;
use gpui_kit::{
    App, Entity, Modifiers, MouseButton, MouseDownEvent, TestAppContext, VisualTestContext, point, px, size,
};

use super::tests::{open, wait_until};
use super::{SidebarTab, WorkspaceView};
use crate::actions::{
    ActivateTab, CloseOtherTabs, CloseTab, NewTab, NextTab, PrevTab, ReopenClosedTab, ToggleSidebar,
};

fn note(p: &str) -> WorkspacePath {
    WorkspacePath::new(p).unwrap()
}

fn tab_paths(w: &WorkspaceView, cx: &App) -> Vec<String> {
    let open = w.open.as_ref().unwrap();
    open.tabs.iter().map(|t| t.path(cx).map(|p| p.as_str().to_owned()).unwrap_or_default()).collect()
}

fn active(w: &WorkspaceView) -> usize {
    w.open.as_ref().unwrap().active
}

fn with_root(cx: &mut VisualTestContext, workspace: &Entity<WorkspaceView>) {
    cx.update(|window, cx| {
        window.replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
    });
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn close_index(cx: &mut VisualTestContext, workspace: &Entity<WorkspaceView>) {
    with_root(cx, workspace);
    cx.run_until_parked();
    cx.update(|_, cx| {
        if let Some(open) = workspace.read(cx).open.as_ref() {
            open.search.read(cx).close_blocking();
        }
    });
}

#[gpui_kit::test]
fn editor_split_same_note_shares_edits_and_undo_without_new_tab(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("first\n\nsecond\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    let editor = cx.update(|_, cx| {
        let open = workspace.read(cx).open.as_ref().unwrap();
        assert_eq!(open.tabs.len(), 1, "同篇分栏不能创建新编辑缓冲");
        assert_eq!(open.panes.as_ref().unwrap().layout.tab(0), open.panes.as_ref().unwrap().layout.tab(1));
        open.editor().unwrap().clone()
    });
    assert!(cx.debug_bounds("editor-mirror").is_some());
    for word in ["LEFT", "RIGHT"] {
        editor.update_in(cx, |e, window, cx| e.start_writing(window, cx));
        cx.simulate_input(word);
        draw(cx);
        cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::FocusOtherEditor), cx));
        draw(cx);
    }
    cx.update(|_, cx| assert!(editor.read(cx).index_snapshot().1.contains("RIGHT")));
    cx.simulate_keystrokes("cmd-z");
    draw(cx);
    cx.update(|_, cx| assert!(!editor.read(cx).index_snapshot().1.contains("RIGHT")));
    assert_eq!(cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editors().count()), 1);
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_same_note_click_routes_input_to_the_clicked_block(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("first\n\nsecond\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitSameEditor), cx));
    draw(cx);
    let editor = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
    let id = cx.update(|_, cx| editor.read(cx).mirror_fragments()[0].0);
    let selector = Box::leak(format!("mirror-block:{}", id.0).into_boxed_str());
    let bounds = cx.debug_bounds(selector).expect("同篇镜像应能定位点击块");
    cx.simulate_click(bounds.center(), Modifiers::default());
    for _ in 0..4 {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
    }
    cx.update(|_, cx| {
        assert_eq!(workspace.read(cx).open.as_ref().unwrap().panes.as_ref().unwrap().active, 1);
        assert!(editor.read(cx).is_editing(), "点击镜像必须建立原编辑器的输入焦点");
    });
    cx.simulate_input("!");
    draw(cx);
    cx.update(|_, cx| assert_eq!(editor.read(cx).index_snapshot().1, "first!\n\nsecond\n"));
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_same_note_restores_cursor_after_edits_before_its_block(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("first\n\nsecond\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitSameEditor), cx));
    draw(cx);
    let editor = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
    editor.update_in(cx, |e, window, cx| e.test_focus_unit(1, window, cx));
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::FocusOtherEditor), cx));
    for _ in 0..3 {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
    }
    editor.update_in(cx, |e, window, cx| e.test_focus_unit(0, window, cx));
    cx.simulate_input("+++");
    draw(cx);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::FocusOtherEditor), cx));
    for _ in 0..3 {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
    }
    cx.simulate_input("!");
    draw(cx);
    cx.update(|_, cx| assert_eq!(editor.read(cx).index_snapshot().1, "first+++\n\nsecond!\n"));
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn dragging_a_tab_into_an_editor_pane_reassigns_without_closing_documents(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("first\n"));
    std::fs::write(dir.path().join("b.md"), "second\n").unwrap();
    std::fs::write(dir.path().join("c.md"), "third\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    for path in ["b.md", "c.md"] {
        workspace.update_in(cx, |w, window, cx| w.open_note(note(path), window, cx));
        cx.run_until_parked();
    }
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    let from = cx.debug_bounds("tab:2").unwrap().center();
    let target = cx.debug_bounds("editor-pane-right").unwrap().center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(from + point(px(12.), px(8.)), Some(MouseButton::Left), Modifiers::default());
    draw(cx);
    cx.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
    draw(cx);
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    draw(cx);
    cx.update(|_, cx| {
        let open = workspace.read(cx).open.as_ref().unwrap();
        assert_eq!(
            open.panes.as_ref().unwrap().layout.tab(1),
            Some(open.tabs[2].id),
            "拖动标签应分配到目标栏"
        );
        assert_eq!(open.tabs.len(), 3);
        assert_eq!(open.editors().count(), 3);
    });
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn recursive_panes_temporarily_yield_side_columns_at_minimum_window(cx: &mut TestAppContext) {
    let (_dir, data, workspace) = open(cx, Some("# Readable heading\n\nbody\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.simulate_resize(size(px(1280.), px(820.)));
    for action in [
        Box::new(crate::actions::SplitActiveHorizontal) as Box<dyn gpui_kit::Action>,
        Box::new(crate::actions::SplitActiveVertical),
    ] {
        cx.update(|window, cx| window.dispatch_action(action, cx));
        draw(cx);
    }
    let before = cx.update(|window, cx| {
        let w = workspace.read(cx);
        (w.column_widths(window), w.sidebar_width, w.panel_width, w.sidebar_visible, w.panel_visible)
    });
    let saved = crate::paths::PersistedState::load(data.path());
    cx.simulate_resize(size(px(760.), px(560.)));
    draw(cx);
    let narrow = cx.update(|window, cx| workspace.read(cx).column_widths(window));
    let panes =
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().panes.as_ref().unwrap().layout.leaves());
    let widths: Vec<_> = panes
        .iter()
        .map(|(pane, _)| {
            cx.debug_bounds(Box::leak(format!("editor-pane:{pane}").into_boxed_str())).unwrap().size.width
        })
        .collect();
    cx.simulate_resize(size(px(1280.), px(820.)));
    draw(cx);
    let restored = cx.update(|window, cx| {
        let w = workspace.read(cx);
        (w.column_widths(window), w.sidebar_width, w.panel_width, w.sidebar_visible, w.panel_visible)
    });
    let after = crate::paths::PersistedState::load(data.path());
    close_index(cx, &workspace);
    assert_eq!(narrow, (px(0.), px(0.)), "side columns should yield to readable split editors");
    assert!(widths.iter().all(|width| *width >= px(360.)), "narrow pane widths: {widths:?}");
    assert_eq!(restored, before, "widening restores the requested side columns");
    assert_eq!(saved.sidebar_width, after.sidebar_width);
    assert_eq!(saved.panel_width, after.panel_width);
    assert_eq!(saved.sidebar_visible, after.sidebar_visible);
    assert_eq!(saved.panel_visible, after.panel_visible);
}

#[gpui_kit::test]
fn asymmetric_panes_reserve_content_width_before_side_columns(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# Readable heading\n\nbody\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.simulate_resize(size(px(1280.), px(820.)));
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitActiveHorizontal), cx));
    draw(cx);
    workspace.update(cx, |w, cx| {
        if let super::tabs::EditorLayout::Split { fraction, .. } =
            &mut w.open.as_mut().unwrap().panes.as_mut().unwrap().layout
        {
            *fraction = 0.625;
        }
        cx.notify();
    });
    draw(cx);
    let sides = cx.update(|window, cx| workspace.read(cx).column_widths(window));
    let panes =
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().panes.as_ref().unwrap().layout.leaves());
    let widths: Vec<_> = panes
        .iter()
        .map(|(pane, _)| {
            cx.debug_bounds(Box::leak(format!("editor-pane:{pane}").into_boxed_str())).unwrap().size.width
        })
        .collect();
    close_index(cx, &workspace);
    assert_eq!(sides.1, px(0.), "the right panel yields before the sidebar");
    assert!(widths.iter().all(|width| *width >= px(360.)), "asymmetric pane widths: {widths:?}");
}

#[gpui_kit::test]
fn editor_layout_splits_active_panes_recursively_and_closes_only_the_view(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("body\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    for action in [
        Box::new(crate::actions::SplitActiveHorizontal) as Box<dyn gpui_kit::Action>,
        Box::new(crate::actions::SplitActiveVertical),
    ] {
        cx.update(|window, cx| window.dispatch_action(action, cx));
        draw(cx);
    }
    let leaves =
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().panes.as_ref().unwrap().layout.leaves());
    assert_eq!(leaves.len(), 3, "可以继续拆分活动栏");
    for (pane, _) in &leaves {
        assert!(cx.debug_bounds(Box::leak(format!("editor-pane:{pane}").into_boxed_str())).is_some());
    }
    assert_eq!(cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editors().count()), 1);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::CloseEditorPane), cx));
    draw(cx);
    assert_eq!(
        cx.update(|_, cx| workspace
            .read(cx)
            .open
            .as_ref()
            .unwrap()
            .panes
            .as_ref()
            .unwrap()
            .layout
            .leaves()
            .len()),
        2
    );
    assert_eq!(cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().tabs.len()), 1);
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_layout_restores_nested_directions_and_remaps_removed_tabs(cx: &mut TestAppContext) {
    let (dir, data, workspace) = open(cx, Some("first\n"));
    std::fs::write(dir.path().join("b.md"), "second\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    for action in [
        Box::new(crate::actions::SplitActiveHorizontal) as Box<dyn gpui_kit::Action>,
        Box::new(crate::actions::SplitActiveVertical),
    ] {
        cx.update(|window, cx| window.dispatch_action(action, cx));
        draw(cx);
    }
    let key = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().workspace.id().to_owned());
    let saved = crate::paths::PersistedState::load(data.path());
    assert_eq!(saved.workspaces[&key].editor_layout.as_ref().unwrap().leaves().len(), 3);
    workspace.update_in(cx, |w, window, cx| w.restore_tabs(window, cx));
    cx.run_until_parked();
    draw(cx);
    assert_eq!(
        cx.update(|_, cx| workspace
            .read(cx)
            .open
            .as_ref()
            .unwrap()
            .panes
            .as_ref()
            .unwrap()
            .layout
            .leaves()
            .len()),
        3
    );
    let leaves =
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().panes.as_ref().unwrap().layout.leaves());
    let first = cx.debug_bounds(Box::leak(format!("editor-pane:{}", leaves[0].0).into_boxed_str())).unwrap();
    let lower = cx.debug_bounds(Box::leak(format!("editor-pane:{}", leaves[1].0).into_boxed_str())).unwrap();
    let right = cx.debug_bounds(Box::leak(format!("editor-pane:{}", leaves[2].0).into_boxed_str())).unwrap();
    assert!(first.bottom() <= lower.top());
    assert!(first.right() <= right.left());
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_layout_each_same_note_view_retains_its_own_cursor(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("first\n\nsecond\n\nthird\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    for action in [
        Box::new(crate::actions::SplitActiveHorizontal) as Box<dyn gpui_kit::Action>,
        Box::new(crate::actions::SplitActiveVertical),
    ] {
        cx.update(|window, cx| window.dispatch_action(action, cx));
        draw(cx);
    }
    let editor = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
    let leaves =
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().panes.as_ref().unwrap().layout.leaves());
    for (unit, (pane, _)) in leaves.iter().copied().enumerate() {
        workspace.update_in(cx, |w, window, cx| w.activate_editor_pane(pane, window, cx));
        for _ in 0..3 {
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
        }
        editor.update_in(cx, |e, window, cx| e.test_focus_unit(unit, window, cx));
    }
    for ((pane, _), word) in leaves.iter().copied().zip(["A", "B", "C"]) {
        workspace.update_in(cx, |w, window, cx| w.activate_editor_pane(pane, window, cx));
        for _ in 0..3 {
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
        }
        cx.simulate_input(word);
        draw(cx);
    }
    cx.update(|_, cx| assert_eq!(editor.read(cx).index_snapshot().1, "firstA\n\nsecondB\n\nthirdC\n"));
    assert_eq!(cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editors().count()), 1);
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_layout_rejects_duplicate_pane_ids_and_overflowing_nodes_from_settings(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("body\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    for node in [2, u64::MAX] {
        workspace.update_in(cx, |w, window, cx| {
            let key = w.open.as_ref().unwrap().workspace.id().to_owned();
            w.state.workspaces.insert(
                key,
                crate::paths::WorkspaceUi {
                    tabs: vec!["a.md".into()],
                    editor_layout: Some(super::tabs::EditorLayout::Split {
                        node,
                        vertical: false,
                        fraction: 0.5,
                        first: Box::new(super::tabs::EditorLayout::Leaf { pane: 0, tab: 0 }),
                        second: Box::new(super::tabs::EditorLayout::Leaf { pane: 0, tab: 0 }),
                    }),
                    ..Default::default()
                },
            );
            w.restore_tabs(window, cx);
            assert!(w.open.as_ref().unwrap().panes.is_none(), "非法布局不能重复挂载控件或导致 id 溢出");
        });
    }
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_layout_restoration_deduplicates_document_buffers_for_repeated_paths(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("body\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| {
        let key = w.open.as_ref().unwrap().workspace.id().to_owned();
        w.state.workspaces.insert(
            key,
            crate::paths::WorkspaceUi {
                tabs: vec!["a.md".into(), "a.md".into()],
                active_tab: 1,
                editor_layout: Some(super::tabs::EditorLayout::Split {
                    node: 2,
                    vertical: false,
                    fraction: 0.5,
                    first: Box::new(super::tabs::EditorLayout::Leaf { pane: 0, tab: 0 }),
                    second: Box::new(super::tabs::EditorLayout::Leaf { pane: 1, tab: 1 }),
                }),
                editor_active_pane: 1,
                ..Default::default()
            },
        );
        w.restore_tabs(window, cx);
        assert_eq!(w.open.as_ref().unwrap().tabs.len(), 1, "同篇多视图必须复用同一标签的缓冲");
    });
    cx.run_until_parked();
    draw(cx);
    cx.update(|_, cx| {
        let open = workspace.read(cx).open.as_ref().unwrap();
        let leaves = open.panes.as_ref().unwrap().layout.leaves();
        assert_eq!(leaves[0].1, leaves[1].1);
        assert_eq!(open.editors().count(), 1);
    });
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_vertical_places_panes_above_and_below(cx: &mut TestAppContext) {
    let (_dir, data, workspace) = open(cx, Some("first\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditorVertical), cx));
    draw(cx);
    let top = cx.debug_bounds("editor-pane-left").expect("上栏");
    let bottom = cx.debug_bounds("editor-pane-right").expect("下栏");
    assert!(top.bottom() <= bottom.top());
    assert!(top.size.height > px(150.) && bottom.size.height > px(150.));
    workspace.update_in(cx, |w, window, cx| {
        w.restore_tabs(window, cx);
    });
    draw(cx);
    let top = cx.debug_bounds("editor-pane-left").unwrap();
    let bottom = cx.debug_bounds("editor-pane-right").unwrap();
    assert!(top.bottom() <= bottom.top(), "方向必须随会话恢复");
    let _ = data;
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_shows_distinct_documents_and_keeps_one_buffer_per_path(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# Left\n\nleft body\n"));
    std::fs::write(dir.path().join("b.md"), "# Right\n\nright body\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    let editors =
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editors().cloned().collect::<Vec<_>>());
    assert_eq!(editors.len(), 2);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    let left = cx.debug_bounds("editor-pane-left").expect("分栏应有左侧编辑器");
    let right = cx.debug_bounds("editor-pane-right").expect("分栏应有右侧编辑器");
    assert!(left.right() <= right.left(), "两栏不能重叠");
    assert!(left.size.width > px(200.) && right.size.width > px(200.));
    cx.simulate_click(right.center(), Modifiers::default());
    draw(cx);
    cx.update(|_, cx| assert_eq!(workspace.read(cx).open.as_ref().unwrap().editor(), Some(&editors[1])));
    workspace.update_in(cx, |w, window, cx| {
        w.open_note(note("a.md"), window, cx);
        assert_eq!(w.open.as_ref().unwrap().editors().cloned().collect::<Vec<_>>(), editors);
        assert_eq!(tab_paths(w, cx), ["a.md", "b.md"]);
    });
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::CloseEditorSplit), cx));
    draw(cx);
    assert!(cx.debug_bounds("editor-pane-right").is_none());
    cx.update(|_, cx| {
        assert!(workspace.read(cx).pane_views.is_empty());
        assert!(workspace.read(cx).pane_owners.is_empty());
    });
    assert_eq!(
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editors().count()),
        2,
        "合并视图不关闭笔记"
    );
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn clicking_an_inactive_pane_leaves_native_text_input_on_its_textarea(cx: &mut TestAppContext) {
    use gpui_kit::{EntityInputHandler as _, Focusable as _};
    let (dir, _data, workspace) = open(cx, Some("left body\n"));
    std::fs::write(dir.path().join("b.md"), "right body\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.simulate_resize(size(px(1280.), px(820.)));
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    let editors =
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editors().cloned().collect::<Vec<_>>());
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    let input = editors[1].read_with(cx, |editor, _| editor.test_unit_input(0)).unwrap();
    let at = input.read_with(cx, |input, _| input.input_bounds()).center();
    cx.simulate_click(at, Modifiers::default());
    for _ in 0..3 {
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
    }
    let active = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().cloned());
    let focused = cx.update(|window, cx| input.read(cx).focus_handle(cx).is_focused(window));
    let accepts = cx.update(|window, cx| input.update(cx, |input, cx| input.accepts_text_input(window, cx)));
    close_index(cx, &workspace);
    assert_eq!(active, Some(editors[1].clone()));
    assert!(focused && accepts, "pane activation must not steal the native text input client's focus");
}

#[gpui_kit::test]
fn editor_split_typing_and_closing_preserve_independent_history(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("left\n"));
    std::fs::write(dir.path().join("b.md"), "right\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    let editors =
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editors().cloned().collect::<Vec<_>>());
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    assert!(cx.debug_bounds("editor-pane-right").is_some());
    for (index, word) in [(0, "LEFT"), (1, "RIGHT")] {
        workspace.update_in(cx, |w, window, cx| {
            w.activate_tab(index, window, cx);
            editors[index].update(cx, |editor, cx| editor.start_writing(window, cx));
        });
        cx.simulate_input(word);
        draw(cx);
    }
    cx.simulate_keystrokes("cmd-z");
    draw(cx);
    cx.update(|_, cx| {
        assert!(editors[0].read(cx).index_snapshot().1.contains("LEFT"));
        assert!(!editors[1].read(cx).index_snapshot().1.contains("RIGHT"));
    });
    workspace.update_in(cx, |w, window, cx| {
        w.close_tab(1, window, cx);
    });
    cx.run_until_parked();
    draw(cx);
    assert!(cx.debug_bounds("editor-pane-right").is_none(), "关闭可见笔记应收回分栏");
    cx.update(|_, cx| assert_eq!(tab_paths(workspace.read(cx), cx), ["a.md"]));
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_has_independent_reference_views(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# Left\n\n[[b]]\n"));
    std::fs::write(dir.path().join("b.md"), "# Right\n\n[[a]]\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    cx.update(|_, cx| {
        let open = workspace.read(cx).open.as_ref().unwrap();
        let left = open.tabs[0].editor.as_ref().unwrap().read(cx).reference_view().unwrap();
        let right = open.tabs[1].editor.as_ref().unwrap().read(cx).reference_view().unwrap();
        assert_ne!(left, right, "一个引用视图不能在两栏中重复渲染或改成对方笔记");
    });
    workspace.update_in(cx, |w, window, cx| w.activate_tab(1, window, cx));
    draw(cx);
    cx.update(|_, cx| {
        let open = workspace.read(cx).open.as_ref().unwrap();
        assert_eq!(open.backlinks, open.tabs[1].editor.as_ref().unwrap().read(cx).reference_view().unwrap());
    });
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_divider_resizes_and_persists_the_ratio(cx: &mut TestAppContext) {
    let (dir, data, workspace) = open(cx, Some("left\n"));
    std::fs::write(dir.path().join("b.md"), "right\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    let from = cx.debug_bounds("editor-divider").expect("分割线应能调整栏宽").center();
    let to = from + point(px(80.), px(0.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    draw(cx);
    let left = cx.debug_bounds("editor-pane-left").unwrap();
    let right = cx.debug_bounds("editor-pane-right").unwrap();
    assert!(left.size.width > right.size.width);
    let key = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().workspace.id().to_owned());
    let saved = crate::paths::PersistedState::load(data.path());
    let layout = saved.workspaces[&key].editor_layout.as_ref().unwrap();
    assert_eq!(layout.leaves(), [(0, 0), (1, 1)]);
    assert!(layout.root_split().unwrap().2 > 0.5);
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_restore_remaps_missing_tabs_and_restores_the_active_pane(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("left\n"));
    std::fs::write(dir.path().join("b.md"), "right\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| {
        let key = w.open.as_ref().unwrap().workspace.id().to_owned();
        w.state.workspaces.insert(
            key,
            crate::paths::WorkspaceUi {
                tabs: vec!["a.md".into(), "missing.md".into(), "b.md".into()],
                active_tab: 2,
                editor_layout: Some(super::tabs::EditorLayout::Split {
                    node: 2,
                    vertical: false,
                    fraction: 0.65,
                    first: Box::new(super::tabs::EditorLayout::Leaf { pane: 0, tab: 0 }),
                    second: Box::new(super::tabs::EditorLayout::Leaf { pane: 1, tab: 2 }),
                }),
                editor_active_pane: 1,
                ..Default::default()
            },
        );
        w.restore_tabs(window, cx);
    });
    cx.run_until_parked();
    draw(cx);
    assert!(cx.debug_bounds("editor-pane-left").is_some());
    assert!(cx.debug_bounds("editor-pane-right").is_some());
    cx.update(|_, cx| {
        let w = workspace.read(cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "b.md"]);
        assert_eq!(active(w), 1);
        assert!(
            (w.open.as_ref().unwrap().panes.as_ref().unwrap().layout.root_split().unwrap().2 - 0.65).abs()
                < 0.001
        );
        assert_eq!(w.open.as_ref().unwrap().editors().count(), 2);
    });
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_controls_switch_panes_and_merge_without_closing_tabs(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("left\n"));
    std::fs::write(dir.path().join("b.md"), "right\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    draw(cx);
    let at = cx.debug_bounds("editor-split-button").expect("分栏入口应可点击").center();
    cx.simulate_click(at, Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("editor-pane-right").is_some());
    let at = cx.debug_bounds("focus-other-editor-button").unwrap().center();
    cx.simulate_click(at, Modifiers::default());
    draw(cx);
    cx.update(|window, cx| {
        let w = workspace.read(cx);
        assert_eq!(active(w), 1);
        assert!(w.available_commands(window, cx).iter().any(|command| command.id == "editor-split"));
    });
    let at = cx.debug_bounds("editor-split-button").unwrap().center();
    cx.simulate_click(at, Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("editor-pane-right").is_none());
    cx.update(|_, cx| assert_eq!(tab_paths(workspace.read(cx), cx), ["a.md", "b.md"]));
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_navigation_requests_route_from_their_source_pane(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# Left\n\nleft body\n"));
    std::fs::write(dir.path().join("b.md"), "# Right\n\nright body\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    let left = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().tabs[0].editor.clone().unwrap());
    workspace.update_in(cx, |w, window, cx| w.activate_tab(1, window, cx));
    cx.update(|_, cx| {
        left.update(cx, |_, cx| {
            cx.emit(crate::editor::EditorEvent::LinkClicked {
                target: String::new(),
                fragment: Some("Left".into()),
            })
        })
    });
    draw(cx);
    cx.update(|_, cx| {
        assert_eq!(active(workspace.read(cx)), 0, "请求必须先恢复来源栏，不能把同篇锚点交给另一栏");
        assert!(left.read(cx).highlighted_block().is_some());
    });
    workspace.update_in(cx, |w, window, cx| w.activate_tab(1, window, cx));
    cx.update(|_, cx| {
        let references = left.read(cx).reference_view().unwrap();
        references.update(cx, |_, cx| cx.emit(crate::backlinks::ReferenceOpened::Outgoing("#Left".into())));
    });
    draw(cx);
    cx.update(|_, cx| assert_eq!(active(workspace.read(cx)), 0));
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn editor_split_preserves_graph_mode_when_splitting_and_merging(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("[[b]]\n"));
    std::fs::write(dir.path().join("b.md"), "[[a]]\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| {
        w.activate_tab(0, window, cx);
        w.on_show_backlinks(&crate::actions::ShowBacklinks, window, cx);
    });
    draw(cx);
    let tab = cx.debug_bounds("references-tab-graph").unwrap().center();
    cx.simulate_click(tab, Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("graph-center:a.md").is_some());
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::SplitEditor), cx));
    draw(cx);
    assert!(cx.debug_bounds("graph-center:a.md").is_some());
    assert!(cx.debug_bounds("graph-center:b.md").is_some(), "独立视图应继承当前图谱页并在各自笔记居中");
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::CloseEditorSplit), cx));
    draw(cx);
    assert!(cx.debug_bounds("graph-center:a.md").is_some());
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn opening_tabs_defers_io_and_discards_replaced_loads(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n\nsecond\n").unwrap();
    std::fs::write(dir.path().join("c.md"), "# C\n\nthird\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    workspace.update_in(cx, |w, window, cx| {
        w.open_hit(note("b.md"), 1, true, window, cx);
        assert!(w.open.as_ref().unwrap().editor().is_none(), "opening must not read/parse on UI");
        w.open_hit(note("c.md"), 1, true, window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "c.md"]);
        w.activate_tab(0, window, cx);
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let w = workspace.read(cx);
        assert_eq!(active(w), 0, "background completion must not steal the active tab");
        let loaded = w.open.as_ref().unwrap().tabs[1].editor.as_ref().unwrap().read(cx);
        assert_eq!(loaded.path(), &note("c.md"));
        assert!(loaded.highlighted_block().is_some(), "search jump survives asynchronous loading");
    });
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn closing_a_dirty_tab_waits_for_the_latest_save(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("body\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    let editor = cx.update(|window, cx| {
        let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone();
        editor.update(cx, |e, cx| e.start_writing(window, cx));
        editor
    });
    cx.simulate_input("first");
    workspace.update_in(cx, |w, window, cx| {
        w.close_tab(0, window, cx);
        assert_eq!(w.open.as_ref().unwrap().editor(), Some(&editor), "retain editor until save completes");
    });
    cx.simulate_input("latest");
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(tab_paths(workspace.read(cx), cx), [""]));
    assert!(std::fs::read_to_string(dir.path().join("a.md")).unwrap().contains("latest"));
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn workspace_close_keeps_the_session_until_saves_and_indexes_finish(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("body\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    cx.update(|window, cx| {
        let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone();
        editor.update(cx, |e, cx| e.start_writing(window, cx));
    });
    cx.simulate_input("saved before leaving");
    workspace.update_in(cx, |w, window, cx| {
        w.on_close_workspace(&crate::actions::CloseWorkspace, window, cx);
        assert!(w.open.is_some(), "the session must own all outstanding saves and native cleanup");
    });
    cx.run_until_parked();
    cx.update(|_, cx| assert!(workspace.read(cx).open.is_none()));
    assert!(std::fs::read_to_string(dir.path().join("a.md")).unwrap().contains("saved before leaving"));
}

#[gpui_kit::test]
fn closing_keeps_the_document_visible_until_cleanup_finishes(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# Still visible\n\nbody\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    let before = cx.debug_bounds("editor").unwrap();
    workspace.update_in(cx, |w, window, cx| {
        w.request_operation(super::PendingOperation::CloseWorkspace, window, cx);
        assert!(w.session_closing);
    });
    // Draw before the asynchronous cleanup continuation can dispose of the session.
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let during = cx.debug_bounds("editor");
    cx.run_until_parked();
    assert_eq!(during, Some(before), "closing must retain the document instead of a blank page");
    cx.update(|_, cx| assert!(workspace.read(cx).open.is_none()));
}

#[gpui_kit::test]
fn busy_workspace_shields_visible_controls_and_shortcuts(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# Still visible\n\nbody\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    let editor_bounds = cx.debug_bounds("editor").unwrap();
    workspace.update_in(cx, |w, window, cx| {
        w.session_closing = true;
        w.open.as_ref().unwrap().editor().unwrap().update(cx, |e, cx| {
            assert!(e.suspend_io(cx));
        });
        w.focus_handle.focus(window, cx);
        cx.notify();
    });
    draw(cx);
    assert!(cx.debug_bounds("workspace-busy").is_some());
    cx.simulate_click(editor_bounds.center(), Modifiers::default());
    cx.simulate_input("late input");
    cx.simulate_keystrokes("cmd-t");
    cx.update(|window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx));
    cx.run_until_parked();
    let (sidebar_visible, paths, text) = workspace.update_in(cx, |w, _, cx| {
        let paths = tab_paths(w, cx);
        let editor = w.open.as_ref().unwrap().editor().unwrap();
        let text = editor.read(cx).index_snapshot().1;
        editor.update(cx, |e, cx| e.resume_io(cx));
        w.session_closing = false;
        (w.sidebar_visible, paths, text)
    });
    close_index(cx, &workspace);
    assert!(sidebar_visible, "busy controls must not react to shortcuts or menu actions");
    assert_eq!(paths, ["a.md"]);
    assert_eq!(text, "# Still visible\n\nbody\n");
}

#[gpui_kit::test]
fn load_completion_cannot_resurrect_a_closed_tab(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("body\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    workspace.update_in(cx, |w, window, cx| {
        w.open_note(note("b.md"), window, cx);
        w.close_tab(1, window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md"]);
    });
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(tab_paths(workspace.read(cx), cx), ["a.md"]));
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn document_references_follow_body_instead_of_header_or_sidebar(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# A\n\n正文尾部\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    let footer = cx.debug_bounds("document-references");
    let old_count = cx.debug_bounds("backlink-count");
    let last_block = cx.debug_bounds("unit-2").unwrap();
    close_index(cx, &workspace);
    assert!(old_count.is_none(), "no backlink count above the document");
    let footer = footer.expect("reference information belongs below the document");
    assert!(footer.top() >= last_block.bottom());
    assert!(cx.debug_bounds("context-blank").is_some(), "the right pane stays, with nothing in it yet");
    assert!(cx.debug_bounds("outline-rows").is_none(), "the outline list has moved off this pane");
}

#[gpui_kit::test]
fn long_document_scrolls_to_references_and_opens_outgoing_note(cx: &mut TestAppContext) {
    let source = format!("# A\n\n{}[去目标](b.md#目标:说明)\n", "正文段落\n\n".repeat(40));
    let (dir, _data, workspace) = open(cx, Some(&source));
    std::fs::write(dir.path().join("b.md"), "# 目标:说明\n\n[[a]]\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.simulate_resize(size(px(1100.), px(640.)));
    draw(cx);
    let (search, backlinks) = cx.update(|_, cx| {
        let open = workspace.read(cx).open.as_ref().unwrap();
        (open.search.clone(), open.backlinks.clone())
    });
    wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
    cx.update(|_, cx| search.update(cx, |search, cx| search.note_changed(note("b.md"), cx)));
    wait_until(cx, |cx| cx.update(|_, cx| backlinks.read(cx).total() == Some(1)));
    draw(cx);
    let viewport = cx.debug_bounds("editor").unwrap();
    let footer = cx.debug_bounds("document-references").unwrap();
    assert!(footer.top() > viewport.bottom(), "long notes keep references below the fold");
    workspace.update_in(cx, |w, window, cx| w.on_show_backlinks(&crate::actions::ShowBacklinks, window, cx));
    draw(cx);
    let footer = cx.debug_bounds("document-references").unwrap();
    assert!(footer.top() < viewport.bottom() && footer.top() >= viewport.top());
    let tab = cx.debug_bounds("references-tab-outgoing").unwrap();
    cx.simulate_click(tab.center(), Modifiers::default());
    wait_until(cx, |cx| {
        cx.executor().advance_clock(std::time::Duration::from_millis(200));
        draw(cx);
        cx.debug_bounds("outgoing-link-0").is_some()
    });
    let outgoing = cx.debug_bounds("outgoing-link-0").unwrap();
    assert!(outgoing.top() < viewport.bottom());
    cx.simulate_click(outgoing.center(), Modifiers::default());
    wait_until(cx, |cx| {
        cx.update(|_, cx| {
            workspace.read(cx).open.as_ref().unwrap().editor().unwrap().read(cx).path() == &note("b.md")
        })
    });
    assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), source);
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn status_workspace_path_click_copies_the_full_directory(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    close_index(cx, &workspace);
    let expected = dir.path().canonicalize().unwrap().display().to_string();
    for width in [1000., 480.] {
        cx.simulate_resize(size(px(width), px(640.)));
        draw(cx);
        cx.update(|_, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("unchanged".into())));
        let status = cx.debug_bounds("status-bar").unwrap();
        cx.simulate_click(point(status.left() + px(20.), status.center().y), Modifiers::default());
        draw(cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(expected.as_str()), "copy the full path even when truncated");
    }
    assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "# A\n");
}

#[gpui_kit::test]
fn each_note_opens_in_its_own_tab_and_opening_it_again_switches_back(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n").unwrap();
    std::fs::write(dir.path().join("c.md"), "# C\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    workspace.update_in(cx, |w, window, cx| {
        w.open_note(note("b.md"), window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "b.md"], "新笔记在右边新开一页");
        assert_eq!(active(w), 1);
        w.open_note(note("a.md"), window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "b.md"], "已经打开的不再开一页");
        assert_eq!(active(w), 0);

        w.on_new_tab(&NewTab, window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "", "b.md"]);
        assert!(w.open.as_ref().unwrap().editor().is_none(), "新标签页是空白页");
        w.open_note(note("b.md"), window, cx);
        assert_eq!((tab_paths(w, cx).len(), active(w)), (3, 2), "空白页开着时，已打开的仍然切过去");
        w.activate_tab(1, window, cx);
        w.open_note(note("c.md"), window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "c.md", "b.md"], "新笔记放进空白页");

        w.on_activate_tab(&ActivateTab(usize::MAX), window, cx);
        assert_eq!(active(w), 2, "⌘9 是最后一页");
        w.on_next_tab(&NextTab, window, cx);
        assert_eq!(active(w), 0, "下一页从最后一页绕回第一页");
        w.on_prev_tab(&PrevTab, window, cx);
        assert_eq!(active(w), 2);
    });
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn search_preview_reuses_one_tab_until_it_is_confirmed_or_edited(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    for name in ["b", "c", "d"] {
        std::fs::write(dir.path().join(format!("{name}.md")), format!("# {name}\n")).unwrap();
    }
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| {
        w.open_hit(note("b.md"), 0, true, window, cx);
        w.open_hit(note("c.md"), 0, true, window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "c.md"], "↑↓ 预览一直用同一页");
        assert!(w.open.as_ref().unwrap().tabs[1].preview);
        w.open_hit(note("c.md"), 0, false, window, cx);
        assert!(!w.open.as_ref().unwrap().tabs[1].preview, "⏎ 之后预览页变成普通页");
        w.open_hit(note("d.md"), 0, true, window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "c.md", "d.md"]);
    });
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| {
        let editor = w.open.as_ref().unwrap().editor().cloned().unwrap();
        editor.update(cx, |e, cx| e.start_writing(window, cx));
    });
    cx.simulate_input("!");
    cx.run_until_parked();
    workspace.update_in(cx, |w, window, cx| {
        assert!(!w.open.as_ref().unwrap().tabs[2].preview, "编辑过的预览页留下来");
        w.open_hit(note("b.md"), 0, true, window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "c.md", "d.md", "b.md"]);
    });
    cx.run_until_parked();
    assert!(std::fs::read_to_string(dir.path().join("d.md")).unwrap().contains('!'), "离开的那页已异步落盘");
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn closing_tabs_moves_to_the_neighbour_and_reopen_brings_them_back(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n").unwrap();
    std::fs::write(dir.path().join("c.md"), "# C\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    workspace.update_in(cx, |w, window, cx| {
        w.open_note(note("b.md"), window, cx);
        w.open_note(note("c.md"), window, cx);
        w.activate_tab(1, window, cx);
        w.on_close_tab(&CloseTab, window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "c.md"]);
        assert_eq!(active(w), 1, "关掉当前页停在右边那页");
        w.on_reopen_closed_tab(&ReopenClosedTab, window, cx);
        assert_eq!(tab_paths(w, cx), ["a.md", "c.md", "b.md"]);
        assert_eq!(active(w), 2);

        w.on_close_other_tabs(&CloseOtherTabs, window, cx);
        assert_eq!(tab_paths(w, cx), ["b.md"]);
        w.on_close_tab(&CloseTab, window, cx);
        assert_eq!(tab_paths(w, cx), [""], "关掉最后一页留一张空白页");
        w.on_close_tab(&CloseTab, window, cx);
        assert_eq!(tab_paths(w, cx), [""]);
        w.on_reopen_closed_tab(&ReopenClosedTab, window, cx);
        assert_eq!(tab_paths(w, cx), ["b.md"], "重开最近关的，空白页被用掉");
    });
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn switching_tabs_saves_the_one_left_and_keeps_its_editor(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    let first = cx.update(|window, cx| {
        let editor = workspace.read(cx).open.as_ref().unwrap().editor().cloned().unwrap();
        editor.update(cx, |e, cx| e.start_writing(window, cx));
        editor
    });
    cx.simulate_input("!");
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    cx.run_until_parked();
    assert!(std::fs::read_to_string(dir.path().join("a.md")).unwrap().contains('!'), "切走后异步落盘");
    workspace.update_in(cx, |w, window, cx| {
        assert_eq!(w.open.as_ref().unwrap().tabs[0].editor.as_ref(), Some(&first), "没显示的页保留编辑器");
        w.activate_tab(0, window, cx);
        assert_eq!(w.open.as_ref().unwrap().editor(), Some(&first));
    });
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn tabs_and_favorites_come_back_after_a_restart(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::actions::init(cx);
    });
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    for name in ["a.md", "b.md", "sub/c.md"] {
        std::fs::write(dir.path().join(name), "# 笔记\n").unwrap();
    }
    // 启动时打开最近修改的一篇：让它确定是 a.md
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(dir.path().join("a.md")).unwrap().set_modified(later).unwrap();
    let root = dir.path().to_path_buf();
    let (first, cx) = cx.add_window_view({
        let (root, data) = (root.clone(), data.path().to_path_buf());
        move |window, cx| WorkspaceView::new(Some(root), data, window, cx)
    });
    cx.run_until_parked();
    let (tabs, favorites) = first.update_in(cx, |w, window, cx| {
        w.open_note(note("b.md"), window, cx);
        w.open_note(note("sub/c.md"), window, cx);
        w.activate_tab(1, window, cx);
        w.toggle_favorite(note("sub/c.md"), cx);
        w.flush_all(cx);
        (tab_paths(w, cx), w.favorites())
    });
    assert_eq!(tabs, ["a.md", "b.md", "sub/c.md"]);

    let (second, cx) = cx.add_window_view({
        let data = data.path().to_path_buf();
        move |window, cx| WorkspaceView::new(Some(root), data, window, cx)
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let w = second.read(cx);
        assert_eq!(tab_paths(w, cx), tabs);
        assert_eq!(active(w), 1);
        assert_eq!(w.favorites(), favorites);
        let open = w.open.as_ref().unwrap();
        assert!(open.tabs[0].editor.is_none() && open.tabs[2].editor.is_none(), "没切到的页不加载");
        open.search.read(cx).close_blocking();
    });
}

#[gpui_kit::test]
fn favorites_follow_renames_and_drop_trashed_notes(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, _, cx| {
        let tree = w.open.as_ref().unwrap().tree.clone();
        tree.update(cx, |t, _| t.rescan());
        w.toggle_favorite(note("a.md"), cx);
        w.toggle_favorite(note("b.md"), cx);
        assert_eq!(w.favorites(), [note("a.md"), note("b.md")]);
    });
    draw(cx);
    assert!(cx.debug_bounds("file-tree-favorite:b.md").is_some());
    workspace.update_in(cx, |w, window, cx| w.move_entry(note("a.md"), note("renamed.md"), window, cx));
    wait_until(cx, |cx| cx.update(|_, cx| workspace.read(cx).favorites().contains(&note("renamed.md"))));
    workspace.update_in(cx, |w, window, cx| {
        assert_eq!(tab_paths(w, cx), ["renamed.md"], "标签页跟着改名");
        w.trash_note(&note("b.md"), window, cx);
    });
    wait_until(cx, |cx| cx.update(|_, cx| workspace.read(cx).favorites() == [note("renamed.md")]));
    assert!(!dir.path().join("b.md").exists());
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn consecutive_creates_finish_before_queued_workspace_close(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, window, cx| {
        for _ in 0..3 {
            w.on_new_note(&crate::actions::NewNote, window, cx);
        }
        w.request_operation(super::PendingOperation::CloseWorkspace, window, cx);
        assert!(w.file_guard.is_some());
        assert_eq!(w.operation_queue.len(), 3);
    });
    wait_until(cx, |cx| cx.update(|_, cx| workspace.read(cx).open.is_none()));
    for name in ["未命名.md", "未命名 1.md", "未命名 2.md"] {
        let source = std::fs::read(dir.path().join(name)).unwrap();
        let document = aero_core::Document::from_bytes(&source).unwrap();
        assert!(aero_core::identity::read(&document).unwrap().id.is_some());
        assert!(document.blocks().roots.iter().all(|b| b.kind == aero_core::BlockKind::FrontMatter));
    }
    assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "# A\n");
}

fn open_long_title_tabs(
    cx: &mut TestAppContext,
) -> (tempfile::TempDir, tempfile::TempDir, Entity<WorkspaceView>) {
    let source = format!("# {}\n", "很长的标签标题 Long-unbroken-document-title ".repeat(12));
    let (dir, data, workspace) = open(cx, Some(&source));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    for ix in 1..12 {
        let path = format!("long-title-{ix}.md");
        std::fs::write(dir.path().join(&path), &source).unwrap();
        workspace.update_in(cx, |w, window, cx| w.open_note(note(&path), window, cx));
    }
    workspace.update_in(cx, |w, window, cx| w.activate_tab(0, window, cx));
    close_index(cx, &workspace);
    (dir, data, workspace)
}

fn assert_title_alignment(cx: &mut VisualTestContext, case: &str) {
    let (viewport, fullscreen) = cx.update(|window, _| (window.viewport_size(), window.is_fullscreen()));
    let title = cx.debug_bounds("title-content").unwrap();
    let right = cx.debug_bounds("title-panel").unwrap();
    let strip = cx.debug_bounds("tab-strip").unwrap();
    let tabs = cx.debug_bounds("tabs-viewport").unwrap();
    let new_tab = cx.debug_bounds("new-tab-button").unwrap();
    if let Some(panel) = cx.debug_bounds("context-panel") {
        let editor = cx.debug_bounds("editor-column").unwrap();
        assert_eq!(right.left(), panel.left(), "{case}: title/body panel boundary");
        assert_eq!(right.left(), editor.right(), "{case}: title/editor boundary");
        assert_eq!(right.size.width, panel.size.width, "{case}: panel widths");
    }
    assert_eq!(right.right(), viewport.width, "{case}: right controls stay at window edge");
    assert_eq!(title.right(), viewport.width, "{case}: title content stays inside window");
    // gpui-component's inner `bar` adds pl_3 in fullscreen (12 px at the default rem size).
    assert_eq!(title.left(), px(if fullscreen { 12. } else { 0. }), "{case}: native bar inset");
    if let Some(sidebar) = cx.debug_bounds("sidebar") {
        let left = cx.debug_bounds("title-left").unwrap();
        assert_eq!(left.right(), sidebar.right(), "{case}: sidebar boundary");
    }
    assert_eq!(strip.right(), right.left(), "{case}: tabs cannot push the panel");
    assert!(tabs.size.width > px(0.) && tabs.right() <= new_tab.left(), "{case}: tabs scroll separately");
    assert!(new_tab.right() <= right.left(), "{case}: new-tab does not overlap panel");
    for selector in ["new-tab-button", "panel-toggle-button"] {
        let button = cx.debug_bounds(selector).unwrap();
        assert!(button.size.width > px(0.) && button.size.height > px(0.), "{case}: {selector} has size");
        assert!(
            button.left() >= px(0.)
                && button.right() <= viewport.width
                && button.top() >= title.top()
                && button.bottom() <= title.bottom(),
            "{case}: {selector} is fully inside the title bar: {button:?}"
        );
    }
}

#[gpui_kit::test]
fn title_panel_stays_aligned_with_many_long_tabs_across_window_sizes(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open_long_title_tabs(cx);
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    for fullscreen in [false, true, false] {
        cx.update(|window, _| {
            if window.is_fullscreen() != fullscreen {
                window.toggle_fullscreen();
            }
        });
        for sidebar in [true, false] {
            for panel in [220., 300., 380.] {
                workspace.update_in(cx, |w, _, cx| {
                    w.sidebar_visible = sidebar;
                    w.panel_width = px(panel);
                    cx.notify();
                });
                for width in [1400., 1100., 800., 640., 1400.] {
                    cx.simulate_resize(size(px(width), px(800.)));
                    draw(cx);
                    assert_title_alignment(
                        cx,
                        &format!("width={width}, sidebar={sidebar}, panel={panel}, fullscreen={fullscreen}"),
                    );
                }
            }
        }
    }
}

#[gpui_kit::test]
fn title_tabs_scroll_and_controls_work_while_the_panel_is_resized(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, ScrollEvent, TouchPhase};

    let (_dir, _data, workspace) = open_long_title_tabs(cx);
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    cx.simulate_resize(size(px(1100.), px(800.)));
    draw(cx);
    assert_title_alignment(cx, "before scrolling");
    let tabs = cx.debug_bounds("tabs-viewport").unwrap();
    for (dx, selector) in [(-5000., "tab:11"), (5000., "tab:0")] {
        cx.simulate_event(ScrollEvent {
            position: tabs.center(),
            delta: ScrollDelta::Pixels(point(px(dx), px(0.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Started,
            source: gpui_kit::ScrollSource::Pointer,
        });
        draw(cx);
        let tab = cx.debug_bounds(selector).expect("scrolled tab is rendered");
        assert!(tab.left() >= tabs.left() && tab.right() <= tabs.right(), "{selector} is reachable");
        assert_title_alignment(cx, "after scrolling");
    }
    for sidebar in [true, false] {
        workspace.update_in(cx, |w, _, cx| {
            w.sidebar_visible = sidebar;
            cx.notify();
        });
        draw(cx);
        let start = cx.debug_bounds("split-panel").unwrap().center();
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        draw(cx);
        for dx in [-40., -80., 80., 0.] {
            cx.simulate_mouse_move(start + point(px(dx), px(0.)), MouseButton::Left, Modifiers::default());
            draw(cx);
            assert_title_alignment(cx, &format!("drag dx={dx}, sidebar={sidebar}"));
        }
        cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::default());
        draw(cx);
    }
    cx.simulate_resize(size(px(640.), px(800.)));
    draw(cx);
    let new_tab = cx.debug_bounds("new-tab-button").unwrap();
    cx.simulate_click(new_tab.center(), Modifiers::default());
    draw(cx);
    assert_eq!(cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().tabs.len()), 13);
    assert_title_alignment(cx, "after new tab");
    for visible in [false, true] {
        let toggle = cx.debug_bounds("panel-toggle-button").unwrap();
        cx.simulate_click(toggle.center(), Modifiers::default());
        draw(cx);
        assert_eq!(cx.update(|_, cx| workspace.read(cx).panel_visible), visible);
        assert_title_alignment(cx, "after toggling panel");
    }
}

#[gpui_kit::test]
fn side_columns_keep_their_width_and_the_editor_absorbs_window_changes(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# A\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    let widths = |cx: &mut VisualTestContext, width: f32| {
        cx.simulate_resize(size(px(width), px(800.)));
        draw(cx);
        let sidebar = cx.debug_bounds("sidebar").unwrap().size.width;
        let panel = cx.debug_bounds("context-panel").unwrap().size.width;
        let editor = cx.debug_bounds("editor-column").unwrap().size.width;
        assert_eq!(sidebar + panel + editor, px(width), "三栏正好铺满");
        let status = cx.debug_bounds("status-bar").expect("状态栏");
        assert!(status.bottom() <= px(800.), "状态栏在窗口里");
        (sidebar, panel)
    };
    assert_eq!(widths(cx, 1400.), (px(260.), px(300.)));
    assert_eq!(widths(cx, 1100.), (px(260.), px(300.)), "窗口变窄只压编辑区");
    // 260 + 300 + 360 放不下 800：先把面板压到 220，再压左侧栏
    assert_eq!(widths(cx, 800.), (px(220.), px(220.)));
    assert_eq!(widths(cx, 1400.), (px(260.), px(300.)), "放大后原样回来");
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn dragging_a_divider_resizes_collapses_past_the_minimum_and_double_click_resets(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# A\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    cx.simulate_resize(size(px(1400.), px(800.)));
    draw(cx);
    let drag = |cx: &mut VisualTestContext, handle: &'static str, path: &[f32]| {
        draw(cx);
        let start = cx.debug_bounds(handle).expect(handle).center();
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        draw(cx);
        for dx in path {
            cx.simulate_mouse_move(start + point(px(*dx), px(0.)), MouseButton::Left, Modifiers::default());
            draw(cx);
        }
        let end = start + point(px(*path.last().unwrap()), px(0.));
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        draw(cx);
    };
    let state = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let w = workspace.read(cx);
            (w.sidebar_visible, w.sidebar_width, w.panel_visible, w.panel_width)
        })
    };

    drag(cx, "split-sidebar", &[40., 100.]);
    assert_eq!(state(cx), (true, px(360.), true, px(300.)), "拖多少宽多少");
    assert_eq!(cx.debug_bounds("sidebar").unwrap().size.width, px(360.));

    // 左侧栏收起时拖右边的线：面板只变宽拖过的那么多（原来会跳到上限）
    workspace.update_in(cx, |w, window, cx| w.on_toggle_sidebar(&ToggleSidebar, window, cx));
    drag(cx, "split-panel", &[-40., -80.]);
    assert_eq!(state(cx), (false, px(360.), true, px(380.)));
    workspace.update_in(cx, |w, window, cx| w.on_toggle_sidebar(&ToggleSidebar, window, cx));

    // 往里拖过最小宽度一段就收起；同一次拖动拖回来又展开；在收起状态松手，下次展开回到拖之前的宽度
    drag(cx, "split-sidebar", &[-100., -260., 0., -300.]);
    assert_eq!(state(cx), (false, px(360.), true, px(380.)));
    workspace.update_in(cx, |w, window, cx| w.on_toggle_sidebar(&ToggleSidebar, window, cx));
    draw(cx);
    assert_eq!(cx.debug_bounds("sidebar").unwrap().size.width, px(360.));

    let at = cx.debug_bounds("split-sidebar").unwrap().center();
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    draw(cx);
    assert_eq!(state(cx).1, px(260.), "双击分割线恢复默认宽度");
    let saved = cx.update(|_, cx| crate::paths::PersistedState::load(&workspace.read(cx).data_dir));
    assert_eq!((saved.sidebar_width, saved.panel_width), (Some(260.), Some(380.)), "宽度记下来了");
    close_index(cx, &workspace);
}

#[gpui_kit::test]
fn breadcrumb_folders_reveal_themselves_in_the_file_tree(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    std::fs::create_dir_all(dir.path().join("项目/进行中")).unwrap();
    std::fs::write(dir.path().join("项目/进行中/周计划.md"), "# 周计划\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    let tree = workspace.update_in(cx, |w, window, cx| {
        let tree = w.open.as_ref().unwrap().tree.clone();
        tree.update(cx, |t, _| t.rescan());
        w.open_note(note("项目/进行中/周计划.md"), window, cx);
        tree.update(cx, |t, cx| t.collapse_all(cx));
        w.sidebar_tab = SidebarTab::Search;
        tree
    });
    draw(cx);
    for crumb in ["crumb-workspace", "crumb:项目", "crumb:项目/进行中", "crumb-note"] {
        assert!(cx.debug_bounds(crumb).is_some(), "路径里有 {crumb}");
    }
    let at = cx.debug_bounds("crumb:项目").unwrap().center();
    cx.simulate_click(at, Modifiers::default());
    draw(cx);
    cx.update(|_, cx| {
        assert_eq!(workspace.read(cx).sidebar_tab, SidebarTab::Files, "点路径切回文件视图");
        assert_eq!(tree.read(cx).selected_folder().map(|p| p.as_str()), Some("项目"));
    });
    assert!(cx.debug_bounds("file-tree-folder:项目/进行中").is_some(), "展开到被点的文件夹");
    close_index(cx, &workspace);
}

/// 文件监听的一批变化：只改了已有笔记的内容（包括自己的自动保存）不动文件树；
/// 有新笔记时在后台重扫，界面线程上不做目录遍历（有安全软件审计文件访问时一次要几秒）。
#[gpui_kit::test]
fn saving_a_note_leaves_the_tree_alone_and_new_files_rescan_in_the_background(cx: &mut TestAppContext) {
    use crate::watch::Batch;
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    let tree = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().tree.clone());
    workspace.update_in(cx, |w, window, cx| {
        w.on_workspace_changed(&Batch { changed: vec![note("a.md")], ..Default::default() }, window, cx);
        assert!(!tree.read(cx).is_scanning(), "只改内容不重扫");
    });
    std::fs::write(dir.path().join("b.md"), "# B\n").unwrap();
    workspace.update_in(cx, |w, window, cx| {
        w.on_workspace_changed(&Batch { changed: vec![note("b.md")], ..Default::default() }, window, cx);
        w.on_workspace_changed(&Batch { rescan: true, ..Default::default() }, window, cx);
        assert!(tree.read(cx).is_scanning(), "新笔记触发重扫");
        assert!(!tree.read(cx).contains(&note("b.md")), "界面线程上没有同步遍历");
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(tree.read(cx).contains(&note("b.md")));
        assert!(!tree.read(cx).is_scanning(), "扫描中又来的请求合并成一次补扫，然后停下");
    });
    close_index(cx, &workspace);
}

/// 侧栏底部的 Workspace 切换器（`ui_design.md` 3.1）：默认收起，点开列出最近打开过的 Workspace；
/// 已经不存在的目录不列出来，当前的那个有标记。
#[gpui_kit::test]
fn sidebar_switcher_lists_recent_workspaces_and_skips_missing_ones(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    let other = tempfile::tempdir().unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, _, cx| {
        w.state.recent_workspaces =
            vec![other.path().to_path_buf(), dir.path().join("gone"), dir.path().to_path_buf()];
        cx.notify();
    });
    draw(cx);
    let sidebar = cx.debug_bounds("sidebar").expect("左侧栏");
    let trigger = cx.debug_bounds("workspace-switcher").expect("侧栏底部有 Workspace 切换器");
    assert!(cx.debug_bounds("workspace-switcher-menu").is_none(), "默认收起");
    assert!(trigger.left() >= sidebar.left() && trigger.bottom() <= sidebar.bottom(), "切换器在左侧栏里");
    cx.simulate_click(trigger.center(), Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("workspace-switcher-menu").is_some(), "点开列出最近打开的 Workspace");
    assert!(cx.debug_bounds("workspace-switcher-item-0").is_some(), "还在的 Workspace 排在前面");
    assert!(cx.debug_bounds("workspace-switcher-item-1").is_some(), "当前 Workspace 也在列表里");
    assert!(cx.debug_bounds("workspace-switcher-item-2").is_none(), "已经不存在的目录不列出");
    assert!(cx.debug_bounds("workspace-switcher-current").is_some(), "当前 Workspace 有标记");
    close_index(cx, &workspace);
}

/// 选中最近列表里的另一个 Workspace：菜单收起，当前窗口换成那个 Workspace。
#[gpui_kit::test]
fn picking_a_recent_workspace_switches_the_session(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("z.md"), "# Z\n").unwrap();
    let other_root = other.path().canonicalize().unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, _, cx| {
        w.state.recent_workspaces = vec![other.path().to_path_buf(), dir.path().to_path_buf()];
        cx.notify();
    });
    draw(cx);
    let trigger = cx.debug_bounds("workspace-switcher").expect("侧栏底部有 Workspace 切换器");
    cx.simulate_click(trigger.center(), Modifiers::default());
    draw(cx);
    let row = cx.debug_bounds("workspace-switcher-item-0").expect("列出最近打开的 Workspace");
    cx.simulate_click(row.center(), Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("workspace-switcher-menu").is_none(), "选完就收起");
    wait_until(cx, |cx| {
        cx.update(|_, cx| {
            workspace.read(cx).open.as_ref().map(|open| open.workspace.root().to_path_buf())
                == Some(other_root.clone())
        })
    });
    close_index(cx, &workspace);
}

/// 菜单开着时点别处：菜单收起，笔记不受影响。
#[gpui_kit::test]
fn clicking_outside_closes_the_switcher_menu(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, _, cx| {
        w.state.recent_workspaces = vec![dir.path().to_path_buf()];
        cx.notify();
    });
    draw(cx);
    let trigger = cx.debug_bounds("workspace-switcher").expect("侧栏底部有 Workspace 切换器");
    cx.simulate_click(trigger.center(), Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("workspace-switcher-menu").is_some());
    let elsewhere = cx.debug_bounds("editor-column").expect("编辑区").center();
    cx.simulate_click(elsewhere, Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("workspace-switcher-menu").is_none(), "点菜单外面就收起");
    close_index(cx, &workspace);
}

/// 菜单开着时按 Esc：菜单收起，焦点不落到别处。
#[gpui_kit::test]
fn escape_closes_the_switcher_menu(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    workspace.update_in(cx, |w, _, cx| {
        w.state.recent_workspaces = vec![dir.path().to_path_buf()];
        cx.notify();
    });
    draw(cx);
    let trigger = cx.debug_bounds("workspace-switcher").expect("侧栏底部有 Workspace 切换器");
    cx.simulate_click(trigger.center(), Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("workspace-switcher-menu").is_some());
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(cx.debug_bounds("workspace-switcher-menu").is_none(), "Esc 收起菜单");
    close_index(cx, &workspace);
}

/// 专注模式（`ui_design.md` 2.2）：⌘⌥\ 隐藏两侧面板、标签页与状态栏，只留正文和一条 2 px 的保存/冲突指示。
#[gpui_kit::test]
fn focus_mode_hides_panels_tab_strip_and_status_bar(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# A\n\nbody\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    for selector in ["sidebar", "context-panel", "status-bar", "tab-strip"] {
        assert!(cx.debug_bounds(selector).is_some(), "进入前有 {selector}");
    }
    workspace.update_in(cx, |w, window, cx| w.focus_handle.focus(window, cx));
    cx.simulate_keystrokes("cmd-alt-\\");
    draw(cx);
    for selector in ["sidebar", "context-panel", "status-bar", "tab-strip"] {
        assert!(cx.debug_bounds(selector).is_none(), "专注模式里不画 {selector}");
    }
    assert!(cx.debug_bounds("editor").is_some(), "正文还在");
    let indicator = cx.debug_bounds("focus-indicator").expect("2 px 保存/冲突指示");
    assert_eq!(indicator.size.height, px(2.));
    close_index(cx, &workspace);
}

/// 再按一次 ⌘⌥\ 或浏览态下按 Esc 退出专注模式。
#[gpui_kit::test]
fn focus_mode_leaves_on_the_same_shortcut_and_on_escape_in_browse_state(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# A\n\nbody\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    workspace.update_in(cx, |w, window, cx| w.focus_handle.focus(window, cx));
    cx.simulate_keystrokes("cmd-alt-\\");
    draw(cx);
    assert!(cx.debug_bounds("sidebar").is_none());
    cx.simulate_keystrokes("cmd-alt-\\");
    draw(cx);
    assert!(cx.debug_bounds("sidebar").is_some(), "再按一次退出");

    cx.simulate_keystrokes("cmd-alt-\\");
    draw(cx);
    assert!(cx.debug_bounds("sidebar").is_none());
    cx.update(|window, cx| {
        let editor = workspace.read(cx).open.as_ref().unwrap().editor().cloned().unwrap();
        editor.update(cx, |e, cx| e.focus_browse(window, cx));
    });
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(cx.debug_bounds("sidebar").is_some(), "浏览态下 Esc 退出专注模式");
    close_index(cx, &workspace);
}

/// 专注模式里两侧的开关不生效：面板仍然不画，记住的布局也不变。
#[gpui_kit::test]
fn focus_mode_keeps_the_panels_hidden_when_their_toggles_fire(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# A\n\nbody\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    workspace.update_in(cx, |w, window, cx| w.focus_handle.focus(window, cx));
    cx.simulate_keystrokes("cmd-alt-\\");
    draw(cx);
    workspace.update_in(cx, |w, window, cx| {
        w.on_toggle_sidebar(&ToggleSidebar, window, cx);
        w.on_toggle_panel(&crate::actions::TogglePanel, window, cx);
        assert!(w.sidebar_visible && w.panel_visible, "专注模式里不折叠两侧");
    });
    draw(cx);
    assert!(cx.debug_bounds("sidebar").is_none());
    assert!(cx.debug_bounds("context-panel").is_none());
    close_index(cx, &workspace);
}

// ---- 浏览历史（`ui_design.md` 3.3）----

fn editor_path(workspace: &Entity<WorkspaceView>, cx: &App) -> String {
    workspace
        .read(cx)
        .open
        .as_ref()
        .and_then(|open| open.editor())
        .map(|editor| editor.read(cx).path().as_str().to_owned())
        .unwrap_or_default()
}

fn focus_editor(cx: &mut VisualTestContext, workspace: &Entity<WorkspaceView>) {
    cx.update(|window, cx| {
        let editor = workspace.read(cx).open.as_ref().and_then(|open| open.editor().cloned());
        if let Some(editor) = editor {
            editor.update(cx, |e, cx| e.focus_browse(window, cx));
        }
    });
}

/// ⌘[ 回到离开时的那篇笔记、那个块；⌘] 再回到目的地。
#[gpui_kit::test]
fn browsing_history_returns_to_the_note_and_block_you_left(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n\nfirst\n\nsecond\n\nthird\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n\nbody\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    workspace.update_in(cx, |w, window, cx| {
        w.navigate_note(&note("a.md"), super::tabs::Navigation::Block(2), window, cx);
        w.open_note(note("b.md"), window, cx);
    });
    wait_until(cx, |cx| cx.update(|_, cx| editor_path(&workspace, cx) == "b.md"));

    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-[");
    wait_until(cx, |cx| cx.update(|_, cx| editor_path(&workspace, cx) == "a.md"));
    cx.update(|_, cx| {
        let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone();
        assert_eq!(editor.read(cx).position_ordinal(), Some(2), "后退回到离开时所在的块");
    });

    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-]");
    wait_until(cx, |cx| cx.update(|_, cx| editor_path(&workspace, cx) == "b.md"));
    close_index(cx, &workspace);
}

/// 搜索里 ↑↓ 的预览不入栈：后退无处可去。
#[gpui_kit::test]
fn preview_navigation_does_not_enter_the_browsing_history(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n\nbody\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n\nbody\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    workspace.update_in(cx, |w, window, cx| w.open_hit(note("b.md"), 1, true, window, cx));
    wait_until(cx, |cx| cx.update(|_, cx| editor_path(&workspace, cx) == "b.md"));

    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-[");
    draw(cx);
    cx.update(|_, cx| assert_eq!(editor_path(&workspace, cx), "b.md", "预览不入栈，后退无处可去"));
    close_index(cx, &workspace);
}

/// 后退之后再走一条新路，前进方向上的旧条目作废。
#[gpui_kit::test]
fn a_new_navigation_drops_the_forward_entries(cx: &mut TestAppContext) {
    let (dir, _data, workspace) = open(cx, Some("# A\n\nbody\n"));
    std::fs::write(dir.path().join("b.md"), "# B\n\nbody\n").unwrap();
    std::fs::write(dir.path().join("c.md"), "# C\n\nbody\n").unwrap();
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    workspace.update_in(cx, |w, window, cx| w.open_note(note("b.md"), window, cx));
    wait_until(cx, |cx| cx.update(|_, cx| editor_path(&workspace, cx) == "b.md"));
    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-[");
    wait_until(cx, |cx| cx.update(|_, cx| editor_path(&workspace, cx) == "a.md"));

    workspace.update_in(cx, |w, window, cx| w.open_note(note("c.md"), window, cx));
    wait_until(cx, |cx| cx.update(|_, cx| editor_path(&workspace, cx) == "c.md"));
    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-]");
    draw(cx);
    cx.update(|_, cx| assert_eq!(editor_path(&workspace, cx), "c.md", "前进条目已作废"));
    close_index(cx, &workspace);
}

// ---- 文档内查找（`ui_design.md` 5.8）----

/// ⌘F 弹出查找条并把焦点交给查询框，⌘⌥F 展开替换行，Esc 收起。
#[gpui_kit::test]
fn find_bar_opens_with_cmd_f_adds_replace_row_and_closes_with_escape(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# A\n\nbeta body\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    let editor = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone())
    };

    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-f");
    draw(cx);
    assert!(cx.debug_bounds("find-bar").is_some(), "⌘F 弹出查找条");
    assert!(cx.debug_bounds("find-replace").is_none(), "默认不带替换行");

    cx.simulate_keystrokes("beta");
    draw(cx);
    let e = editor(cx);
    cx.update(|_, cx| assert_eq!(e.read(cx).find_count(), 1, "敲进查询框的字直接参与匹配"));

    cx.simulate_keystrokes("cmd-alt-f");
    draw(cx);
    assert!(cx.debug_bounds("find-replace").is_some(), "⌘⌥F 展开替换行");

    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(cx.debug_bounds("find-bar").is_none(), "Esc 收起");
    close_index(cx, &workspace);
}

/// 「替换」「全部替换」按源码改文档；点进替换框就能敲替换文本。
#[gpui_kit::test]
fn find_bar_buttons_replace_one_and_all_matches(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("one two one\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);
    let source = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone();
            editor.read(cx).index_snapshot().1
        })
    };

    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-alt-f");
    draw(cx);
    assert!(cx.debug_bounds("find-replace").is_some(), "⌘⌥F 直接带替换行");

    cx.simulate_keystrokes("one");
    draw(cx);
    let input = cx.debug_bounds("find-replace-input").expect("替换输入框");
    cx.simulate_click(input.center(), Modifiers::default());
    draw(cx);
    cx.simulate_keystrokes("1");
    draw(cx);

    let one = cx.debug_bounds("find-replace-one").expect("替换按钮");
    cx.simulate_click(one.center(), Modifiers::default());
    draw(cx);
    assert_eq!(source(cx), "1 two one\n", "替换一条");

    let all = cx.debug_bounds("find-replace-all").expect("全部替换按钮");
    cx.simulate_click(all.center(), Modifiers::default());
    draw(cx);
    assert_eq!(source(cx), "1 two 1\n", "替换剩下的全部");
    close_index(cx, &workspace);
}

// ---- 标题跳转（`ui_design.md` 9 / 14）----

/// ⌘⇧O 打开标题跳转，↓ 选下一个，⏎ 定位并收起，Esc 直接收起。
#[gpui_kit::test]
fn heading_jump_opens_with_cmd_shift_o_moves_selection_and_closes(cx: &mut TestAppContext) {
    let (_dir, _data, workspace) = open(cx, Some("# A\n\nbody\n\n## B\n\nbody\n"));
    let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
    with_root(cx, &workspace);
    draw(cx);

    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-shift-o");
    draw(cx);
    assert!(cx.debug_bounds("heading-jump").is_some(), "⌘⇧O 打开标题跳转");

    cx.simulate_keystrokes("down");
    draw(cx);
    cx.simulate_keystrokes("enter");
    draw(cx);
    assert!(cx.debug_bounds("heading-jump").is_none(), "⏎ 确认后收起");
    cx.update(|_, cx| {
        let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone();
        assert_eq!(editor.read(cx).position_ordinal(), Some(2), "↓ 选中的第二个标题 B");
    });

    focus_editor(cx, &workspace);
    cx.simulate_keystrokes("cmd-shift-o");
    draw(cx);
    assert!(cx.debug_bounds("heading-jump").is_some());
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(cx.debug_bounds("heading-jump").is_none(), "Esc 收起");
    close_index(cx, &workspace);
}
