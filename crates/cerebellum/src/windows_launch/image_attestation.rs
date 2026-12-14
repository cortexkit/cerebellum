use std::{cmp::Ordering, io};

pub(crate) struct SpawnImageIdentity<Id> {
    pub(crate) leaf: Id,
    pub(crate) parent: Id,
}

pub(crate) fn same_spawn_image<Id: Eq>(
    expected: SpawnImageIdentity<Id>,
    observed: SpawnImageIdentity<Id>,
    read_path_order: impl FnOnce() -> io::Result<Ordering>,
) -> bool {
    expected.leaf == observed.leaf
        && expected.parent == observed.parent
        && matches!(read_path_order(), Ok(Ordering::Equal))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hard_link_in_a_case_distinct_parent_is_not_the_same_image() {
        let held = r"\Device\HarddiskVolume1\fixture\Application\chrome.exe";
        let reported = r"\Device\HarddiskVolume1\fixture\application\chrome.exe";
        let expected = SpawnImageIdentity {
            leaf: 17,
            parent: 41,
        };
        let observed = SpawnImageIdentity {
            leaf: 17,
            parent: 42,
        };
        assert_ne!(expected.parent, observed.parent);
        assert_ne!(held, reported);
        assert!(held.eq_ignore_ascii_case(reported));
        assert!(!same_spawn_image(expected, observed, || {
            Ok(held
                .to_ascii_lowercase()
                .cmp(&reported.to_ascii_lowercase()))
        }));
    }
}
