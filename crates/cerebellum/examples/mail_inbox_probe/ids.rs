//! Compares the ids Mail gives its mails at two moments.

use std::collections::{HashMap, HashSet};

/// Pairs of a mail's `Message-ID`, which never changes, and Mail's own id.
pub type Ids = Vec<(String, i32)>;

pub fn write(ids: &Ids) -> String {
    ids.iter()
        .map(|(message, id)| format!("{message}\t{id}\n"))
        .collect()
}

pub fn read(text: &str) -> Option<Ids> {
    text.lines()
        .map(|line| {
            let (message, id) = line.rsplit_once('\t')?;
            Some((message.to_owned(), id.parse().ok()?))
        })
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    pub same: usize,
    pub changed: usize,
    pub gone: usize,
    pub new: usize,
    /// Old ids that now name a different mail. A program that remembered such
    /// an id would read the wrong mail.
    pub reused: usize,
}

pub fn compare(before: &Ids, after: &Ids) -> Comparison {
    let old: HashMap<_, _> = before.iter().map(|(mail, id)| (mail, id)).collect();
    let now: HashMap<_, _> = after.iter().map(|(mail, id)| (mail, id)).collect();
    let mut result = Comparison::default();
    for (mail, id) in &old {
        match now.get(mail) {
            Some(current) if current == id => result.same += 1,
            Some(_) => result.changed += 1,
            None => result.gone += 1,
        }
    }
    result.new = now.keys().filter(|mail| !old.contains_key(*mail)).count();
    let kept: HashSet<_> = before.iter().collect();
    let old_ids: HashSet<_> = before.iter().map(|pair| pair.1).collect();
    result.reused = after
        .iter()
        .filter(|pair| old_ids.contains(&pair.1) && !kept.contains(pair))
        .count();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(pairs: &[(&str, i32)]) -> Ids {
        pairs.iter().map(|(m, i)| ((*m).to_owned(), *i)).collect()
    }

    #[test]
    fn a_file_reads_back_as_written() {
        let pairs = ids(&[("a@example.com", 7), ("b@example.com", 12)]);
        assert_eq!(read(&write(&pairs)), Some(pairs));
        assert_eq!(read("no id\n"), None);
    }

    #[test]
    fn every_way_an_id_can_change_is_counted() {
        let before = ids(&[("a", 1), ("b", 2), ("c", 3), ("d", 4)]);
        // `b` got a new id, `c` is gone, `d` took the old id of `c`, `e` is new.
        let after = ids(&[("a", 1), ("b", 9), ("d", 3), ("e", 10)]);
        assert_eq!(
            compare(&before, &after),
            Comparison {
                same: 1,
                changed: 2,
                gone: 1,
                new: 1,
                reused: 1,
            }
        );
        let same = compare(&before, &before);
        assert_eq!((same.same, same.reused), (4, 0));
    }
}
