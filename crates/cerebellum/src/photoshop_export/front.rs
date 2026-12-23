//! Photoshop exports only the document that is in front inside it. So an export
//! brings its document to the front there, and puts back what it changed:
//! the document in front, and the setting that lets Photoshop show its windows.
//!
//! A request without an answer is still carried out later, for example once the
//! person has closed a window of Photoshop. After one, nothing more is sent, and
//! the order of the requests keeps small what can still happen then:
//!
//! 1. Everything that can be read is read first. If Photoshop is stuck, one of
//!    those reads notices it, and nothing was changed.
//! 2. The setting goes to `never` before the document changes, so that no error
//!    opens a window. If only that happens late, the person sees nothing of it,
//!    and the next export puts it back.
//! 3. The document changes directly after an answered request, and waits for its
//!    answer as long as the call may take. It can be late only if Photoshop got
//!    stuck in that moment. This is the one late request the person would notice,
//!    and the reply says so.
//! 4. A late export writes only into its private folder, and fails if another
//!    document is in front by then.
//! 5. The document goes back before the setting does. If that happens late, it
//!    only does what was wanted.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use super::command::{Asking, Dialogs, Ended, Photoshop, Refusal, RequestError, Unanswered, Why};

/// How long putting everything back may take. It has a time of its own, because
/// it also happens after a stop, a withdrawal or the end of the call's time.
const PUT_BACK_TIME: Duration = Duration::from_secs(10);

/// The setting from before an export that couldn't put it back. It is kept until
/// an export can, so that `never` isn't taken for the person's own choice.
#[derive(Clone, Default)]
pub(crate) struct DialogsBefore(Arc<Mutex<Option<Dialogs>>>);

impl DialogsBefore {
    fn get(&self) -> Option<Dialogs> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, dialogs: Option<Dialogs>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = dialogs;
    }
}

/// How [`with_document_in_front`] ended.
pub(super) struct InFront<T> {
    pub(super) result: Result<T, Unanswered>,
    /// The person may see another document in front than before.
    pub(super) not_put_back: bool,
}

/// Run `export` with `document` in front inside Photoshop. `front` is the
/// document that is there now, and `document` was just in the list.
pub(super) fn with_document_in_front<P: Photoshop, T>(
    asking: &mut Asking<P>,
    document: i32,
    front: Option<i32>,
    dialogs_before: &DialogsBefore,
    export: impl FnOnce(&mut Asking<P>) -> Result<T, Unanswered>,
) -> InFront<T> {
    let mut changed = false;
    let result = never_show_windows(asking, dialogs_before)
        .and_then(|()| {
            if front == Some(document) {
                return Ok(());
            }
            bring_to_front(asking, document, &mut changed)
        })
        .and_then(|()| export(asking));

    let deadline = Instant::now() + PUT_BACK_TIME;
    let not_put_back = changed && !front_is_back(asking, document, front, deadline);
    if let Some(dialogs) = dialogs_before.get() {
        let set = asking.put_back(deadline, |app, time| {
            app.set_dialogs(dialogs, time, || true)
        });
        if set.is_ok() {
            dialogs_before.set(None);
        }
    }
    InFront {
        result,
        not_put_back,
    }
}

fn never_show_windows<P: Photoshop>(
    asking: &mut Asking<P>,
    before: &DialogsBefore,
) -> Result<(), Unanswered> {
    let dialogs = asking.ask(|app, time, before| app.dialogs(time, before))?;
    if dialogs == Dialogs::Never {
        return Ok(());
    }
    // Somebody has changed it since an export that couldn't put it back.
    before.set(None);
    let set = asking.ask(|app, time, before| app.set_dialogs(Dialogs::Never, time, before));
    if !matches!(&set, Err(unanswered) if unanswered.ended == Ended::NotSent) {
        before.set(Some(dialogs));
    }
    set
}

/// `changed` becomes true once Photoshop may have changed its front document.
fn bring_to_front<P: Photoshop>(
    asking: &mut Asking<P>,
    document: i32,
    changed: &mut bool,
) -> Result<(), Unanswered> {
    let mut in_use = false;
    let set = asking.ask(|app, time, before| {
        // Looked at again, because the reads until here can take a while.
        let before = || {
            in_use = app.is_in_front();
            !in_use && before()
        };
        app.set_current_document(document, time, before)
    });
    *changed = !matches!(&set, Err(unanswered) if unanswered.ended == Ended::NotSent);
    if in_use {
        return Err(Unanswered::not_sent(Refusal::photoshop_in_use()));
    }
    set?;
    let now = asking.ask(|app, time, before| app.current_document(time, before))?;
    if now != Some(document) {
        return Err(Unanswered::not_sent(Why::NotInFront.into()));
    }
    Ok(())
}

/// Bring the document back that was in front before. False if the person may
/// still see the exported one instead.
fn front_is_back<P: Photoshop>(
    asking: &mut Asking<P>,
    document: i32,
    before: Option<i32>,
    deadline: Instant,
) -> bool {
    let done = (|| {
        let now = |asking: &mut Asking<P>| {
            asking.put_back(deadline, |app, time| app.current_document(time, || true))
        };
        // If the person has brought another document to the front meanwhile, that
        // one stays there.
        let (true, Some(before)) = (now(asking)? == Some(document), before) else {
            return Ok(true);
        };
        let open = asking.put_back(deadline, |app, time| app.document_numbers(time, || true))?;
        if !open.contains(&before) {
            return Ok(true);
        }
        asking.put_back(deadline, |app, time| {
            app.set_current_document(before, time, || true)
        })?;
        Ok(now(asking)? != Some(document))
    })();
    match done {
        Ok(done) => done,
        // With this copy of Photoshop, its front document is gone too.
        Err(RequestError {
            why: Why::Restarted,
            ..
        }) => true,
        Err(_) => false,
    }
}
