use super::*;
use std::cell::Cell;

const HWND: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FakeElement {
    native: Option<u32>,
    runtime_id: i32,
    control_type: i32,
}

const NATIVE: FakeElement = FakeElement {
    native: Some(HWND),
    runtime_id: 1,
    control_type: 50032,
};
const VIRTUAL: FakeElement = FakeElement {
    native: None,
    runtime_id: 2,
    control_type: 50004,
};
const OUTSIDE: FakeElement = FakeElement {
    runtime_id: 3,
    ..VIRTUAL
};

struct Provider {
    focus: Cell<FakeElement>,
    next_focus: FakeElement,
    descendant: FakeElement,
    binding_reads: Cell<usize>,
    native_binding_lost: bool,
}

impl Provider {
    fn new(focus: FakeElement, next_focus: FakeElement, descendant: FakeElement) -> Self {
        Self {
            focus: Cell::new(focus),
            next_focus,
            descendant,
            binding_reads: Cell::new(0),
            native_binding_lost: false,
        }
    }
}

impl FocusScope for Provider {
    type Ref = FakeElement;
    type Node = ElementKey;

    fn focused_element(&self) -> ReadResult<Option<Self::Ref>> {
        Ok(Some(self.focus.replace(self.next_focus)))
    }

    fn native_window(&self, element: &Self::Ref) -> ReadResult<Option<u32>> {
        Ok(element.native)
    }

    fn at_window(&self, hwnd: u32) -> ReadResult<Self::Ref> {
        assert_eq!(hwnd, HWND);
        Ok(NATIVE)
    }

    fn node(&self, element: &Self::Ref) -> ReadResult<Self::Node> {
        self.element_key(element)
    }

    fn key(node: &Self::Node) -> &ElementKey {
        node
    }

    fn element_key(&self, element: &Self::Ref) -> ReadResult<ElementKey> {
        Ok(ElementKey {
            pid: 12,
            generation: 1,
            hwnd: HWND,
            runtime_id: vec![element.runtime_id],
            fingerprint: Fingerprint {
                control_type: element.control_type,
                automation_id: String::new(),
                class_name: String::new(),
            },
        })
    }

    fn find(&self, key: &ElementKey) -> ReadResult<Self::Ref> {
        [NATIVE, self.descendant]
            .into_iter()
            .find(|element| self.node(element).as_ref().is_ok_and(|found| found == key))
            .ok_or(ReadError::Gone)
    }

    fn is_root(&self, element: &Self::Ref) -> ReadResult<bool> {
        Ok(element.runtime_id == NATIVE.runtime_id)
    }

    fn same(&self, left: &Self::Ref, right: &Self::Ref) -> ReadResult<bool> {
        Ok(left.runtime_id == right.runtime_id)
    }

    fn focused_binding(&self, hwnd: u32) -> ReadResult<()> {
        assert_eq!(hwnd, HWND);
        let reads = self.binding_reads.get();
        self.binding_reads.set(reads + 1);
        if self.native_binding_lost && reads != 0 {
            return Err(ReadError::Unreadable);
        }
        Ok(())
    }
}

#[test]
fn virtual_focus_accepts_a_current_scoped_descendant() {
    let provider = Provider::new(VIRTUAL, VIRTUAL, VIRTUAL);
    assert_eq!(focused_node(&provider, HWND), provider.node(&VIRTUAL));
}

#[test]
fn virtual_focus_outside_the_window_falls_back_to_native_focus() {
    let provider = Provider::new(OUTSIDE, OUTSIDE, VIRTUAL);
    assert_eq!(focused_node(&provider, HWND), provider.node(&NATIVE));
}

#[test]
fn virtual_focus_with_reused_runtime_id_falls_back_to_native_focus() {
    let changed = FakeElement {
        control_type: 50000,
        ..VIRTUAL
    };
    let provider = Provider::new(VIRTUAL, VIRTUAL, changed);
    assert_eq!(focused_node(&provider, HWND), provider.node(&NATIVE));
}

#[test]
fn virtual_focus_that_changes_under_the_same_hwnd_falls_back_to_native_focus() {
    let provider = Provider::new(VIRTUAL, OUTSIDE, VIRTUAL);
    assert_eq!(focused_node(&provider, HWND), provider.node(&NATIVE));
}

#[test]
fn virtual_focus_reports_no_element_when_the_native_binding_is_lost() {
    let provider = Provider {
        native_binding_lost: true,
        ..Provider::new(VIRTUAL, VIRTUAL, VIRTUAL)
    };
    assert_eq!(focused_node(&provider, HWND), Err(ReadError::Unreadable));
}

#[test]
fn windows_forest_counts_recoverable_subtree_failures_and_keeps_readable_siblings() {
    let (children, unreadable_children) = read_children(
        1,
        &mut 16,
        Ok(Some(2)),
        |child| Ok((*child < 4).then_some(child + 1)),
        |child, _, _| match child {
            3 => Err(ReadError::Gone),
            _ => Ok(RawElement::fixture(*child, "AXButton")),
        },
    )
    .unwrap();
    let parent = RawElement {
        children,
        unreadable_children,
        ..RawElement::fixture(1, "AXGroup")
    };
    let window = RawElement::fixture(0, "AXWindow").with_children(vec![parent]);
    let forest = super::super::collect_forest(0, [Ok(window), Err(ReadError::Unreadable)]).unwrap();
    assert_eq!(forest.unreadable_subtrees, 2);
    assert!(!forest.read_bound_reached);
    assert_eq!(forest.roots.len(), 1);
    let siblings: Vec<_> = forest.roots[0].children[0]
        .children
        .iter()
        .map(|child| child.handle.identity_hash())
        .collect();
    assert_eq!(siblings, [2, 4]);
}
