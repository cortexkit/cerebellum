use super::*;

#[tokio::test]
async fn a_finished_cursor_in_the_mails_own_second_gives_zero_until_the_next_second() {
    let checks = Checks::begun(25, 1_000).await;
    let received = START + 1;
    checks.mail.replace(vec![message(1, received)]);
    let cursor = checks.cursor.as_deref();
    let same_second = checks.ask(cursor, received).await.unwrap();
    assert_eq!(same_second.count, 0);
    assert!(!same_second.more && !same_second.reset);
    let next_second = checks.ask(cursor, received + 1).await.unwrap();
    assert_eq!(next_second.count, 1);
    assert!(!next_second.more && !next_second.reset);
}

#[tokio::test]
async fn a_crowded_future_second_changes_neither_the_floor_nor_todays_count() {
    let mut checks = Checks::begun(25, 1_000).await;
    let future = START + 24 * HOUR;
    let mut messages = mails(1_001, future, 0);
    messages.push(message(1, START + 1));
    let floor = START - 48 * HOUR;

    checks.mail.replace(messages.clone());
    assert_eq!(checks.check(START + 2).await, (1, false));
    assert_eq!(checks.memory().floor, floor);
    assert_eq!(checks.memory().seen.len(), 1);

    messages.truncate(1);
    messages.push(message(1, START + 1));
    messages.push(message(2, START + 10));
    checks.mail.replace(messages);
    assert_eq!(checks.check(future - 1).await, (1, false));
    assert_eq!(checks.check(future).await, (0, false));
    assert_eq!(checks.check(future + 1).await, (1, false));
    assert_eq!(checks.check(future + 2).await, (0, false));
}

async fn reset_and_count_later_mail(checks: &mut Checks) {
    let old_mail = message(1, START - 1);
    checks.mail.replace(vec![old_mail.clone()]);
    let reset = checks.ask(checks.cursor.as_deref(), START).await.unwrap();
    assert!(reset.reset);
    assert_eq!((reset.count, reset.more), (0, false));
    checks.cursor = Some(reset.cursor);
    assert_eq!(checks.memory().floor, START - 48 * HOUR);

    checks.mail.replace(vec![old_mail, message(2, START + 1)]);
    assert_eq!(checks.check(START + 2).await, (1, false));
    assert_eq!(checks.check(START + 2).await, (0, false));
}

#[tokio::test]
async fn a_year_ahead_puts_the_floor_in_the_future_and_the_correction_resets_it() {
    let mut checks = Checks::new(vec![], 25, 1_000);
    let ahead = START + 365 * 24 * HOUR;
    assert_eq!(checks.check(ahead).await, (0, false));
    assert!(checks.memory().floor > START);
    reset_and_count_later_mail(&mut checks).await;
}

#[tokio::test]
async fn a_short_rollback_from_an_unfinished_or_finished_pass_keeps_what_was_seen() {
    let ahead = START + 12 * HOUR;
    for (finished, last_seen) in [(false, START), (false, START + HOUR), (true, START + HOUR)] {
        let mut checks = Checks::new(vec![], 25, 1_000);
        assert_eq!(checks.check(START - 24 * HOUR).await, (0, false));
        let first = message(1, START - 2);
        let counted = message(2, last_seen);
        let uncounted = message(3, START + 2 * HOUR);
        let mut messages = vec![first, counted.clone()];
        if !finished {
            messages.push(other(1, START + 3 * HOUR));
            checks.limits.scan = 2;
        }
        checks.mail.replace(messages.clone());
        assert_eq!(checks.check(ahead).await, (2, !finished));
        if !finished {
            let memory = checks.memory();
            assert_eq!(memory.floor, START - 72 * HOUR);
            let pass = memory.pass.unwrap();
            assert_eq!(pass.bound, ahead);
            assert_eq!(pass.position, Some(counted.position()));
            assert_eq!(pass.newest_second, Some(last_seen));
        }

        let floor = if finished {
            START - 2
        } else {
            START - 24 * HOUR
        } - 48 * HOUR;
        messages.push(uncounted);
        checks.mail.replace(messages.clone());
        let asked = checks.mail.questions().len();
        assert_eq!(checks.check(START).await, (0, false));
        if !finished {
            assert_eq!(checks.mail.questions()[asked..], [Question::State]);
        }
        let memory = checks.memory();
        assert!(memory.pass.is_none());
        assert_eq!(memory.floor, floor);
        assert_eq!(memory.seen.len(), 2);

        checks.limits.scan = 1_000;
        messages.push(message(4, START + 1));
        checks.mail.replace(messages);
        assert_eq!(checks.check(START + 2).await, (1, false));
        assert_eq!(checks.check(START + 2 * HOUR).await, (0, false));
        assert_eq!(checks.check(START + 2 * HOUR + 1).await, (1, false));
        assert_eq!(checks.check(START + 2 * HOUR + 2).await, (0, false));
    }
}

#[tokio::test]
async fn after_a_clock_correction_a_pass_can_continue_with_a_shorter_bound() {
    let mut checks = Checks::begun(1, 1).await;
    checks.mail.replace(vec![
        message(1, START - 3),
        message(2, START - 2),
        message(3, START - 1),
        message(4, START),
    ]);
    assert_eq!(checks.check(START + 12 * HOUR).await, (1, true));
    assert_eq!(checks.check(START).await, (1, true));
    let shortened = checks.memory().pass.unwrap();
    assert_eq!(shortened.bound, START);
    assert_eq!(shortened.newest_second, Some(START - 2));
    // The bound stays fixed even after the clock advances again.
    assert_eq!(checks.check(START + 1).await, (1, false));
    assert_eq!(checks.pass(START + 1).await.iter().sum::<u32>(), 1);
}

#[tokio::test]
async fn a_same_second_overflow_ahead_of_the_corrected_clock_also_requires_a_reset() {
    let mut checks = Checks::begun(25, 1_000).await;
    let ahead = START + 11 * HOUR;
    checks.mail.replace(mails(1_001, ahead, 0));
    assert_eq!(checks.pass(ahead + HOUR).await.iter().sum::<u32>(), 1_001);
    assert_eq!(checks.memory().floor, ahead + 1);
    reset_and_count_later_mail(&mut checks).await;
}

#[tokio::test]
async fn the_1001st_match_counts_but_the_rest_of_its_crowded_second_does_not() {
    let received = START + 1;
    for (matches, total) in [(1_000, 1_000), (1_001, 1_001), (1_500, 1_001)] {
        // Overflow can leave same-second mail in a new page or in this one.
        for page in [25, 2_000] {
            let mut checks = Checks::begun(page, 2_000).await;
            checks.mail.replace(mails(matches, received, 0));
            let counts = checks.pass(received + 1).await;
            assert_eq!(counts.iter().sum::<u32>(), total, "{matches} in one second");
            let memory = checks.memory();
            if matches == 1_000 {
                assert_eq!(memory.seen.len(), 1_000);
                assert_eq!(memory.floor, START - 48 * HOUR);
            } else {
                assert!(memory.seen.is_empty());
                assert_eq!(memory.floor, received + 1);
            }
            assert_eq!(checks.pass(received + 1).await, [0]);
        }
    }
}

#[tokio::test]
async fn overflow_during_the_first_pass_still_counts_nothing() {
    let received = START - 1;
    let mut messages = mails(1_001, received, 0);
    let mut checks = Checks::new(messages.clone(), 25, 2_000);
    assert_eq!(checks.pass(START).await, [0]);
    assert_eq!(checks.memory().floor, START);

    messages.push(message(1, START));
    checks.mail.replace(messages);
    assert_eq!(checks.check(START + 1).await, (1, false));
    assert_eq!(checks.check(START + 1).await, (0, false));
}

#[tokio::test]
async fn a_late_1001st_match_counts_even_when_it_is_the_oldest_entry_and_is_dropped() {
    let mut checks = Checks::begun(25, 2_000).await;
    let now = START + 1_500;
    let newer = mails(1_000, START + 100, 1);
    checks.mail.replace(newer.clone());
    assert_eq!(checks.pass(now).await.iter().sum::<u32>(), 1_000);

    let mut messages = newer;
    let oldest = START + 10;
    messages.extend([
        message(1, oldest),
        message(2, oldest),
        message(3, oldest + 1),
    ]);
    checks.mail.replace(messages);
    checks.limits.scan = 1;
    assert_eq!(checks.check(now).await, (1, true));
    let memory = checks.memory();
    assert_eq!(memory.floor, oldest + 1);
    assert_eq!(memory.seen.len(), 1_000);
    assert_eq!(
        memory.pass.unwrap().position.unwrap().received_second,
        oldest
    );

    checks.limits.scan = 2_000;
    assert_eq!(checks.pass(now).await, [1]);
    assert_eq!(checks.memory().floor, oldest + 2);
    assert_eq!(checks.pass(now).await, [0]);
}

#[tokio::test]
async fn a_copy_counts_again_only_after_its_earlier_entry_is_dropped() {
    let first = message(1, START + 1);
    let mut copy = Message::new("account-b", 2, START + 2_000, ADDRESS);
    copy.full.details.mail.key.message_id = first.key().message_id.clone();
    for (between, total) in [(999, 1_000), (1_000, 1_002)] {
        let mut checks = Checks::begun(25, 2_000).await;
        let mut messages = mails(between, START + 2, 1);
        messages.extend([first.clone(), copy.clone()]);
        checks.mail.replace(messages);
        assert_eq!(checks.pass(START + 2_001).await.iter().sum::<u32>(), total);
        assert_eq!(checks.pass(START + 2_001).await, [0]);
    }
}
