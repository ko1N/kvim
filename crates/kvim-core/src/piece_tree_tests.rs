use std::collections::BTreeSet;

use super::*;
use crate::page_lines::LineTables;
use crate::{MemoryPages, PageIndex};

fn pointers(tree: &Tree, found: &mut BTreeSet<usize>) {
    if let Some(top) = tree {
        found.insert(Arc::as_ptr(top) as usize);
        pointers(&top.left, found);
        pointers(&top.right, found);
    }
}

fn assert_balanced(tree: &Tree) {
    if let Some(top) = tree {
        let (left, right) = (height(&top.left), height(&top.right));
        assert!(left.abs_diff(right) <= 1, "a node is out of balance");
        assert_eq!(top.height, left.max(right) + 1);
        assert_eq!(
            top.sums,
            sums(&top.left) + top.piece.sums() + sums(&top.right)
        );
        assert_balanced(&top.left);
        assert_balanced(&top.right);
    }
}

fn tree_of(count: usize) -> Tree {
    (0..count).fold(None, |tree, number| {
        let piece = Piece::added(&format!("{number}\n")).remove(0);
        push(tree, piece)
    })
}

#[test]
fn appended_pieces_keep_the_tree_balanced() {
    let tree = tree_of(1000);
    assert_balanced(&tree);
    // An AVL tree of 1,000 nodes is 14 levels high at most.
    assert!(height(&tree) <= 14);
    assert_eq!(sums(&tree).breaks, 1000);
}

#[test]
fn a_split_and_a_join_share_each_unchanged_node() {
    let (index, source) = (PageIndex::new(), MemoryPages::new(b""));
    let pages = Pages {
        index: &index,
        source: &source,
        lines: &LineTables::default(),
    };
    let tree = tree_of(1000);
    let mut before = BTreeSet::new();
    pointers(&tree, &mut before);

    let middle = sums(&tree).chars / 2 + 1;
    let (head, tail) = split(&tree, pages, middle).unwrap();
    assert_balanced(&head);
    assert_balanced(&tail);
    let inserted = push(head, Piece::added("new\n").remove(0));
    let edited = concat(inserted, tail);
    assert_balanced(&edited);
    assert_eq!(sums(&edited).chars, sums(&tree).chars + 4);

    let mut after = BTreeSet::new();
    pointers(&edited, &mut after);
    let fresh = after.difference(&before).count();
    // The edit rebuilds the nodes along a few paths of at most 14 levels.
    assert!(fresh <= 5 * 14, "{fresh} nodes are new");
    assert!(after.len() >= 1000);

    // The old tree still reads the old text.
    let mut old = Vec::new();
    read(&tree, pages, 0..sums(&tree).bytes, &mut old).unwrap();
    assert!(old.starts_with(b"0\n1\n2\n") && !old.windows(4).any(|part| part == b"new\n"));
}

#[test]
fn a_split_at_each_position_keeps_both_halves() {
    let (index, source) = (PageIndex::new(), MemoryPages::new(b""));
    let pages = Pages {
        index: &index,
        source: &source,
        lines: &LineTables::default(),
    };
    let tree = tree_of(40);
    let total = sums(&tree);
    for chars in 0..=total.chars {
        let (head, tail) = split(&tree, pages, chars).unwrap();
        assert_balanced(&head);
        assert_balanced(&tail);
        assert_eq!(sums(&head).chars, chars);
        assert_eq!(sums(&head) + sums(&tail), total);
        assert_eq!(prefix_at_char(&tree, pages, chars).unwrap(), sums(&head));
    }
}
