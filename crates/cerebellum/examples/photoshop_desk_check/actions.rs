//! The Actions that the check brings along, and what the script about all Actions
//! answered. In that answer there are only numbers, never a name of the person's.

/// The check's own set. The scripts and `desk.rs` of the `cerebellum-macos` crate
/// name it too, and `scripts/desk/test-photoshop-scripts.mjs` compares the three.
pub const OWN_SET: &str = "ck desk check";
/// The file of the set, in the folder of the check's documents.
pub const ACTIONS_FILE: &str = "check.atn";

/// A step without settings of its own: Photoshop's code for it, and its name.
type Step = (&'static [u8; 4], &'static str);
const INVERT: Step = (b"Invr", "Invert");

/// Each Action, its steps, and how often they are repeated. None of the steps
/// stops for a dialog: its window would come up in front of the person's other
/// applications, and nothing prevents that.
const ACTIONS: [(&str, &[Step], usize); 3] = [
    ("Invert once", &[INVERT], 1),
    ("Invert 400 times", &[INVERT], 400),
    // This one is only listed, to see the order of its steps.
    (
        "Three steps",
        &[(b"Eqlz", "Equalize"), INVERT, (b"Dstt", "Desaturate")],
        1,
    ),
];

/// The set as a file of Photoshop's Actions, version 16.
pub fn actions_file() -> Vec<u8> {
    let mut file = 16_u32.to_be_bytes().to_vec();
    add_name(&mut file, OWN_SET);
    // Not opened in the panel.
    file.push(0);
    file.extend((ACTIONS.len() as u32).to_be_bytes());
    for (name, steps, times) in ACTIONS {
        // No function key and no colour.
        file.extend([0; 6]);
        add_name(&mut file, name);
        file.push(0);
        file.extend(((steps.len() * times) as u32).to_be_bytes());
        for (code, name) in std::iter::repeat_n(steps, times).flatten() {
            // Not opened, switched on, no dialog, no dialog settings.
            file.extend([0, 1, 0, 0]);
            file.extend(b"long");
            file.extend(*code);
            file.extend((name.len() as u32).to_be_bytes());
            file.extend(name.as_bytes());
            // No settings follow.
            file.extend([0; 4]);
        }
    }
    file
}

/// UTF-16 with its length and a zero at the end, which counts.
fn add_name(file: &mut Vec<u8>, name: &str) {
    let units: Vec<_> = name.encode_utf16().chain([0]).collect();
    file.extend((units.len() as u32).to_be_bytes());
    file.extend(units.into_iter().flat_map(u16::to_be_bytes));
}

/// What `own-actions.js` answers if Photoshop lists the set as it was made.
pub fn own_actions() -> String {
    let lines = ACTIONS.map(|(name, steps, times)| {
        let first = std::iter::repeat_n(steps, times).flatten().take(3);
        let names: String = first.map(|(_, name)| format!("\t{name}")).collect();
        format!("{name}\t{}{names}", steps.len() * times)
    });
    lines.join("\n")
}

/// The answer of `count-actions.js`.
#[derive(Debug, PartialEq)]
pub struct Counted {
    pub sets: i64,
    pub actions: i64,
    pub steps: i64,
    /// Actions and steps that couldn't be read at all.
    pub unread: i64,
    pub longest_name: i64,
    /// Two Actions have the same set and name.
    pub same_name_twice: bool,
    pub milliseconds: i64,
}

impl Counted {
    pub fn read(answer: &str) -> Option<Self> {
        let [sets, actions, steps, unread, longest_name, twice, milliseconds] =
            read_numbers(answer)?;
        Some(Self {
            sets,
            actions,
            steps,
            unread,
            longest_name,
            same_name_twice: twice != 0,
            milliseconds,
        })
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
    fn the_numbers_of_the_actions_are_read_and_nothing_else_is() {
        let counted = Counted::read("3 40 210 1 31 1 850").unwrap();
        assert_eq!((counted.sets, counted.actions, counted.steps), (3, 40, 210));
        assert_eq!((counted.unread, counted.longest_name), (1, 31));
        assert_eq!((counted.same_name_twice, counted.milliseconds), (true, 850));
        for unreadable in ["", "failed 8800 12", "3 40", "3 40 210 1 31 1 850 name"] {
            assert_eq!(Counted::read(unreadable), None);
        }
    }

    /// Takes a file of Actions apart.
    struct File<'a>(&'a [u8]);

    impl File<'_> {
        fn take(&mut self, length: usize) -> &[u8] {
            let (taken, rest) = self.0.split_at(length);
            self.0 = rest;
            taken
        }

        fn number(&mut self) -> usize {
            u32::from_be_bytes(self.take(4).try_into().unwrap()) as usize
        }

        fn name(&mut self) -> String {
            let length = self.number();
            let units: Vec<_> = self
                .take(2 * length)
                .chunks(2)
                .map(|unit| u16::from_be_bytes(unit.try_into().unwrap()))
                .collect();
            let name = String::from_utf16(&units).unwrap();
            name.strip_suffix('\0').unwrap().to_owned()
        }
    }

    /// Photoshop has read a file of this form, which was made in the same way.
    #[test]
    fn the_file_has_the_set_with_every_step_switched_on_and_without_a_dialog() {
        let bytes = actions_file();
        let mut file = File(&bytes);
        assert_eq!(file.number(), 16);
        assert_eq!((file.name(), file.take(1)), (OWN_SET.to_owned(), &[0][..]));
        let mut lines = Vec::new();
        for _ in 0..file.number() {
            assert_eq!(file.take(6), [0; 6]);
            let name = file.name();
            assert_eq!(file.take(1), [0]);
            let steps = file.number();
            let mut line = format!("{name}\t{steps}");
            for step in 0..steps {
                assert_eq!(file.take(8), b"\0\x01\0\0long");
                assert!(file.take(4).is_ascii());
                let length = file.number();
                let name = String::from_utf8(file.take(length).to_vec()).unwrap();
                assert_eq!(file.take(4), [0; 4]);
                if step < 3 {
                    line.push_str(&format!("\t{name}"));
                }
            }
            lines.push(line);
        }
        assert!(file.0.is_empty());
        assert_eq!(lines.join("\n"), own_actions());
        assert_eq!(lines[1], "Invert 400 times\t400\tInvert\tInvert\tInvert");
        assert_eq!(lines[2], "Three steps\t3\tEqualize\tInvert\tDesaturate");
    }
}
