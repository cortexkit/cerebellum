//! What the two scripts about the person's Actions answered. There are only
//! numbers and Adobe's own words in it, never a name of the person's.

/// The answer of `count-actions.js`.
#[derive(Debug, PartialEq)]
pub struct Counted {
    pub sets: i64,
    pub actions: i64,
    pub steps: i64,
    pub steps_off: i64,
    pub steps_with_dialog: i64,
    /// Steps that don't say whether they are switched on.
    pub on_unread: i64,
    /// Steps that don't say whether they stop for a dialog.
    pub dialog_unread: i64,
    /// Actions and steps that couldn't be read at all.
    pub unread: i64,
    pub longest_name: i64,
    /// Two Actions have the same set and name.
    pub same_name_twice: bool,
    pub milliseconds: i64,
    /// Adobe's words for the properties of a step.
    pub properties: Vec<String>,
}

impl Counted {
    pub fn read(answer: &str) -> Option<Self> {
        let (numbers, properties) = answer.split_once('\n')?;
        let [sets, actions, steps, steps_off, steps_with_dialog, on_unread, dialog_unread, unread, longest_name, twice, milliseconds] =
            read_numbers(numbers)?;
        // Anything but a plain word isn't one of Adobe's, so it isn't kept.
        let is_word = |word: &&str| word.chars().all(|letter| letter.is_ascii_alphanumeric());
        Some(Self {
            sets,
            actions,
            steps,
            steps_off,
            steps_with_dialog,
            on_unread,
            dialog_unread,
            unread,
            longest_name,
            same_name_twice: twice != 0,
            milliseconds,
            properties: properties
                .split_whitespace()
                .filter(is_word)
                .take(40)
                .map(str::to_owned)
                .collect(),
        })
    }
}

/// What `find-actions.js` found out about one Action.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Found {
    how_many: i64,
    steps: i64,
    with_dialog: i64,
    off: i64,
    outside: i64,
}

/// The answer of `find-actions.js`: how many sets have the name, and the Actions.
pub fn read_found(answer: &str) -> Option<(i64, Vec<Found>)> {
    let mut lines = answer.lines();
    let [sets] = read_numbers(lines.next()?)?;
    let found = lines.map(|line| {
        let [how_many, steps, with_dialog, off, outside] = read_numbers(line)?;
        Some(Found {
            how_many,
            steps,
            with_dialog,
            off,
            outside,
        })
    });
    Some((sets, found.collect::<Option<_>>()?))
}

impl Found {
    /// Why this Action can't be run without input from the person.
    pub fn against_running(&self, sets: i64) -> Option<&'static str> {
        self.against_both(sets).or(if self.with_dialog > 0 {
            Some("one of its steps stops for a dialog now")
        } else {
            None
        })
    }

    /// Why this Action can't show what a dialog does. If the steps don't say
    /// whether they stop for one, Adobe's own version of the Action counts.
    pub fn against_dialog(&self, sets: i64) -> Option<&'static str> {
        self.against_both(sets).or(if self.with_dialog == 0 {
            Some("none of its steps stops for a dialog")
        } else {
            None
        })
    }

    fn against_both(&self, sets: i64) -> Option<&'static str> {
        match (sets, self.how_many, self.outside) {
            (0, ..) => Some("there is no set called Default Actions"),
            (1, 0, _) => Some("Adobe's Action isn't in its set"),
            (1, 1, 0) if self.steps > 0 => None,
            (1, 1, 0) => Some("Adobe's Action has no steps"),
            (1, 1, _) => Some("a step of it could do something outside the test document"),
            _ => Some("its name is there twice"),
        }
    }
}

pub fn read_numbers<const N: usize>(line: &str) -> Option<[i64; N]> {
    let numbers: Option<Vec<i64>> = line
        .split_whitespace()
        .map(|number| number.parse().ok())
        .collect();
    numbers?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_numbers_of_the_actions_are_read_and_text_is_not_kept() {
        let answer = "3 40 210 2 5 0 7 1 31 1 850\nname itemIndex Web\u{201c}banner ID";
        let counted = Counted::read(answer).unwrap();
        assert_eq!((counted.sets, counted.actions, counted.steps), (3, 40, 210));
        assert_eq!((counted.on_unread, counted.dialog_unread), (0, 7));
        assert_eq!((counted.longest_name, counted.milliseconds), (31, 850));
        assert!(counted.same_name_twice);
        assert_eq!(counted.properties, ["name", "itemIndex", "ID"]);
        for unreadable in ["", "failed 8800 12", "3 40\nname"] {
            assert_eq!(Counted::read(unreadable), None);
        }
    }

    #[test]
    fn an_action_runs_only_if_it_is_there_once_and_stays_in_the_document() {
        // How many, steps, steps with a dialog, steps off, steps that reach outside.
        for (sets, action, may_run, may_show_dialog) in [
            (1, "1 6 0 0 0", true, false),
            (1, "1 6 1 0 0", false, true),
            // Whether a step stops for a dialog can't be read.
            (1, "1 6 -1 0 0", true, true),
            (1, "1 6 0 0 1", false, false),
            (1, "1 6 -1 0 1", false, false),
            (1, "1 0 0 0 0", false, false),
            (1, "0 0 0 0 0", false, false),
            (1, "2 12 1 0 0", false, false),
            (0, "0 0 0 0 0", false, false),
            (2, "1 6 0 0 0", false, false),
        ] {
            let (read_sets, found) = read_found(&format!("{sets}\n{action}")).unwrap();
            assert_eq!((read_sets, found.len()), (sets, 1));
            let allowed = [
                found[0].against_running(sets).is_none(),
                found[0].against_dialog(sets).is_none(),
            ];
            assert_eq!(allowed, [may_run, may_show_dialog], "{sets} {action}");
        }
        assert_eq!(read_found("failed 8800 3"), None);
        assert_eq!(read_found("1\nfailed 1 1"), None);
    }
}
