use super::*;
use crate::browser::state_text::Filters;

#[derive(Clone, Default)]
struct Page {
    records: Vec<AxRecord>,
    facts: HashMap<String, NodeFacts>,
}

impl Page {
    fn new() -> Self {
        let mut page = Self::default();
        page.add(0, 1, "RootWebArea", "Sample hub");
        page
    }

    fn add(&mut self, depth: i64, reference: usize, role: &str, name: &str) {
        self.records.push(AxRecord {
            depth,
            role: role.into(),
            name: name.into(),
            value: None,
            reference: Some(format!("e{reference}")),
        });
    }

    fn state(&mut self, reference: usize, state: &str) {
        self.facts
            .entry(format!("e{reference}"))
            .or_default()
            .states
            .push(state.into());
    }

    fn field(&mut self, reference: usize, value: &str, credential: Option<bool>) {
        self.add(2, reference, "textbox", "Field");
        self.records.last_mut().unwrap().value = Some(value.into());
        self.facts
            .entry(format!("e{reference}"))
            .or_default()
            .credential = credential;
    }

    /// Enough unrelated text that the snapshot folds what comes after it.
    fn filler(&mut self, first: usize) {
        for line in 0..20 {
            self.add(
                2,
                first + line,
                "StaticText",
                &format!(
                    "Rule {}: this paragraph explains one of the options below",
                    letters(line)
                ),
            );
        }
    }

    fn outline(&self) -> Arc<Outline> {
        Outline::capture(&self.records, &self.facts, "loader", false)
    }

    fn snapshot(&self) -> String {
        self.render_input(|input| super::super::render(input).text)
    }

    fn render_input<T>(&self, run: impl FnOnce(&RenderInput<'_>) -> T) -> T {
        run(&RenderInput {
            records: &self.records,
            facts: &self.facts,
            page_url: "https://hub.example/settings",
            snapshot_id: "snap-1",
            zoom: None,
            filters: &Filters::default(),
            max_bytes: 5_000,
        })
    }

    /// The report of an action on `acted` that turned `before` into this page.
    fn report(&self, before: &Self, acted: usize, incomplete: bool) -> RenderedState {
        let read = Readback {
            before: Some(before.outline()),
            navigated: false,
            input_sent: true,
            acted: Some(format!("e{acted}")),
        };
        self.render_input(|input| {
            READBACK.sync_scope(read, || render(input, "loader", incomplete, false).0)
        })
    }
}

/// Two letters that differ for every line. Lines that differ only in digits
/// fold behind one example instead of ending the outline of their section.
fn letters(line: usize) -> String {
    [line / 26, line % 26]
        .map(|letter| char::from(b'a' + letter as u8))
        .iter()
        .collect()
}

fn refs_in(text: &str) -> BTreeSet<String> {
    text.split([' ', '\n'])
        .filter(|word| {
            word.strip_prefix('e')
                .is_some_and(|number| number.parse::<usize>().is_ok())
        })
        .map(str::to_owned)
        .collect()
}

/// A settings page long enough that the snapshot folds everything below its
/// first paragraphs. The button opens a list of 30 entries; choosing one
/// changes the counter and lets the form be saved.
fn settings(opened: bool, chosen: bool) -> Page {
    let mut page = Page::new();
    page.add(1, 10, "main", "Helper settings");
    page.add(2, 11, "heading", "Repository access");
    page.filler(100);
    for line in 0..60 {
        page.add(
            2,
            200 + line,
            "button",
            &format!("Permission {}: read only", letters(line)),
        );
    }
    page.add(2, 20, "button", "Select repositories");
    page.state(20, if opened { "expanded" } else { "collapsed" });
    if opened {
        page.add(2, 300, "listbox", "Repositories");
        for entry in 1..=30 {
            page.add(
                3,
                300 + entry,
                "option",
                &format!("sample-org/project-{entry}"),
            );
        }
    }
    page.add(
        2,
        21,
        "StaticText",
        if chosen {
            "Selected 2 repositories"
        } else {
            "Selected 1 repository"
        },
    );
    page.add(2, 22, "button", "Save");
    if chosen {
        page.state(305, "selected");
    } else {
        page.state(22, "disabled");
    }
    page
}

#[test]
fn a_change_inside_a_folded_section_is_reported_with_its_own_lines() {
    let closed = settings(false, false);
    let opened = settings(true, false);
    let chosen = settings(true, true);
    let snapshot = closed.snapshot();
    assert!(snapshot.contains("not shown; zoom e10"), "{snapshot}");
    assert!(!snapshot.contains("Select repositories"), "{snapshot}");

    let list = opened.report(&closed, 20, false);
    println!("opened:\n{}", list.text);
    let mut expected = String::from(
        "  e10 main Helper settings\n~   e20 button (expanded) Select repositories\n+   e300 listbox Repositories\n",
    );
    for entry in 1..=30 {
        expected.push_str(&format!(
            "+     e{} option sample-org/project-{entry}\n",
            300 + entry
        ));
    }
    assert_eq!(list.text, expected);
    assert_eq!((list.cut_lines, list.cut_bytes), (0, 0));

    let choice = chosen.report(&opened, 305, false);
    println!("chosen:\n{}", choice.text);
    assert_eq!(
        choice.text,
        "  e10 main Helper settings\n    e300 listbox Repositories\n~     e305 option (selected) sample-org/project-5\n~   e21 text Selected 2 repositories\n~   e22 button Save\n"
    );
}

/// Three sections whose texts all change: the one acted in, its neighbour
/// under the same main content, and a longer one elsewhere on the page.
fn three_sections(changed: bool, access_lines: usize) -> Page {
    let text = |line: usize| {
        format!(
            "{} reading {line} of a longer line of plain text",
            if changed { "Later" } else { "Earlier" }
        )
    };
    let mut page = Page::new();
    page.add(1, 10, "main", "Settings");
    page.add(2, 20, "region", "Plan");
    for line in 0..20 {
        page.add(3, 1000 + line, "StaticText", &text(line));
    }
    page.add(2, 40, "region", "Access");
    page.add(3, 41, "button", "Apply");
    for line in 0..access_lines {
        page.add(3, 2000 + line, "StaticText", &text(line));
    }
    if changed {
        page.add(3, 43, "menu", "Next steps");
        page.add(4, 44, "menuitem", "Invite someone");
    }
    page.add(3, 42, "button", "Save");
    if !changed {
        page.state(42, "disabled");
    }
    page.add(1, 60, "complementary", "Activity");
    for line in 0..100 {
        page.add(2, 3000 + line, "StaticText", &text(line));
    }
    page
}

#[test]
fn changes_near_the_acted_element_and_control_states_win_the_byte_limit() {
    let report = three_sections(true, 10).report(&three_sections(false, 10), 41, false);
    let text = &report.text;
    println!("{text}");
    let count = |range: std::ops::Range<usize>| {
        let refs = refs_in(text);
        range
            .filter(|number| refs.contains(&format!("e{number}")))
            .count()
    };
    assert_eq!(count(2000..2010), 10, "{text}");
    assert_eq!(count(1000..1020), 20, "{text}");
    let shown = count(3000..3100);
    assert!(shown > 0 && shown < 100, "{text}");
    assert_eq!(report.cut_lines, 100 - shown);
    // The section with a hidden part says so, and the notice names it.
    let fold = format!("~   … {} more changed lines, ", 100 - shown);
    assert!(
        text.lines()
            .any(|line| line.starts_with(&fold) && line.ends_with(" not shown; zoom e60")),
        "{text}"
    );
    assert!(
        text.ends_with(
            "… more changes not shown: the diff stops at 4 KB; zoom e60 for the largest part, snapshot to see the rest\n"
        ),
        "{text}"
    );
    assert!(text.len() + ResultLine::PageUnchanged.bytes() <= MAX_DIFF_BYTES);

    // With more changed text in the acted section than fits, the enabled
    // button and the new menu after that text are still reported.
    let report = three_sections(true, 100).report(&three_sections(false, 100), 41, false);
    let text = &report.text;
    for line in [
        "~   e42 button Save",
        "+   e43 menu Next steps",
        "+     e44 menuitem Invite someone",
    ] {
        assert!(text.lines().any(|shown| shown == line), "{line}\n{text}");
    }
    let refs = refs_in(text);
    assert!(refs.contains("e2000") && !refs.contains("e2099"), "{text}");
    assert!(!refs.contains("e1000") && !refs.contains("e3000"), "{text}");
    // The rest of the acted section is named there; the notice names the
    // section that hides the most.
    assert!(text.contains(" not shown; zoom e40\n"), "{text}");
    assert!(text.contains("4 KB; zoom e60 for"), "{text}");
    assert!(text.len() + ResultLine::PageUnchanged.bytes() <= MAX_DIFF_BYTES);
}

#[test]
fn an_action_on_an_element_that_went_away_reports_around_where_it_was() {
    let mut before = three_sections(false, 10);
    let mut after = three_sections(true, 10);
    let at = before
        .records
        .iter()
        .position(|record| record.reference.as_deref() == Some("e60"))
        .unwrap();
    before.records.insert(
        at + 1,
        AxRecord {
            depth: 2,
            role: "button".into(),
            name: "Dismiss".into(),
            value: None,
            reference: Some("e61".into()),
        },
    );
    after.facts.clear();
    let report = after.report(&before, 61, false);
    let refs = refs_in(&report.text);
    assert!(refs.contains("e3000"), "{}", report.text);
    assert!(!refs.contains("e1000"), "{}", report.text);
}

#[test]
fn the_kept_outline_holds_no_page_text() {
    let page = settings(true, false);
    let kept = format!("{:?}", page.outline());
    for text in ["Repository", "Permission", "sample-org", "Save"] {
        assert!(!kept.contains(text), "{kept}");
    }
    assert!(std::mem::size_of::<Mark>() <= 24);
}

#[test]
fn exactly_the_refs_in_the_report_stay_usable() {
    for (before, after, acted) in [
        (settings(false, false), settings(true, false), 20),
        (settings(true, false), settings(true, true), 305),
        (settings(true, true), settings(false, false), 305),
        (three_sections(false, 10), three_sections(true, 10), 41),
        (three_sections(false, 100), three_sections(true, 100), 41),
    ] {
        let report = after.report(&before, acted, false);
        assert!(report.printed_refs.contains("e10") || report.printed_refs.contains("e40"));
        assert_eq!(
            report.printed_refs,
            refs_in(&report.text),
            "{}",
            report.text
        );
    }
}

#[test]
fn folded_field_values_stay_masked_and_removed_lines_stay_unnamed() {
    let page = |password: &str, unread: &str, plain: &str, note: bool| {
        let mut page = Page::new();
        page.add(1, 10, "main", "Account");
        page.filler(100);
        page.field(30, password, Some(true));
        page.field(31, unread, None);
        page.field(32, plain, Some(false));
        if note {
            page.add(2, 33, "StaticText", "Earlier private note");
        }
        page
    };
    let before = page("first-secret", "first-unread", "first-plain", true);
    assert!(!before.snapshot().contains("Field"));

    let masked = page("second-secret", "second-unread", "first-plain", true);
    assert_eq!(masked.report(&before, 32, false).text, NO_CHANGE);

    let changed = page("second-secret", "second-unread", "second-plain", false);
    assert_eq!(
        changed.report(&before, 32, false).text,
        "  e10 main Account\n-   outline line removed\n~   e32 textbox Field, Value: second-plain\n"
    );
    // A read that stopped early cannot tell a removed line from an unread one.
    let removed = page("first-secret", "first-unread", "first-plain", false);
    assert_eq!(
        removed.report(&before, 32, true).text,
        "No change seen in the captured part of the page.\n"
    );
    assert_eq!(
        settings(false, false)
            .report(&settings(true, false), 20, false)
            .text,
        "  e10 main Helper settings\n-   31 outline lines removed\n~   e20 button (collapsed) Select repositories\n"
    );
}

#[test]
fn a_page_that_reads_the_same_reports_no_change() {
    let page = |wrapped: bool| {
        let mut page = Page::new();
        page.add(1, 10, "main", "Notes");
        page.filler(100);
        if wrapped {
            page.add(2, 50, "generic", "");
        }
        for button in [51, 52] {
            page.add(
                2 + i64::from(wrapped),
                button,
                "button",
                &format!("Note {button}"),
            );
        }
        page
    };
    assert_eq!(page(false).report(&page(false), 51, false).text, NO_CHANGE);
    // Nesting the same lines in one more layout wrapper changes nothing a
    // reader could see or use.
    assert_eq!(page(true).report(&page(false), 51, false).text, NO_CHANGE);
}

#[test]
fn a_page_that_navigated_gets_the_new_outline() {
    let page = settings(true, false);
    let read = Readback {
        before: Some(settings(false, false).outline()),
        navigated: true,
        input_sent: true,
        acted: Some("e20".into()),
    };
    let (rendered, _) = page.render_input(|input| {
        READBACK.sync_scope(read, || render(input, "next-loader", false, false))
    });
    assert!(rendered.text.starts_with(REPLACEMENT), "{}", rendered.text);
    assert!(
        rendered.text.contains("e10 main Helper settings · "),
        "{}",
        rendered.text
    );
}
