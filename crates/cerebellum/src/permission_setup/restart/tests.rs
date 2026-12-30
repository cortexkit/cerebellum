use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use super::{read_screen_answer, screen_entry, SCREEN_REQUEST_ARG};
use crate::computer_capability::permission_probe::{
    entry,
    worker::{read_answer, release_verified, try_verified, Probe},
    Grants, ARG,
};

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
    assert_eq!(read_answer(&b"SR11\n"[..]), None);
    assert_eq!(read_screen_answer(&b"SR12\n"[..]), None);
    let mut oversized = std::io::Cursor::new(b"SR11\nextra");
    assert_eq!(read_screen_answer(&mut oversized), None);
    assert_eq!(oversized.position(), 6);
}

#[test]
fn the_suspended_copy_with_a_changed_image_is_not_released() {
    for (image, responsible, wanted) in [
        ("changed", true, true),
        ("same", false, true),
        ("same", true, false),
    ] {
        assert_eq!(
            release_verified(
                &"same",
                || Some(image),
                || responsible,
                || wanted,
                || panic!("an unverified copy must not execute")
            ),
            None::<()>
        );
    }
    assert_eq!(
        release_verified(&"same", || Some("same"), || true, || true, || Some(7)),
        Some(7)
    );
}

#[test]
fn the_internal_command_accepts_only_the_lone_argument_and_prints_one_closed_answer() {
    let mut output = Vec::new();
    assert_eq!(
        entry(&[ARG.into()], || Grants([true, false, true]), &mut output),
        Some(std::process::ExitCode::SUCCESS)
    );
    assert_eq!(output, b"CP1101\n");

    for args in [
        vec!["--version".into(), ARG.into()],
        vec![ARG.into(), "--help".into()],
        vec!["--subc".into(), ARG.into()],
        vec!["doctor".into(), ARG.into()],
        vec![ARG.into(), ARG.into()],
    ] {
        output.clear();
        assert_eq!(
            entry(
                &args,
                || panic!("a mixed invocation must not probe"),
                &mut output
            ),
            Some(std::process::ExitCode::from(2))
        );
        assert!(output.is_empty());
    }
    assert_eq!(
        entry(&["--help".into()], || unreachable!(), &mut output),
        None
    );
    assert!(output.is_empty());
}

#[test]
fn the_answer_is_exact_and_the_reader_stops_after_one_extra_byte() {
    assert_eq!(read_answer(&b"CP1000\n"[..]), Some(Grants([false; 3])));
    assert_eq!(read_answer(&b"CP1111\n"[..]), Some(Grants([true; 3])));
    for bytes in [
        &b"garbage"[..],
        &b"CP1021\n"[..],
        &b"CP1101"[..],
        &b"CP1101\n\n"[..],
    ] {
        assert_eq!(read_answer(bytes), None, "{bytes:?}");
    }
    let mut oversized = [b'a'; 128];
    oversized[..7].copy_from_slice(b"CP1101\n");
    let mut input = std::io::Cursor::new(oversized);
    assert_eq!(read_answer(&mut input), None);
    assert_eq!(input.position(), 8);
}

#[test]
fn replaced_or_unverified_file_is_not_launched() {
    for installed in [Some("updated image"), None] {
        assert_eq!(
            try_verified(
                Instant::now() + Duration::from_secs(1),
                || Some("running image"),
                || installed,
                |_| panic!("never start a different executable"),
            ),
            None::<Grants>
        );
    }
    assert_eq!(
        try_verified(
            Instant::now() + Duration::from_secs(1),
            || Some("running image"),
            || Some("running image"),
            |image| {
                assert_eq!(*image, "running image");
                Some(Grants([true; 3]))
            },
        ),
        Some(Grants([true; 3]))
    );
}

const ATTRIBUTION: &str = "/fixture/module";

#[tokio::test]
async fn overlapping_requests_and_retries_share_an_answer_without_launching_again() {
    let probe = Probe::default();
    let until = Instant::now() + Duration::from_secs(2);
    let (release, held) = std::sync::mpsc::channel();
    let (started, running) = tokio::sync::oneshot::channel();
    let first = probe.read(ATTRIBUTION, until, move |_, _| {
        started.send(()).unwrap();
        held.recv().unwrap();
        Some(Grants([true, false, false]))
    });
    let second = probe.read(ATTRIBUTION, until, |_, _| {
        panic!("a second copy was started")
    });
    let (first, second, ()) = tokio::join!(first, second, async {
        running.await.unwrap();
        release.send(()).unwrap();
    });
    assert_eq!(first, Some(Grants([true, false, false])));
    assert_eq!(second, first);
    assert_eq!(
        probe
            .read(ATTRIBUTION, until, |_, _| panic!(
                "the answer was not reused"
            ))
            .await,
        first
    );
}

#[tokio::test]
async fn an_early_request_end_leaves_the_copy_with_its_owner_until_collected() {
    let probe = Arc::new(Probe::default());
    let until = Instant::now() + Duration::from_secs(2);
    let (release, held) = std::sync::mpsc::channel();
    let (started, running) = tokio::sync::oneshot::channel();
    let (collected, collection) = tokio::sync::oneshot::channel();
    let first = tokio::spawn({
        let probe = Arc::clone(&probe);
        async move {
            probe
                .read(ATTRIBUTION, until, move |_, _| {
                    started.send(()).unwrap();
                    held.recv().unwrap();
                    collected.send(()).unwrap();
                    Some(Grants([true; 3]))
                })
                .await
        }
    });
    running.await.unwrap();
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    let (second, ()) = tokio::join!(
        probe.read(ATTRIBUTION, until, |_, _| panic!(
            "the first copy still owns the slot"
        )),
        async {
            release.send(()).unwrap();
            collection.await.unwrap()
        },
    );
    assert_eq!(second, Some(Grants([true; 3])));
}

#[tokio::test]
async fn a_late_answer_is_not_published_or_reused_as_a_grant() {
    let probe = Probe::default();
    let until = Instant::now() + Duration::from_secs(3);
    let (finished, collection) = tokio::sync::oneshot::channel();
    let answer = probe
        .read(ATTRIBUTION, until, move |_, deadline| {
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                std::thread::sleep(left);
            }
            finished.send(()).unwrap();
            Some(Grants([true; 3]))
        })
        .await;
    assert_eq!(answer, None);
    collection.await.unwrap();
    assert_eq!(
        probe
            .read(ATTRIBUTION, until, |_, _| panic!(
                "the timed-out flight still owns the slot or is cached"
            ))
            .await,
        None
    );
}

#[tokio::test]
async fn a_call_whose_own_deadline_has_passed_cannot_start_a_copy() {
    let result = Probe::default()
        .read(ATTRIBUTION, Instant::now(), |_, _| {
            panic!("the desktop call ran out of time")
        })
        .await;
    assert_eq!(result, None);
}
