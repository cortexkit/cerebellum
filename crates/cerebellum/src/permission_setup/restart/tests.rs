use super::{read_screen_answer, screen_entry, SCREEN_REQUEST_ARG};
use crate::computer_capability::permission_probe::{entry, Grants, ARG};

#[test]
fn the_screen_copy_does_not_ask_for_a_grant_it_already_has() {
    let mut output = Vec::new();
    let args = [SCREEN_REQUEST_ARG.into()];
    let success = Some(std::process::ExitCode::SUCCESS);
    assert_eq!(
        screen_entry(
            &args,
            || true,
            || panic!("a fresh grant must not be asked for again"),
            &mut output
        ),
        success
    );
    assert_eq!(read_screen_answer(&output[..]), Some(true));

    output.clear();
    let calls = std::cell::Cell::new(0);
    assert_eq!(
        screen_entry(
            &args,
            || false,
            || {
                calls.set(calls.get() + 1);
                false
            },
            &mut output
        ),
        success
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(read_screen_answer(&output[..]), Some(false));
}

#[test]
fn the_passive_copy_never_asks_and_screen_copy_reply_is_separate_and_bounded() {
    let mut output = Vec::new();
    assert_eq!(
        screen_entry(
            &[ARG.into()],
            || unreachable!(),
            || panic!("status must not ask"),
            &mut output
        ),
        None
    );
    assert_eq!(
        entry(&[SCREEN_REQUEST_ARG.into()], || unreachable!(), &mut output),
        None
    );
    assert_eq!(
        screen_entry(
            &[SCREEN_REQUEST_ARG.into(), ARG.into()],
            || unreachable!(),
            || unreachable!(),
            &mut output
        ),
        Some(std::process::ExitCode::from(2))
    );
    assert!(output.is_empty());
    assert_eq!(read_screen_answer(&b"CP1111\n"[..]), None);
    assert_eq!(Grants::decode(b"SR11\n"), None);
    assert_eq!(read_screen_answer(&b"SR12\n"[..]), None);
    let mut oversized = std::io::Cursor::new(b"SR11\nextra");
    assert_eq!(read_screen_answer(&mut oversized), None);
    assert_eq!(oversized.position(), 6);
}
