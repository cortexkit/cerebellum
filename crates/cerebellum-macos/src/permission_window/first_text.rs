//! Reading the first static text of a window, and no other text.

/// How many elements are looked at, and how deep. A permission window has
/// about ten; the bound is for a window that another program filled.
const MAX_ELEMENTS: usize = 64;
const MAX_DEPTH: usize = 8;

/// The accessibility tree of a window as far as this reading needs it.
pub(super) trait Elements {
    type Element;
    fn role(&self, element: &Self::Element) -> Option<String>;
    /// The text of a static text.
    fn text(&self, element: &Self::Element) -> Option<String>;
    fn children(&self, element: &Self::Element) -> Vec<Self::Element>;
    /// Whether the time for the whole reading is over.
    fn out_of_time(&self) -> bool;
}

/// The text of the first static text below `window`, from top to bottom.
/// macOS's sentence stands first in a permission window. The second static text
/// is the asking program's own explanation, in which it can write anything, so
/// the reading ends before it.
pub(super) fn first_static_text<T: Elements>(tree: &T, window: &T::Element) -> Option<String> {
    let mut left = MAX_ELEMENTS;
    let first = find(tree, window, 0, &mut left)?;
    tree.text(&first)
}

fn find<T: Elements>(
    tree: &T,
    parent: &T::Element,
    depth: usize,
    left: &mut usize,
) -> Option<T::Element> {
    if depth == MAX_DEPTH {
        return None;
    }
    for child in tree.children(parent) {
        *left = left.checked_sub(1)?;
        if tree.out_of_time() {
            return None;
        }
        if tree.role(&child).as_deref() == Some("AXStaticText") {
            return Some(child);
        }
        if let Some(found) = find(tree, &child, depth + 1, left) {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Clone)]
    struct Node {
        role: &'static str,
        text: &'static str,
        children: Vec<Node>,
    }

    fn node(role: &'static str, text: &'static str, children: &[Node]) -> Node {
        Node {
            role,
            text,
            children: children.to_vec(),
        }
    }

    #[derive(Default)]
    struct Tree {
        read: RefCell<Vec<&'static str>>,
        visited: RefCell<usize>,
        /// After how many elements the time is over.
        time: Option<usize>,
    }

    impl Elements for Tree {
        type Element = Node;
        fn role(&self, element: &Node) -> Option<String> {
            *self.visited.borrow_mut() += 1;
            Some(element.role.into())
        }
        fn text(&self, element: &Node) -> Option<String> {
            self.read.borrow_mut().push(element.text);
            Some(element.text.into())
        }
        fn children(&self, element: &Node) -> Vec<Node> {
            element.children.clone()
        }
        fn out_of_time(&self) -> bool {
            self.time.is_some_and(|time| *self.visited.borrow() >= time)
        }
    }

    #[test]
    fn only_the_first_static_text_is_ever_read() {
        let window = node(
            "AXWindow",
            "title",
            &[
                node("AXImage", "image", &[]),
                node(
                    "AXGroup",
                    "group",
                    &[
                        node("AXStaticText", "sentence", &[]),
                        node("AXStaticText", "explanation", &[]),
                    ],
                ),
                node("AXButton", "Allow", &[]),
            ],
        );
        let tree = Tree::default();
        assert_eq!(first_static_text(&tree, &window), Some("sentence".into()));
        assert_eq!(*tree.read.borrow(), ["sentence"]);
    }

    #[test]
    fn a_window_that_never_ends_is_given_up() {
        let many = node("AXWindow", "", &vec![node("AXGroup", "", &[]); 1000]);
        let tree = Tree::default();
        assert_eq!(first_static_text(&tree, &many), None);
        assert!(*tree.visited.borrow() <= MAX_ELEMENTS);
        let mut deep = node("AXStaticText", "deep", &[]);
        for _ in 0..20 {
            deep = node("AXGroup", "", &[deep]);
        }
        let tree = Tree::default();
        assert_eq!(first_static_text(&tree, &deep), None);
        assert!(tree.read.borrow().is_empty());
    }

    #[test]
    fn a_window_that_answers_slowly_is_given_up_when_the_time_is_over() {
        let mut children = vec![node("AXGroup", "", &[]); 5];
        children.push(node("AXStaticText", "sentence", &[]));
        let window = node("AXWindow", "", &children);
        for (time, read) in [(3, None), (6, Some("sentence".to_owned()))] {
            let tree = Tree {
                time: Some(time),
                ..Tree::default()
            };
            assert_eq!(first_static_text(&tree, &window), read);
            assert!(*tree.visited.borrow() <= time);
        }
    }
}
