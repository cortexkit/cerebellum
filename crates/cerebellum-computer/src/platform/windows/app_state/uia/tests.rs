use super::*;
use std::cell::{Cell, RefCell};

const HWND: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FakeElement {
    native: Option<u32>,
    runtime_id: i32,
    control_type: i32,
    class_name: &'static str,
}

const NATIVE: FakeElement = FakeElement {
    native: Some(HWND),
    runtime_id: 1,
    control_type: 50032,
    class_name: "",
};
const VIRTUAL: FakeElement = FakeElement {
    native: None,
    runtime_id: 2,
    control_type: 50004,
    class_name: "",
};
const OUTSIDE: FakeElement = FakeElement {
    runtime_id: 3,
    ..VIRTUAL
};

struct MutationFixture {
    confirm_result: ReadResult<()>,
    proof: ReadResult<()>,
    lock: Option<bool>,
    steps: RefCell<Vec<&'static str>>,
}

impl MutationFixture {
    fn confirm(&self, found: &FakeElement) -> ReadResult<()> {
        assert_eq!(found.runtime_id, VIRTUAL.runtime_id);
        self.steps.borrow_mut().push("confirm target");
        self.confirm_result
    }

    fn prove(&self) -> ReadResult<()> {
        self.steps.borrow_mut().push("prove program");
        self.proof
    }

    fn read_lock(&self) -> Option<bool> {
        self.steps.borrow_mut().push("read lock");
        self.lock
    }

    fn press(&self, before: impl FnOnce(&FakeElement) -> ReadResult<()>) -> ReadResult<()> {
        before(&VIRTUAL)?;
        self.steps.borrow_mut().push("post");
        Ok(())
    }

    fn set_value(
        &self,
        before: impl FnOnce(&FakeElement, bool) -> ReadResult<()>,
    ) -> ReadResult<()> {
        before(&VIRTUAL, false)?;
        self.steps.borrow_mut().push("post");
        Ok(())
    }
}

fn check_mutation_dispatch(dispatch: impl Fn(&MutationFixture) -> ReadResult<()>) {
    let refused = ["confirm target", "prove program", "read lock"];
    let posted = ["confirm target", "prove program", "read lock", "post"];
    for (confirm_result, proof, lock, expected, steps) in [
        (Ok(()), Ok(()), Some(false), Ok(()), posted.as_slice()),
        (Ok(()), Ok(()), Some(true), Err(ReadError::Locked), &refused),
        (
            Ok(()),
            Ok(()),
            None,
            Err(ReadError::NotInspectable),
            &refused,
        ),
        // The program that runs is no longer proven to be the approved one.
        (
            Ok(()),
            Err(ReadError::NotInspectable),
            Some(false),
            Err(ReadError::NotInspectable),
            &["confirm target", "prove program"],
        ),
        (
            Err(ReadError::Unreadable),
            Ok(()),
            Some(false),
            Err(ReadError::Unreadable),
            &["confirm target"],
        ),
    ] {
        let fixture = MutationFixture {
            confirm_result,
            proof,
            lock,
            steps: RefCell::default(),
        };
        let result = dispatch(&fixture);
        assert_eq!(fixture.steps.into_inner(), steps, "lock reading: {lock:?}");
        assert_eq!(result, expected, "lock reading: {lock:?}");
    }
}

#[test]
fn mutation_dispatch_press_requires_a_proven_program_and_fresh_unlocked_console() {
    check_mutation_dispatch(|fixture| {
        fixture.press(before_mutation(
            |found| fixture.confirm(found),
            || fixture.prove(),
            || fixture.read_lock(),
        ))
    });
}

#[test]
fn mutation_dispatch_set_value_requires_a_proven_program_and_fresh_unlocked_console() {
    check_mutation_dispatch(|fixture| {
        fixture.set_value(before_set_value(
            |found| fixture.confirm(found),
            || fixture.prove(),
            || fixture.read_lock(),
        ))
    });
}

struct Provider {
    focus: Cell<Option<FakeElement>>,
    next_focus: Option<FakeElement>,
    descendant: FakeElement,
    takes_text: bool,
    binding_reads: Cell<usize>,
    binding_lost_at: Option<usize>,
    /// The element whose place in the window can't be proven, and why.
    lookup: Option<(i32, ReadError)>,
}

impl Provider {
    fn new(
        focus: impl Into<Option<FakeElement>>,
        next_focus: impl Into<Option<FakeElement>>,
        descendant: FakeElement,
    ) -> Self {
        Self {
            focus: Cell::new(focus.into()),
            next_focus: next_focus.into(),
            descendant,
            takes_text: false,
            binding_reads: Cell::new(0),
            binding_lost_at: None,
            lookup: None,
        }
    }
}

impl FocusScope for Provider {
    type Ref = FakeElement;
    type Node = ElementKey;

    fn focused_element(&self) -> ReadResult<Option<Self::Ref>> {
        Ok(self.focus.replace(self.next_focus))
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
                class_name: element.class_name.into(),
            },
        })
    }

    fn under_root(&self, element: &Self::Ref) -> ReadResult<()> {
        if let Some((_, error)) = self
            .lookup
            .filter(|(runtime_id, _)| element.runtime_id == *runtime_id)
        {
            return Err(error);
        }
        let key = self.element_key(element)?;
        [NATIVE, self.descendant]
            .iter()
            .any(|inside| self.element_key(inside).is_ok_and(|inside| inside == key))
            .then_some(())
            .ok_or(ReadError::Gone)
    }

    fn is_root(&self, element: &Self::Ref) -> ReadResult<bool> {
        Ok(element.runtime_id == NATIVE.runtime_id)
    }

    fn same(&self, left: &Self::Ref, right: &Self::Ref) -> ReadResult<bool> {
        Ok(left.runtime_id == right.runtime_id)
    }

    fn content_window(&self) -> u32 {
        HWND
    }

    fn takes_text(&self, _: &Self::Ref) -> ReadResult<bool> {
        Ok(self.takes_text)
    }

    fn focused_binding(&self, hwnd: u32) -> ReadResult<()> {
        assert_eq!(hwnd, HWND);
        let reads = self.binding_reads.get();
        self.binding_reads.set(reads + 1);
        if self.binding_lost_at.is_some_and(|lost_at| reads >= lost_at) {
            return Err(ReadError::Unreadable);
        }
        Ok(())
    }
}

#[test]
fn virtual_focus_accepts_a_current_scoped_descendant() {
    let provider = Provider::new(VIRTUAL, VIRTUAL, VIRTUAL);
    assert_eq!(focus_or_window(&provider, HWND), provider.node(&VIRTUAL));
    let provider = Provider::new(VIRTUAL, VIRTUAL, VIRTUAL);
    assert_eq!(input_node(&provider, HWND), provider.node(&VIRTUAL));
    let provider = Provider::new(NATIVE, NATIVE, VIRTUAL);
    assert_eq!(input_node(&provider, HWND), provider.node(&NATIVE));
}

fn input_node(provider: &Provider, hwnd: u32) -> ReadResult<ElementKey> {
    let (element, node) = focus_for_input(provider, hwnd)?;
    assert_eq!(provider.node(&element).as_ref(), Ok(&node));
    Ok(node)
}

/// Elements are numbers here, and the parent of each is the next smaller one.
#[test]
fn an_element_is_in_the_window_when_its_parents_lead_to_the_root() {
    let climb = |from: usize, foreign: Option<usize>, top: usize| {
        reaches_root(
            &from,
            |element| Ok(*element == 1),
            |element| {
                (foreign != Some(*element))
                    .then_some(())
                    .ok_or(ReadError::NotInspectable)
            },
            |element| Ok((*element > top).then(|| element - 1)),
        )
    };
    for from in [1, 2, 12, 1 + MAX_ANCESTORS] {
        assert_eq!(climb(from, None, 1), Ok(()), "{from}");
    }
    // The element itself, one above it, and the root can belong to another app.
    for foreign in [12, 5, 1] {
        assert_eq!(climb(12, Some(foreign), 1), Err(ReadError::NotInspectable));
    }
    assert_eq!(climb(12, None, 3), Err(ReadError::Unreadable));
    assert_eq!(climb(2 + MAX_ANCESTORS, None, 1), Err(ReadError::Bound));
}

/// A focus that can't be proven: the window stands in for it when the app is
/// shown, and input gets nothing at all.
fn assert_only_shown_as_the_window(provider: impl Fn() -> Provider) {
    assert_eq!(focus_or_window(&provider(), HWND), provider().node(&NATIVE));
    assert_eq!(input_node(&provider(), HWND), Err(ReadError::Unreadable));
}

#[test]
fn virtual_focus_outside_the_window_falls_back_only_for_display() {
    assert_only_shown_as_the_window(|| Provider::new(OUTSIDE, OUTSIDE, VIRTUAL));
}

#[test]
fn virtual_focus_with_reused_runtime_id_falls_back_only_for_display() {
    let changed = FakeElement {
        control_type: 50000,
        ..VIRTUAL
    };
    assert_only_shown_as_the_window(|| Provider::new(VIRTUAL, VIRTUAL, changed));
}

#[test]
fn virtual_focus_that_changes_under_the_same_hwnd_falls_back_only_for_display() {
    assert_only_shown_as_the_window(|| Provider::new(VIRTUAL, OUTSIDE, VIRTUAL));
}

#[test]
fn windows_input_gets_no_window_in_place_of_a_missing_or_foreign_focus() {
    let other = FakeElement {
        native: Some(HWND + 1),
        ..NATIVE
    };
    for focus in [None, Some(other)] {
        assert_only_shown_as_the_window(|| Provider::new(focus, focus, VIRTUAL));
    }
}

#[test]
fn windows_input_to_a_field_nested_too_deeply_is_unreadable_not_a_long_text() {
    assert_only_shown_as_the_window(|| Provider {
        lookup: Some((VIRTUAL.runtime_id, ReadError::Bound)),
        ..Provider::new(VIRTUAL, VIRTUAL, VIRTUAL)
    });
    // The same limit holds for a field with its own window.
    let native = Provider {
        lookup: Some((NATIVE.runtime_id, ReadError::Bound)),
        ..Provider::new(NATIVE, NATIVE, VIRTUAL)
    };
    assert_eq!(input_node(&native, HWND), Err(ReadError::Unreadable));
    // An error that ends every read is still reported as itself.
    let late = Provider {
        lookup: Some((VIRTUAL.runtime_id, ReadError::Deadline)),
        ..Provider::new(VIRTUAL, VIRTUAL, VIRTUAL)
    };
    assert_eq!(input_node(&late, HWND), Err(ReadError::Deadline));
}

#[test]
fn virtual_focus_reports_no_element_when_the_native_binding_is_lost() {
    for read in [focus_or_window::<Provider>, input_node] {
        let provider = Provider {
            binding_lost_at: Some(1),
            ..Provider::new(VIRTUAL, VIRTUAL, VIRTUAL)
        };
        assert_eq!(read(&provider, HWND), Err(ReadError::Unreadable));
    }
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
fn assert_focus_trace(
    provider: Provider,
    selected: ReadResult<FakeElement>,
    expected: &[(&str, &str)],
) {
    let trace = cerebellum_windows::desk_trace::Trace::default();
    assert_eq!(
        trace.observe("computer.read_state", || focus_or_window(&provider, HWND)),
        selected.and_then(|element| provider.node(&element))
    );
    let (omitted, events) = trace.drain();
    assert_eq!(omitted, 0);
    let lines: Vec<_> = events.iter().map(ToString::to_string).collect();
    let mut remaining = lines.iter();
    for (step, detail) in expected {
        assert!(
            remaining.any(|line| line
                .starts_with(&format!("trace computer.read_state#0: uia.focus.{step} "))
                && line.ends_with(&format!(": {detail}"))),
            "missing or out of order: {step}: {detail}; trace: {lines:?}"
        );
    }
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
#[test]
fn virtual_focus_trace_records_acceptance_and_each_scope_check() {
    assert_focus_trace(
        Provider::new(VIRTUAL, VIRTUAL, VIRTUAL),
        Ok(VIRTUAL),
        &[
            (
                "binding",
                "phase=initial hwndFocus=10 in_scope=true result=Ok(())",
            ),
            ("candidate", "virtual_candidate=true"),
            ("virtual.runtime_id", "runtime_id=[2]"),
            ("virtual.under_root", "ok"),
            ("virtual.not_root", "ok"),
            ("virtual.node", "ok"),
            ("virtual.current_focus", "ok"),
            ("virtual.same_node_key", "ok"),
            ("virtual.current_has_no_hwnd", "ok"),
            ("virtual.same_current_element", "ok"),
            ("virtual.same_current_key", "ok"),
            (
                "binding",
                "phase=virtual_recheck hwndFocus=10 in_scope=true result=Ok(())",
            ),
            ("route", "fallback=false reason=virtual_accepted"),
        ],
    );
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
#[test]
fn virtual_focus_trace_names_lookup_and_scope_refusals_before_fallback() {
    let apparent_virtual_root = FakeElement {
        native: None,
        ..NATIVE
    };
    for (provider, id, refused, error) in [
        (
            Provider::new(OUTSIDE, OUTSIDE, VIRTUAL),
            "runtime_id=[3]",
            "virtual.under_root",
            "Gone",
        ),
        (
            Provider::new(apparent_virtual_root, apparent_virtual_root, VIRTUAL),
            "runtime_id=[1]",
            "virtual.not_root",
            "Unreadable",
        ),
        (
            Provider::new(VIRTUAL, OUTSIDE, VIRTUAL),
            "runtime_id=[2]",
            "virtual.same_current_element",
            "Unreadable",
        ),
        (
            Provider::new(VIRTUAL, None, VIRTUAL),
            "runtime_id=[2]",
            "virtual.current_focus",
            "Gone",
        ),
    ] {
        assert_focus_trace(
            provider,
            Ok(NATIVE),
            &[
                ("virtual.runtime_id", id),
                (refused, error),
                (
                    "route",
                    &format!("fallback=true reason=virtual_refused error={error}"),
                ),
                ("native.under_root", "ok"),
                (
                    "binding",
                    "phase=native_recheck hwndFocus=10 in_scope=true result=Ok(())",
                ),
            ],
        );
    }
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
#[test]
fn virtual_focus_trace_distinguishes_native_routes_and_lost_bindings() {
    let other = FakeElement {
        native: Some(HWND + 1),
        ..NATIVE
    };
    for (provider, detail) in [
        (
            Provider::new(NATIVE, NATIVE, VIRTUAL),
            "virtual_candidate=false fallback=false reason=native_focused_element",
        ),
        (
            Provider::new(other, other, VIRTUAL),
            "virtual_candidate=false fallback=true reason=other_native_hwnd",
        ),
        (
            Provider::new(None, None, VIRTUAL),
            "virtual_candidate=false fallback=true reason=no_focused_element",
        ),
    ] {
        assert_focus_trace(provider, Ok(NATIVE), &[("route", detail)]);
    }
    for (lost_at, expected) in [
        (
            0,
            &[(
                "binding",
                "phase=initial hwndFocus=10 in_scope=false result=Err(Unreadable)",
            )][..],
        ),
        (
            1,
            &[
                (
                    "binding",
                    "phase=virtual_recheck hwndFocus=10 in_scope=false result=Err(Unreadable)",
                ),
                (
                    "route",
                    "fallback=true reason=virtual_refused error=Unreadable",
                ),
                (
                    "binding",
                    "phase=native_recheck hwndFocus=10 in_scope=false result=Err(Unreadable)",
                ),
            ][..],
        ),
    ] {
        let provider = Provider {
            binding_lost_at: Some(lost_at),
            ..Provider::new(VIRTUAL, VIRTUAL, VIRTUAL)
        };
        assert_focus_trace(provider, Err(ReadError::Unreadable), expected);
    }
}

#[test]
fn windows_forest_counts_recoverable_subtree_failures_and_keeps_readable_siblings() {
    let (children, unreadable_children) = read_children(
        1,
        &mut TreeBudget::new(ReadBounds {
            max_elements: 16,
            ..ReadBounds::default()
        }),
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
    let forest =
        super::super::collect_forest(0, 16, [Ok(window), Err(ReadError::Unreadable)]).unwrap();
    assert_eq!(forest.unreadable_subtrees, 2);
    assert!(!forest.limits_hit.any());
    assert_eq!(forest.roots.len(), 1);
    let siblings: Vec<_> = forest.roots[0].children[0]
        .children
        .iter()
        .map(|child| child.handle.identity_hash())
        .collect();
    assert_eq!(siblings, [2, 4]);
}

#[test]
fn windows_tree_reports_the_element_and_effective_depth_limits() {
    let mut budget = TreeBudget::new(ReadBounds {
        max_elements: 16,
        max_depth: usize::MAX,
        ..ReadBounds::default()
    });
    budget.remaining = 0;
    let _ = read_children(
        0,
        &mut budget,
        Ok(Some(())),
        |_| unreachable!(),
        |_, _, _| unreachable!(),
    )
    .unwrap();
    assert_eq!(
        budget.limits_hit,
        ReadLimitsHit {
            elements: Some(16),
            depth: Some(MAX_PATH - 1),
            ..Default::default()
        }
    );
}

#[test]
fn windows_forest_reports_a_deadline_if_readable_windows_were_returned() {
    use super::super::collect_forest;

    let forest = collect_forest(
        0,
        16,
        [
            Ok(RawElement::fixture(0, "AXWindow")),
            Err(ReadError::Deadline),
        ],
    )
    .unwrap();
    assert_eq!(forest.roots.len(), 1);
    assert_eq!(
        forest.limits_hit,
        ReadLimitsHit {
            time: true,
            ..Default::default()
        }
    );
    assert_eq!(
        collect_forest(0, 16, [Err(ReadError::Deadline)]).unwrap_err(),
        ReadError::Deadline
    );
}

#[test]
fn windows_visibility_uses_only_the_existing_menu_queries() {
    let mut queries = 0;
    for (role, reported, expected) in [
        ("AXMenu", true, (false, true)),
        ("AXMenuBar", false, (true, false)),
        ("AXButton", true, (false, false)),
    ] {
        assert_eq!(
            menu_visibility(role, || {
                queries += 1;
                Ok(reported)
            })
            .unwrap(),
            expected
        );
    }
    assert_eq!(queries, 2);
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
#[test]
fn virtual_focus_trace_distinguishes_unreadable_children_from_the_tree_budget() {
    let trace = cerebellum_windows::desk_trace::Trace::default();
    trace.observe("computer.read_state", || {
        for (depth, first, child) in [
            (1, Err(ReadError::Unreadable), ReadError::Gone),
            (1, Ok(Some(2)), ReadError::Gone),
            (0, Ok(Some(2)), ReadError::Gone),
        ] {
            let mut budget = TreeBudget::new(ReadBounds {
                max_elements: 16,
                ..ReadBounds::default()
            });
            let (children, lost) = read_children(
                depth,
                &mut budget,
                first,
                |_| Ok(None),
                |_, _, _| Err(child),
            )
            .unwrap();
            assert!(children.is_empty());
            assert_eq!(lost, 1);
        }
    });
    let (_, events) = trace.drain();
    assert_eq!(events.len(), 3);
    for (event, expected) in events.iter().zip([
        "phase=child_navigation error=Unreadable",
        "phase=child_read error=Gone",
        "phase=budget depth=0 remaining_elements=16",
    ]) {
        let line = event.to_string();
        assert!(
            line.contains(": uia.tree.unreadable ") && line.ends_with(expected),
            "{line}"
        );
    }
}

/// Look for `wanted` in this tree, where `refused` can't be read:
///
/// ```text
/// 0 ─┬─ 1 ─── 2
///    └─ 3 ─── 4
/// ```
fn search_beside(
    refused: u32,
    error: ReadError,
    wanted: u32,
    budget: usize,
) -> (ReadResult<u32>, Vec<u32>) {
    let read = RefCell::new(Vec::new());
    let mut budget = budget;
    let found = Search {
        wanted: |element: &u32| {
            read.borrow_mut().push(*element);
            if *element == refused {
                return Err(error);
            }
            Ok(*element == wanted)
        },
        child: |element: &u32| {
            Ok(match element {
                0 => Some(1),
                1 => Some(2),
                3 => Some(4),
                _ => None,
            })
        },
        sibling: |element: &u32| Ok((*element == 1).then_some(3)),
        skipped: None,
    }
    .run(0, &mut budget);
    (found, read.into_inner())
}

#[test]
fn windows_element_search_goes_on_beside_a_subtree_of_another_process() {
    let unreadable = ReadError::Unreadable;
    let (found, read) = search_beside(1, unreadable, 4, 16);
    assert_eq!(found, Ok(4));
    assert_eq!(read, [0, 1, 3, 4], "nothing below the refused element");

    let (hidden, _) = search_beside(1, unreadable, 2, 16);
    assert_eq!(
        hidden,
        Err(unreadable),
        "an element that may be in the part left out isn't gone"
    );
    let (absent, _) = search_beside(9, unreadable, 7, 16);
    assert_eq!(absent, Err(ReadError::Gone));
}

#[test]
fn windows_element_search_ends_at_the_errors_that_end_every_read() {
    for error in [
        ReadError::Deadline,
        ReadError::Replaced,
        ReadError::Permission,
        ReadError::Bound,
    ] {
        let (found, read) = search_beside(1, error, 4, 16);
        assert_eq!(found, Err(error));
        assert_eq!(read, [0, 1]);
    }
    let (found, _) = search_beside(1, ReadError::Unreadable, 4, 3);
    assert_eq!(found, Err(ReadError::Bound));
}

/// Most reads of one element are about the field that has the focus. It is
/// found without a search, but only if it is that element and in the window.
#[test]
fn the_field_with_the_focus_is_found_without_a_search() {
    let field = Provider::new(None, None, VIRTUAL)
        .element_key(&VIRTUAL)
        .unwrap();
    let found = |provider: Provider| focused_with_key(&provider, &field).is_some();
    assert!(found(Provider::new(VIRTUAL, None, VIRTUAL)));
    assert!(!found(Provider::new(None, None, VIRTUAL)));
    assert!(!found(Provider::new(NATIVE, None, VIRTUAL)));
    // The same field, but no longer in this window.
    assert!(!found(Provider::new(VIRTUAL, None, OUTSIDE)));
}

#[test]
fn a_window_that_says_nothing_of_its_fields_is_no_field() {
    let mut provider = Provider::new(NATIVE, None, VIRTUAL);
    // The bound window, and the window inside it that a Store app draws in.
    let content = FakeElement {
        runtime_id: 9,
        ..NATIVE
    };
    // The window inside a Tk program's window, in which it draws its fields.
    let drawn = FakeElement {
        native: Some(HWND + 1),
        runtime_id: 9,
        control_type: 50033,
        class_name: "TkChild",
    };
    // A native field has a window of its own, and any other field has none.
    let field = FakeElement {
        native: Some(HWND + 1),
        runtime_id: 9,
        ..VIRTUAL
    };
    let editor = FakeElement {
        class_name: "Scintilla",
        ..drawn
    };
    for (takes_text, bare) in [(false, true), (true, false)] {
        provider.takes_text = takes_text;
        for window in [NATIVE, content, drawn] {
            assert_eq!(is_bare_window(&provider, &window), Ok(bare));
        }
        for field in [VIRTUAL, field, editor] {
            assert_eq!(is_bare_window(&provider, &field), Ok(false));
        }
    }
}
