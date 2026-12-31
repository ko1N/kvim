//! The child link of one split node.
//!
//! A deep tree of nested splits must not overflow the call stack when it drops,
//! clones, or compares. The link owns its node through an option, so its drop
//! can take every node out and free the tree with one loop. The clone and the
//! comparison of [`Node`] walk the tree with their own stacks for the same
//! reason.

use std::ops::{Deref, DerefMut};

use super::Node;

/// One child of one split node.
#[derive(Debug)]
pub(crate) struct Link<S>(Option<Box<Node<S>>>);

impl<S> Link<S> {
    /// Owns one node.
    pub(crate) fn new(node: Node<S>) -> Self {
        Self(Some(Box::new(node)))
    }
}

impl<S> Deref for Link<S> {
    type Target = Node<S>;

    fn deref(&self) -> &Node<S> {
        self.0
            .as_deref()
            .expect("a link holds its node until it drops")
    }
}

impl<S> DerefMut for Link<S> {
    fn deref_mut(&mut self) -> &mut Node<S> {
        self.0
            .as_deref_mut()
            .expect("a link holds its node until it drops")
    }
}

impl<S> Drop for Link<S> {
    fn drop(&mut self) {
        let Some(root) = self.0.take() else {
            return;
        };
        let mut pending = vec![root];
        while let Some(mut node) = pending.pop() {
            if let Node::Split { first, second, .. } = &mut *node {
                pending.extend(first.0.take());
                pending.extend(second.0.take());
            }
            // The links of this node are empty now, so its drop is one step.
        }
    }
}

impl<S: Clone> Clone for Node<S> {
    fn clone(&self) -> Self {
        // A post-order walk: the second visit of a split node joins the two
        // nodes that its children built.
        let mut work = vec![(self, false)];
        let mut built: Vec<Node<S>> = Vec::new();
        while let Some((node, joined)) = work.pop() {
            match node {
                Node::Leaf(leaf) => built.push(Node::Leaf(leaf.clone())),
                Node::Split {
                    id,
                    orientation,
                    first_weight,
                    first,
                    second,
                } => {
                    if joined {
                        let second_node = built.pop().expect("the second child was built");
                        let first_node = built.pop().expect("the first child was built");
                        built.push(Node::Split {
                            id: *id,
                            orientation: *orientation,
                            first_weight: *first_weight,
                            first: Link::new(first_node),
                            second: Link::new(second_node),
                        });
                    } else {
                        work.push((node, true));
                        work.push((second, false));
                        work.push((first, false));
                    }
                }
            }
        }
        built.pop().expect("the walk builds the root")
    }
}

impl<S: PartialEq> PartialEq for Node<S> {
    fn eq(&self, other: &Self) -> bool {
        let mut pending = vec![(self, other)];
        while let Some((left, right)) = pending.pop() {
            match (left, right) {
                (Node::Leaf(left), Node::Leaf(right)) => {
                    if left != right {
                        return false;
                    }
                }
                (
                    Node::Split {
                        id,
                        orientation,
                        first_weight,
                        first,
                        second,
                    },
                    Node::Split {
                        id: other_id,
                        orientation: other_orientation,
                        first_weight: other_weight,
                        first: other_first,
                        second: other_second,
                    },
                ) => {
                    if id != other_id
                        || orientation != other_orientation
                        || first_weight != other_weight
                    {
                        return false;
                    }
                    pending.push((second, other_second));
                    pending.push((first, other_first));
                }
                _ => return false,
            }
        }
        true
    }
}

impl<S: Eq> Eq for Node<S> {}
