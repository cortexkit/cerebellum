type WindowOwner = (u32, u32);

pub(super) fn run_approved(
    approved: bool,
    initialize_display: impl FnOnce(),
    run: impl FnOnce() -> i32,
) -> i32 {
    if approved {
        initialize_display();
        run()
    } else {
        2
    }
}

pub(super) fn may_transfer_foreground(
    foreground: impl FnOnce() -> Option<u32>,
    source: WindowOwner,
    cover: WindowOwner,
    owner: impl Fn(u32) -> Option<u32>,
) -> bool {
    source != cover
        && owner(source.0) == Some(source.1)
        && owner(cover.0) == Some(cover.1)
        && foreground() == Some(source.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn windows_desk_initializes_display_before_running_approved_probe() {
        let initialized = Cell::new(false);
        let init = || initialized.set(true);
        assert_eq!(run_approved(false, init, || panic!("not approved")), 2);
        assert!(!initialized.get());
        assert_eq!(
            run_approved(true, init, || {
                assert!(initialized.get());
                7
            }),
            7
        );
    }

    #[test]
    fn windows_desk_activation_requires_both_owners_and_foreground_source() {
        let (source, cover) = ((10, 100), (20, 200));
        let owner = |id| match id {
            10 => Some(100),
            20 => Some(200),
            30 => Some(300),
            _ => None,
        };
        for foreground in [None, Some(20), Some(30)] {
            assert!(!may_transfer_foreground(
                || foreground,
                source,
                cover,
                owner
            ));
        }
        let foreground = || Some(10);
        assert!(!may_transfer_foreground(
            foreground,
            (10, 999),
            cover,
            owner
        ));
        assert!(!may_transfer_foreground(
            foreground,
            source,
            (20, 999),
            owner
        ));
        assert!(!may_transfer_foreground(foreground, source, source, owner));
        assert!(may_transfer_foreground(foreground, source, cover, owner));
    }
}
