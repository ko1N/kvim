//! Tests that a deep tree of nested splits needs no call stack.

use super::*;
use crate::layout::compute_layout;

/// The nesting depth of the linear walks: drop, clone, compare, and search.
const DEPTH: u32 = 10_000;

/// The nesting depth of the layout, which measures every subtree once.
const LAYOUT_DEPTH: u32 = 10_000;

/// The nesting depth of the resize, which still reads the minimum extent of
/// each subtree at each level.
const RESIZE_DEPTH: u32 = 1_500;

/// The stack that each test thread gets. A recursion of this depth needs far
/// more than this.
const STACK_BYTES: usize = 192 * 1024;

/// Builds a chain of nested vertical splits with `depth` splits.
fn chain(depth: u32) -> Node<u32> {
    let mut node = Node::Leaf(Leaf {
        id: WindowId(0),
        surface: 0,
    });
    for index in 1..=depth {
        node = Node::Split {
            id: SplitId(index),
            orientation: Orientation::Vertical,
            first_weight: SPLIT_WEIGHT_TOTAL / 2,
            first: Link::new(node),
            second: Link::new(Node::Leaf(Leaf {
                id: WindowId(index),
                surface: index,
            })),
        };
    }
    node
}

/// Runs one check on a thread with a small stack.
fn on_small_stack(check: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(check)
        .expect("the thread starts")
        .join()
        .expect("the check needs no deep call stack");
}

#[test]
fn a_deep_tree_clones_compares_searches_and_drops_without_a_call_stack() {
    on_small_stack(|| {
        let tree = chain(DEPTH);
        let copy = tree.clone();
        assert!(tree == copy);
        assert_eq!(tree.window_count(), DEPTH as usize + 1);
        assert!(tree.contains(WindowId(0)));
        assert!(tree.contains(WindowId(DEPTH)));
        assert!(!tree.contains(WindowId(DEPTH + 1)));
        assert_eq!(tree.first_leaf_id(), WindowId(0));
        let mut ids = Vec::new();
        tree.collect_ids(&mut ids);
        assert_eq!(ids.len(), DEPTH as usize + 1);
        let mut path = Vec::new();
        assert!(tree.leaf_path(WindowId(0), &mut path));
        assert_eq!(path.len(), DEPTH as usize);
        assert_eq!(
            tree.split_path(SplitId(1)).map(|sides| sides.len()),
            Some(DEPTH as usize - 1)
        );
        drop(copy);
        drop(tree);
    });
}

#[test]
fn a_deep_tree_splits_and_closes_without_a_call_stack() {
    on_small_stack(|| {
        let mut tree = chain(DEPTH);
        let new_leaf = Leaf {
            id: WindowId(DEPTH + 1),
            surface: 9,
        };
        assert!(split_leaf(
            &mut tree,
            WindowId(0),
            SplitId(DEPTH + 1),
            Orientation::Horizontal,
            new_leaf,
            ChildSide::Second,
        ));
        assert_eq!(tree.window_count(), DEPTH as usize + 2);
        assert!(split_node_mut(&mut tree, SplitId(DEPTH + 1)).is_some());
        assert_eq!(
            close_leaf(&mut tree, WindowId(DEPTH + 1)),
            Some(WindowId(0))
        );
        assert_eq!(tree.window_count(), DEPTH as usize + 1);
    });
}

#[test]
fn a_deep_tree_lays_out_in_one_pass_without_a_call_stack() {
    on_small_stack(|| {
        let tree = chain(LAYOUT_DEPTH);
        let limits = WindowLimits::new(NonZeroU16::MIN, NonZeroU16::MIN);
        let area = Rect::new(0, 0, 40_000, 3);
        let layout = compute_layout(&tree, WindowId(0), None, None, area, limits);
        assert_eq!(layout.window_count(), LAYOUT_DEPTH as usize + 1);
        assert_eq!(layout.fit(), LayoutFit::Complete);
    });
}

#[test]
fn a_deep_tree_resizes_without_a_call_stack() {
    on_small_stack(|| {
        let mut tree = chain(RESIZE_DEPTH);
        // The extent of the whole tree moves one cell at its right end.
        let moved = move_edge(
            &mut tree,
            Orientation::Vertical,
            40_000,
            ChildSide::Second,
            1,
            1,
        );
        assert_eq!(moved, Some(40_001));
    });
}
