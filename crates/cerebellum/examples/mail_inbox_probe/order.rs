//! Finds out how Mail orders an inbox, from the generated mails' own numbers.

/// What the made-up server writes into each `Message-ID`: the kind of mail and
/// its arrival number, where a higher number arrived later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub kind: String,
    pub number: u32,
}

impl Tag {
    pub fn read(message_id: &str) -> Option<Self> {
        let inner = message_id.trim().trim_start_matches('<');
        let (local, _) = inner.split_once("@example.com")?;
        let mut parts = local.split('.');
        let kind = parts.next().filter(|kind| !kind.is_empty())?;
        let number = parts.next()?.parse().ok()?;
        parts.next().filter(|seed| seed.starts_with('s'))?;
        Some(Self {
            kind: kind.into(),
            number,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    First,
    Last,
}

/// Which end of the inbox has the mail that arrived last.
pub fn newest_end(first: &[u32], last: &[u32]) -> End {
    if first.iter().max() > last.iter().max() {
        End::First
    } else {
        End::Last
    }
}

/// How the values run from the first position to the last.
pub fn direction<T: PartialOrd>(values: &[T]) -> String {
    let falls = values.windows(2).filter(|pair| pair[0] > pair[1]).count();
    let rises = values.windows(2).filter(|pair| pair[0] < pair[1]).count();
    match (rises, falls) {
        (0, 0) => "all equal".into(),
        (_, 0) => "rising".into(),
        (0, _) => "falling".into(),
        _ => format!("mixed ({rises} steps up, {falls} down)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_read_with_and_without_brackets() {
        let tag = Tag {
            kind: "html".into(),
            number: 1234,
        };
        for id in ["<html.001234.s7@example.com>", "html.001234.s7@example.com"] {
            assert_eq!(Tag::read(id), Some(tag.clone()));
        }
        for other in ["", "html@example.com", "a.b.s7@example.com", "x.1.s7@else"] {
            assert_eq!(Tag::read(other), None, "{other}");
        }
    }

    #[test]
    fn the_newest_end_is_where_the_highest_number_is() {
        // A mail filed back later may sit among the old ones by its date.
        assert_eq!(newest_end(&[200, 199, 150], &[3, 2, 1]), End::First);
        assert_eq!(newest_end(&[1, 2, 199], &[198, 197, 200]), End::Last);
    }

    #[test]
    fn directions_name_the_steps_against_the_trend() {
        assert_eq!(direction(&[1, 2, 2, 5]), "rising");
        assert_eq!(direction(&[5, 2]), "falling");
        assert_eq!(direction(&[1, 5, 2, 6]), "mixed (2 steps up, 1 down)");
        assert_eq!(direction::<i32>(&[]), "all equal");
    }
}
