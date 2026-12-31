//! The balanced tree of the pieces of a large buffer.
//!
//! Each node holds one piece and the sums of the pieces below it, so a
//! position converts between a byte offset, a character, and a line in
//! logarithmic time. The tree is persistent: a change builds new nodes along
//! one path and shares each other node. A snapshot and an undo step are
//! therefore one pointer.
//!
//! The balance is the height rule of an AVL tree, kept by `join`.

use std::ops::Range;
use std::sync::Arc;

use super::piece::{Pages, Piece, Sums};
use super::residency::TextRead;

/// A tree of pieces, or no piece.
pub(super) type Tree = Option<Arc<Node>>;

#[derive(Debug)]
pub(super) struct Node {
    left: Tree,
    right: Tree,
    piece: Piece,
    height: u8,
    /// The sums of this piece and of both subtrees.
    sums: Sums,
}

pub(super) fn sums(tree: &Tree) -> Sums {
    tree.as_ref().map_or_else(Sums::default, |node| node.sums)
}

fn height(tree: &Tree) -> u8 {
    tree.as_ref().map_or(0, |node| node.height)
}

fn node(left: Tree, piece: Piece, right: Tree) -> Arc<Node> {
    Arc::new(Node {
        height: height(&left).max(height(&right)) + 1,
        sums: sums(&left) + piece.sums() + sums(&right),
        left,
        right,
        piece,
    })
}

fn rotate_left(top: &Node) -> Arc<Node> {
    let pivot = top
        .right
        .as_ref()
        .expect("a left rotation has a right child");
    node(
        Some(node(
            top.left.clone(),
            top.piece.clone(),
            pivot.left.clone(),
        )),
        pivot.piece.clone(),
        pivot.right.clone(),
    )
}

fn rotate_right(top: &Node) -> Arc<Node> {
    let pivot = top
        .left
        .as_ref()
        .expect("a right rotation has a left child");
    node(
        pivot.left.clone(),
        pivot.piece.clone(),
        Some(node(
            pivot.right.clone(),
            top.piece.clone(),
            top.right.clone(),
        )),
    )
}

/// Joins a taller left tree, one piece, and a right tree.
fn join_right(left: &Arc<Node>, piece: Piece, right: Tree) -> Arc<Node> {
    if height(&left.right) <= height(&right) + 1 {
        let low = node(left.right.clone(), piece, right);
        if low.height <= height(&left.left) + 1 {
            node(left.left.clone(), left.piece.clone(), Some(low))
        } else {
            let low = rotate_right(&low);
            rotate_left(&node(left.left.clone(), left.piece.clone(), Some(low)))
        }
    } else {
        let low = join_right(
            left.right
                .as_ref()
                .expect("the taller subtree holds a node"),
            piece,
            right,
        );
        let top = node(
            left.left.clone(),
            left.piece.clone(),
            Some(Arc::clone(&low)),
        );
        if low.height <= height(&left.left) + 1 {
            top
        } else {
            rotate_left(&top)
        }
    }
}

/// Joins a left tree, one piece, and a taller right tree.
fn join_left(left: Tree, piece: Piece, right: &Arc<Node>) -> Arc<Node> {
    if height(&right.left) <= height(&left) + 1 {
        let low = node(left, piece, right.left.clone());
        if low.height <= height(&right.right) + 1 {
            node(Some(low), right.piece.clone(), right.right.clone())
        } else {
            let low = rotate_left(&low);
            rotate_right(&node(Some(low), right.piece.clone(), right.right.clone()))
        }
    } else {
        let low = join_left(
            left,
            piece,
            right
                .left
                .as_ref()
                .expect("the taller subtree holds a node"),
        );
        let top = node(
            Some(Arc::clone(&low)),
            right.piece.clone(),
            right.right.clone(),
        );
        if low.height <= height(&right.right) + 1 {
            top
        } else {
            rotate_right(&top)
        }
    }
}

/// Returns the balanced tree of `left`, `piece`, and `right` in this order.
pub(super) fn join(left: Tree, piece: Piece, right: Tree) -> Tree {
    let (left_height, right_height) = (height(&left), height(&right));
    Some(if left_height > right_height + 1 {
        join_right(
            left.as_ref().expect("a tall tree holds a node"),
            piece,
            right,
        )
    } else if right_height > left_height + 1 {
        join_left(
            left,
            piece,
            right.as_ref().expect("a tall tree holds a node"),
        )
    } else {
        node(left, piece, right)
    })
}

/// Removes the last piece of a tree.
fn split_last(tree: &Arc<Node>) -> (Tree, Piece) {
    match &tree.right {
        None => (tree.left.clone(), tree.piece.clone()),
        Some(right) => {
            let (rest, last) = split_last(right);
            (join(tree.left.clone(), tree.piece.clone(), rest), last)
        }
    }
}

/// Returns the balanced tree of `left` and then `right`.
pub(super) fn concat(left: Tree, right: Tree) -> Tree {
    match &left {
        None => right,
        Some(tree) => {
            let (rest, last) = split_last(tree);
            join(rest, last, right)
        }
    }
}

/// Appends one piece. An empty piece changes nothing.
pub(super) fn push(tree: Tree, piece: Piece) -> Tree {
    if piece.sums().bytes == 0 {
        tree
    } else {
        join(tree, piece, None)
    }
}

/// Splits a tree in front of the character `chars`.
pub(super) fn split(tree: &Tree, pages: Pages<'_>, chars: u64) -> TextRead<(Tree, Tree)> {
    let Some(top) = tree else {
        return Ok((None, None));
    };
    let left_chars = sums(&top.left).chars;
    let piece_chars = top.piece.sums().chars;
    if chars < left_chars {
        let (first, second) = split(&top.left, pages, chars)?;
        Ok((first, join(second, top.piece.clone(), top.right.clone())))
    } else if chars == left_chars {
        Ok((
            top.left.clone(),
            join(None, top.piece.clone(), top.right.clone()),
        ))
    } else if chars < left_chars + piece_chars {
        let prefix = top.piece.prefix_at_char(pages, chars - left_chars)?;
        let (first, second) = top.piece.split(prefix);
        Ok((
            join(top.left.clone(), first, None),
            join(None, second, top.right.clone()),
        ))
    } else {
        let (first, second) = split(&top.right, pages, chars - left_chars - piece_chars)?;
        Ok((join(top.left.clone(), top.piece.clone(), first), second))
    }
}

/// Returns the sums of the first `chars` characters of the tree.
pub(super) fn prefix_at_char(tree: &Tree, pages: Pages<'_>, chars: u64) -> TextRead<Sums> {
    let Some(top) = tree else {
        return Ok(Sums::default());
    };
    let left = sums(&top.left);
    let piece = top.piece.sums();
    if chars < left.chars {
        prefix_at_char(&top.left, pages, chars)
    } else if chars <= left.chars + piece.chars {
        Ok(left + top.piece.prefix_at_char(pages, chars - left.chars)?)
    } else {
        let rest = chars - left.chars - piece.chars;
        Ok(left + piece + prefix_at_char(&top.right, pages, rest)?)
    }
}

/// Returns the sums of the first `bytes` bytes of the tree, or `None` when
/// that offset lies inside a character.
pub(super) fn prefix_at_byte(tree: &Tree, pages: Pages<'_>, bytes: u64) -> TextRead<Option<Sums>> {
    let Some(top) = tree else {
        return Ok(Some(Sums::default()));
    };
    let left = sums(&top.left);
    let piece = top.piece.sums();
    if bytes < left.bytes {
        prefix_at_byte(&top.left, pages, bytes)
    } else if bytes <= left.bytes + piece.bytes {
        let inner = top.piece.prefix_at_byte(pages, bytes - left.bytes)?;
        Ok(inner.map(|inner| left + inner))
    } else {
        let rest = bytes - left.bytes - piece.bytes;
        let inner = prefix_at_byte(&top.right, pages, rest)?;
        Ok(inner.map(|inner| left + piece + inner))
    }
}

/// Returns the sums of the tree up to the end of its line break `number`,
/// counted from one.
pub(super) fn prefix_at_break(tree: &Tree, pages: Pages<'_>, number: u64) -> TextRead<Sums> {
    let Some(top) = tree else {
        return Ok(Sums::default());
    };
    let left = sums(&top.left);
    let piece = top.piece.sums();
    if number <= left.breaks {
        prefix_at_break(&top.left, pages, number)
    } else if number <= left.breaks + piece.breaks {
        Ok(left + top.piece.prefix_at_break(pages, number - left.breaks)?)
    } else {
        let rest = number - left.breaks - piece.breaks;
        Ok(left + piece + prefix_at_break(&top.right, pages, rest)?)
    }
}

/// Appends the bytes of one byte range of the tree to `out`.
pub(super) fn read(
    tree: &Tree,
    pages: Pages<'_>,
    range: Range<u64>,
    out: &mut Vec<u8>,
) -> TextRead<()> {
    let Some(top) = tree else {
        return Ok(());
    };
    if range.start >= range.end {
        return Ok(());
    }
    let left = sums(&top.left).bytes;
    let piece_end = left + top.piece.sums().bytes;
    if range.start < left {
        read(&top.left, pages, range.start..range.end.min(left), out)?;
    }
    if range.start < piece_end && range.end > left {
        let from = range.start.max(left) - left;
        let to = range.end.min(piece_end) - left;
        top.piece.read(pages, from..to, out)?;
    }
    if range.end > piece_end {
        let from = range.start.max(piece_end) - piece_end;
        read(&top.right, pages, from..range.end - piece_end, out)?;
    }
    Ok(())
}

/// Calls `visit` with each piece in text order.
pub(super) fn for_each(tree: &Tree, visit: &mut impl FnMut(&Piece)) {
    if let Some(top) = tree {
        for_each(&top.left, visit);
        visit(&top.piece);
        for_each(&top.right, visit);
    }
}

#[cfg(test)]
#[path = "piece_tree_tests.rs"]
mod tests;
