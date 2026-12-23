use super::*;
use std::cell::Cell;

/// Read `programs` programs and return what the reading as a whole gave, with
/// how many logon proofs and rechecks it took. The recheck fails once the
/// number of finished programs reaches `changes_after`.
fn read(
    recheck: Recheck,
    programs: usize,
    changes_after: usize,
) -> (Vec<bool>, Result<(), ()>, usize, usize) {
    let (proofs, rechecks) = (Cell::new(0), Cell::new(0));
    let mut logon = HeldLogon::new(recheck);
    let mut accepted = Vec::new();
    let compare = |finished: usize| {
        rechecks.set(rechecks.get() + 1);
        if finished >= changes_after {
            Err(())
        } else {
            Ok(())
        }
    };
    for program in 0..programs {
        logon
            .get(|| {
                proofs.set(proofs.get() + 1);
                Ok::<_, ()>(())
            })
            .unwrap();
        assert!(logon.held().is_some());
        accepted.push(logon.after_program(|()| compare(program)).is_ok());
    }
    let result = logon.finish(|()| compare(programs));
    (accepted, result, proofs.get(), rechecks.get())
}

#[test]
fn one_logon_proof_serves_every_program_of_an_inventory() {
    let (_, result, proofs, rechecks) = read(Recheck::AtEnd, 14, usize::MAX);
    assert_eq!((result, proofs, rechecks), (Ok(()), 1, 1));
}

#[test]
fn a_logon_that_changes_during_an_inventory_refuses_all_of_it() {
    assert_eq!(read(Recheck::AtEnd, 14, 3).1, Err(()));
}

#[test]
fn a_list_used_before_its_end_rechecks_each_program_and_proves_a_changed_logon_anew() {
    let (accepted, _, proofs, rechecks) = read(Recheck::EachProgram, 4, 2);
    assert_eq!(accepted, [true, true, false, false]);
    assert_eq!((proofs, rechecks), (2, 4));
}

#[test]
fn a_failed_logon_proof_is_tried_again_and_none_is_needed_without_programs() {
    let mut logon = HeldLogon::new(Recheck::AtEnd);
    assert_eq!(logon.get(|| Err::<u8, _>("no shell")), Err("no shell"));
    assert_eq!(logon.get(|| Ok::<_, &str>(7)), Ok(&7));
    let mut unread = HeldLogon::<u8>::new(Recheck::AtEnd);
    assert_eq!(
        unread.finish(|_| Err("rechecked a logon that nobody read")),
        Ok(())
    );
}
