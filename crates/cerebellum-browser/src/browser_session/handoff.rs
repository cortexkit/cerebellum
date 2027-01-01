use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffOutcome {
    LoginObserved,
    Expired,
    ClosedByCaller,
    WindowClosed,
}

impl HandoffOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LoginObserved => "login_observed",
            Self::Expired => "expired",
            Self::ClosedByCaller => "closed_by_caller",
            Self::WindowClosed => "window_closed",
        }
    }
}

fn present_refusal(error: NavigationDriveError) -> PresentRefusal {
    match error {
        NavigationDriveError::WindowClosed => PresentRefusal::WindowClosed,
        other => PresentRefusal::PresentFailed {
            error_text: navigation_drive_error_text(other),
        },
    }
}

fn present_window(
    process: &mut dyn OwnedBrowserProcess,
    route: &str,
    remaining: u64,
    _may_act: cerebellum_computer::dispatch::MayAct,
    context: &DriveContext,
) -> Result<(), NavigationDriveError> {
    crate::browser::activity::begin(&context.activity);
    process.present(route, remaining)
}

use crate::browser::budgets::{HANDOFF_CLOSE_MS, HANDOFF_OPEN_EVIDENCE_MS, HANDOFF_PRESENT_MS};

fn time_left(deadline: Instant) -> Result<u64, NavigationDriveError> {
    let ms = remaining_handoff_ms(Instant::now(), deadline);
    if ms == 0 {
        Err(NavigationDriveError::Unavailable)
    } else {
        Ok(ms)
    }
}

fn remaining_handoff_ms(now: Instant, deadline: Instant) -> u64 {
    deadline.saturating_duration_since(now).as_millis() as u64
}

fn opening_evidence_deadline(now: Instant, present_deadline: Instant) -> Instant {
    // Even when the history or cookie read times out, leave time to front
    // the window. An incomplete read must not stop the person signing in.
    now + (present_deadline.saturating_duration_since(now) / 2)
        .min(Duration::from_millis(HANDOFF_OPEN_EVIDENCE_MS))
}

#[doc(hidden)]
pub fn handoff_present_deadline(configured_ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(configured_ms.min(HANDOFF_PRESENT_MS))
}

#[doc(hidden)]
pub fn handoff_close_deadline() -> Instant {
    Instant::now() + Duration::from_millis(HANDOFF_CLOSE_MS)
}

#[doc(hidden)]
pub struct PreparedResume {
    cell: Arc<SessionCell>,
    generation: u64,
}

impl PreparedResume {
    #[doc(hidden)]
    pub fn consume(self) -> Result<HandoffClose, ResumeRefusal> {
        let mut meta = self.cell.meta().map_err(|_| ResumeRefusal::NoHandoff)?;
        let Some(HandoffState::Closed(closed)) = meta.handoff.as_ref() else {
            return Err(ResumeRefusal::NoHandoff);
        };
        if closed.handoff.generation != self.generation {
            return Err(ResumeRefusal::NoHandoff);
        }
        let result = handoff_close(closed);
        meta.handoff = None;
        Ok(result)
    }
}

impl HandoffState {
    pub(super) fn human<C: MonotonicClock>(&self, clock: &C) -> Option<HumanInControl> {
        let (open, expires_in_ms) = match self {
            Self::Open(open) => (open, remaining_ms(open.expires_at, clock.now())),
            Self::Closing(closed) => (&closed.handoff, 0),
            Self::Closed(closed) if closed.outcome == HandoffOutcome::Expired => {
                (&closed.handoff, 0)
            }
            Self::Closed(_) => return None,
        };
        Some(HumanInControl {
            origin: open.origin.clone(),
            expires_in_ms,
        })
    }
}

impl BrowserSessions {
    /// An admitted operation: it passes the call fence, counts as pending (so
    /// idle expiry and teardown wait for it), and reserves the handoff so a
    /// second `present` is refused while this one runs. Its CDP calls hold
    /// only this session's driver lock. It commits only if the session is
    /// still ready and admitting calls.
    pub fn present<C: MonotonicClock>(
        &self,
        route_key: &str,
        origin: &str,
        deadline_ms: u64,
        clock: &C,
    ) -> Result<PresentedHandoff, PresentRefusal> {
        self.present_for_profile(route_key, route_key, "default", origin, deadline_ms, clock)
    }

    pub fn present_for_profile<C: MonotonicClock>(
        &self,
        route_key: &str,
        profile: &str,
        profile_name: &str,
        origin: &str,
        deadline_ms: u64,
        clock: &C,
    ) -> Result<PresentedHandoff, PresentRefusal> {
        self.present_for_profile_until(
            route_key,
            profile,
            profile_name,
            origin,
            handoff_present_deadline(deadline_ms),
            clock,
        )
    }

    #[doc(hidden)]
    pub fn present_for_profile_until<C: MonotonicClock>(
        &self,
        route_key: &str,
        profile: &str,
        profile_name: &str,
        origin: &str,
        deadline: Instant,
        clock: &C,
    ) -> Result<PresentedHandoff, PresentRefusal> {
        let cell = self
            .active_cell(route_key)
            .ok()
            .flatten()
            .ok_or(PresentRefusal::NoSession)?;
        let mut admission = {
            let mut meta = cell.meta().map_err(|_| PresentRefusal::NoSession)?;
            if !meta.admits_calls() || held_idle::idle_expired(&mut meta, clock, clock.now()) {
                return Err(PresentRefusal::NoSession);
            }
            if meta.handoff_opening
                || matches!(
                    meta.handoff,
                    Some(HandoffState::Open(_) | HandoffState::Closing(_))
                )
            {
                return Err(PresentRefusal::HandoffOpen);
            }
            meta.handoff_opening = true;
            self.admit(&cell, &mut meta, true)
        };

        let job_route = route_key.to_owned();
        let job_origin = origin.to_owned();
        let signed_in = Arc::clone(&self.signed_in);
        let (job_profile, job_profile_name) = (profile.to_owned(), profile_name.to_owned());
        let context = admission.drive_context.clone();
        let (opening_cookie_names, saw_credential_field, mark, read_failed) = cell
            .handoff_job(admission.drive_context.clone(), move |process| {
                let route_key = job_route.as_str();
                let origin = job_origin.as_str();
                let current_url = time_left(deadline)
                    .and_then(|left| process.main_frame_url(route_key, left))
                    .map_err(present_refusal)?;
                let current_origin = main_frame_origin(&current_url);
                if current_origin != origin {
                    return Err(PresentRefusal::OriginMismatch { current_origin });
                }
                // Save the all-sites mark before the browser can come forward.
                let mark = signed_in
                    .record_handoff(&job_profile, &job_profile_name, origin)
                    .map_err(|_| PresentRefusal::LoginNotRecorded)?;
                let read_failed = mark.is_some()
                    && process
                        .begin_handoff_evidence(
                            route_key,
                            opening_evidence_deadline(Instant::now(), deadline),
                        )
                        .is_err();
                let opened = (|| {
                    let remaining = time_left(deadline)?;
                    let effect =
                        context
                            .admit()
                            .map_err(|_| NavigationDriveError::CommandDeadline {
                                method: "present".into(),
                                command_sent: false,
                            })?;
                    present_window(process, route_key, remaining, effect, &context)?;
                    let cookie_names =
                        process.cookie_names_for_origin(route_key, origin, time_left(deadline)?)?;
                    // This is only the quick check for returning after a login.
                    // It need not recognize a login for the privacy record to hold.
                    let credential_field = time_left(deadline)
                        .and_then(|left| process.has_credential_field(route_key, left))
                        .or_else(|error| match error {
                            NavigationDriveError::WindowClosed => Err(error),
                            _ => Ok(false),
                        })?;
                    Ok::<_, NavigationDriveError>((cookie_names, credential_field))
                })();
                match opened {
                    Ok((names, field)) => Ok((names, field, mark, read_failed)),
                    Err(error) => {
                        if let Some(mark) = mark {
                            let _ = process
                                .finish_handoff_evidence(deadline.min(handoff_close_deadline()));
                            signed_in.finish_handoff(mark, None);
                        }
                        Err(present_refusal(error))
                    }
                }
            })
            .map_err(present_refusal)??;

        let mut meta = cell.meta().map_err(|_| PresentRefusal::NoSession)?;
        if !meta.admits_calls() {
            drop(meta);
            if let Some(mark) = mark {
                self.signed_in.finish_handoff(mark, None);
            }
            return Err(PresentRefusal::NoSession);
        }
        let opened_at = clock.now();
        let expires_at = opened_at.saturating_add(Duration::from_millis(HANDOFF_DURATION_MS));
        meta.next_handoff_generation = meta.next_handoff_generation.saturating_add(1);
        let generation = meta.next_handoff_generation;
        meta.lease.renew(clock);
        meta.handoff = Some(HandoffState::Open(Handoff {
            generation,
            origin: origin.to_string(),
            opened_at,
            expires_at,
            mark,
            read_failed,
            opening_cookie_names,
            saw_credential_field,
            cookie_names_added: 0,
        }));
        admission.release_locked(&mut meta);
        drop(meta);
        cell.notify();
        Ok(PresentedHandoff {
            generation,
            expires_in_ms: HANDOFF_DURATION_MS,
        })
    }

    #[doc(hidden)]
    #[cfg(any(test, browser_fixtures))]
    pub fn expire_handoff_for_test<C: MonotonicClock>(&self, route_key: &str, clock: &C) {
        let cell = self.active_cell(route_key).unwrap().unwrap();
        let Ok(mut meta) = cell.meta() else {
            panic!("handoff metadata lock is poisoned");
        };
        let Some(HandoffState::Open(handoff)) = meta.handoff.as_mut() else {
            panic!("no open handoff to expire");
        };
        handoff.expires_at = clock.now();
    }

    pub fn resume<C: MonotonicClock>(
        &self,
        route_key: &str,
        clock: &C,
    ) -> Result<HandoffClose, ResumeRefusal> {
        self.prepare_resume(route_key, clock, handoff_close_deadline())?
            .consume()
    }

    /// Do the bounded Chrome reads before taking the call-record lock. Only
    /// consuming the resulting ending needs to share that lock with the poller.
    #[doc(hidden)]
    pub fn prepare_resume<C: MonotonicClock>(
        &self,
        route_key: &str,
        clock: &C,
        deadline: Instant,
    ) -> Result<PreparedResume, ResumeRefusal> {
        let cell = self
            .active_cell(route_key)
            .ok()
            .flatten()
            .ok_or(ResumeRefusal::NoHandoff)?;
        let mut meta = cell.meta().map_err(|_| ResumeRefusal::NoHandoff)?;
        let generation = loop {
            match meta.handoff.as_ref().ok_or(ResumeRefusal::NoHandoff)? {
                HandoffState::Open(open) => {
                    let generation = open.generation;
                    let outcome = if clock.now() >= open.expires_at {
                        HandoffOutcome::Expired
                    } else {
                        HandoffOutcome::ClosedByCaller
                    };
                    self.finish_open_handoff(&cell, meta, outcome, deadline);
                    break generation;
                }
                HandoffState::Closing(_) if meta.admits_calls() => {
                    let wait = deadline.saturating_duration_since(Instant::now());
                    if wait.is_zero() {
                        return Err(ResumeRefusal::NoHandoff);
                    }
                    meta = meta
                        .wait_timeout(&cell.wake, wait)
                        .map_err(|_| ResumeRefusal::NoHandoff)?;
                }
                HandoffState::Closing(_) => return Err(ResumeRefusal::NoHandoff),
                HandoffState::Closed(closed) => {
                    let generation = closed.handoff.generation;
                    drop(meta);
                    break generation;
                }
            }
        };
        Ok(PreparedResume { cell, generation })
    }

    pub fn human_in_control<C: MonotonicClock>(
        &self,
        route_key: &str,
        clock: &C,
    ) -> Option<HumanInControl> {
        let cell = self.active_cell(route_key).ok()??;
        let meta = cell.meta().ok()?;
        meta.handoff.as_ref()?.human(clock)
    }

    fn finish_open_handoff(
        &self,
        cell: &Arc<SessionCell>,
        mut meta: Locked<'_, SessionMeta>,
        outcome: HandoffOutcome,
        deadline: Instant,
    ) -> HandoffClose {
        let Some(HandoffState::Open(mut open)) = meta.handoff.take() else {
            unreachable!("only an open handoff can begin closing");
        };
        let mark = open.mark.take();
        let read_failed = open.read_failed;
        let closing = ClosedHandoff {
            handoff: open,
            outcome,
        };
        let result = handoff_close(&closing);
        // This transition ends the person's turn, before the final reads. Keep
        // the Fonso out until the evidence is saved; reading first would leave
        // actions at the end of the person's turn unaccounted for.
        meta.handoff = Some(HandoffState::Closing(closing));
        let mut admission = self.admit(cell, &mut meta, false);
        drop(meta);

        if let Some(mark) = mark {
            let domains = time_left(deadline).ok().and_then(|_| {
                cell.handoff_job(admission.drive_context.clone(), move |process| {
                    process.finish_handoff_evidence(deadline)
                })
                .ok()
                .and_then(Result::ok)
            });
            let live = cell.meta().is_ok_and(|meta| meta.admits_calls())
                && cell
                    .exit_probe
                    .get()
                    .is_none_or(|probe| probe.generation_matches());
            self.signed_in.finish_handoff(
                mark,
                domains.filter(|_| live && !read_failed && Instant::now() <= deadline),
            );
        }

        let mut meta = recovered(cell.meta());
        if let Some(HandoffState::Closing(closed)) = meta.handoff.take() {
            meta.handoff = Some(HandoffState::Closed(closed));
        }
        admission.release_locked(&mut meta);
        drop(meta);
        cell.notify();
        result
    }

    /// Check an open handoff for a completed login.
    ///
    /// Like `present`, the reads hold only this session's driver lock. Their
    /// result counts only if the same handoff is still open and the session
    /// still admits calls.
    pub fn poll_handoff<C: MonotonicClock>(
        &self,
        route_key: &str,
        generation: u64,
        deadline_ms: u64,
        clock: &C,
    ) -> HandoffPollResult {
        let Ok(Some(cell)) = self.active_cell(route_key) else {
            return HandoffPollResult::Gone;
        };
        let (
            mut admission,
            origin,
            opening_cookie_names,
            saw_credential_field,
            expires_in_ms,
            sampling,
        ) = {
            let Ok(mut meta) = cell.meta() else {
                return HandoffPollResult::Gone;
            };
            let handoff = match meta.handoff.as_ref() {
                Some(HandoffState::Open(handoff)) => handoff,
                Some(HandoffState::Closed(closed)) if closed.handoff.generation == generation => {
                    // Another caller may have noticed the deadline first. The
                    // poller still needs the handoff's closed result, but must
                    // not journal that result twice.
                    return HandoffPollResult::Closed(handoff_close(closed));
                }
                Some(HandoffState::Closing(closing))
                    if closing.handoff.generation == generation =>
                {
                    return HandoffPollResult::Open;
                }
                _ => return HandoffPollResult::Gone,
            };
            if handoff.generation != generation {
                return HandoffPollResult::Gone;
            }
            if clock.now() >= handoff.expires_at {
                return HandoffPollResult::Closed(self.finish_open_handoff(
                    &cell,
                    meta,
                    HandoffOutcome::Expired,
                    handoff_close_deadline(),
                ));
            }
            let origin = handoff.origin.clone();
            let opening_cookie_names = handoff.opening_cookie_names.clone();
            let saw_credential_field = handoff.saw_credential_field;
            let expires_in_ms = remaining_ms(handoff.expires_at, clock.now());
            let sampling = handoff.mark.is_some() && !handoff.read_failed;
            if !meta.admits_calls() {
                return HandoffPollResult::Gone;
            }
            if cell
                .handoff_poll_pending
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return HandoffPollResult::Open;
            }
            let admission = self.admit(&cell, &mut meta, false);
            (
                admission,
                origin,
                opening_cookie_names,
                saw_credential_field,
                expires_in_ms,
                sampling,
            )
        };

        let _pending = HandoffPollPending(&cell.handoff_poll_pending);
        let job_route = route_key.to_owned();
        let job_origin = origin.clone();
        let job_cell = Arc::downgrade(&cell);
        // A poll shares the connection with resume. Its reads get no more
        // time than resume can wait, and closing has its own deadline.
        let deadline = Instant::now()
            + Duration::from_millis(deadline_ms.min(expires_in_ms).min(HANDOFF_CLOSE_MS));
        let polled = cell.handoff_job(admission.drive_context.clone(), move |process| {
            let remaining = || -> Result<u64, NavigationDriveError> {
                let cell = job_cell.upgrade().ok_or(NavigationDriveError::Unavailable)?;
                let meta = cell.meta().map_err(|_| NavigationDriveError::StateUnavailable)?;
                if !meta.admits_calls() || !matches!(meta.handoff.as_ref(), Some(HandoffState::Open(handoff)) if handoff.generation == generation) {
                    return Err(NavigationDriveError::Unavailable);
                }
                time_left(deadline)
            };
            let names = process.cookie_names_for_origin(&job_route, &job_origin, remaining()?)?;
            let url = process.main_frame_url(&job_route, remaining()?)?;
            let fields = process.has_credential_field(&job_route, remaining()?)?;
            if sampling && remaining().is_ok() {
                // This read is independent of the quick login check. The
                // tracker remembers failures so even a later reply cannot
                // narrow a record made from incomplete evidence.
                if let Err(NavigationDriveError::WindowClosed) = process.sample_handoff_evidence(deadline) {
                    return Err(NavigationDriveError::WindowClosed);
                }
            }
            Ok::<_, NavigationDriveError>((names, url, fields))
        });

        let Ok(mut meta) = cell.meta() else {
            return HandoffPollResult::Gone;
        };
        let still_open = matches!(
            meta.handoff.as_ref(),
            Some(HandoffState::Open(handoff)) if handoff.generation == generation
        );
        if !still_open || !meta.admits_calls() {
            return match meta.handoff.as_ref() {
                Some(HandoffState::Closing(closing))
                    if closing.handoff.generation == generation =>
                {
                    HandoffPollResult::Open
                }
                Some(HandoffState::Closed(closed)) if closed.handoff.generation == generation => {
                    HandoffPollResult::Closed(handoff_close(closed))
                }
                _ => HandoffPollResult::Gone,
            };
        }
        let ending = if matches!(polled, Ok(Err(NavigationDriveError::WindowClosed))) {
            Some(HandoffOutcome::WindowClosed)
        } else if matches!(meta.handoff.as_ref(), Some(HandoffState::Open(handoff)) if clock.now() >= handoff.expires_at)
        {
            Some(HandoffOutcome::Expired)
        } else {
            None
        };
        if let Some(ending) = ending {
            admission.release_locked(&mut meta);
            return HandoffPollResult::Closed(self.finish_open_handoff(
                &cell,
                meta,
                ending,
                handoff_close_deadline(),
            ));
        }
        let Ok(Ok((current_cookie_names, main_frame_url, has_credential_field_now))) = polled
        else {
            return HandoffPollResult::Open;
        };
        let cookie_names_added = current_cookie_names
            .difference(&opening_cookie_names)
            .count();
        let observed = handoff_login_observed(
            saw_credential_field,
            has_credential_field_now,
            &opening_cookie_names,
            &current_cookie_names,
            &main_frame_url,
            &origin,
        );
        if let Some(HandoffState::Open(handoff)) = meta.handoff.as_mut() {
            handoff.saw_credential_field |= has_credential_field_now;
            handoff.cookie_names_added = cookie_names_added;
        }
        admission.release_locked(&mut meta);
        if observed {
            return HandoffPollResult::Closed(self.finish_open_handoff(
                &cell,
                meta,
                HandoffOutcome::LoginObserved,
                handoff_close_deadline(),
            ));
        }
        drop(meta);
        cell.notify();
        HandoffPollResult::Open
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[test]
    fn a_handoff_spends_one_browser_deadline_and_reserves_time_to_show_the_window() {
        let start = Instant::now();
        let present = start + Duration::from_secs(30);
        assert_eq!(remaining_handoff_ms(start, present), 30_000);

        let after_origin = start + Duration::from_secs(3);
        let evidence = opening_evidence_deadline(after_origin, present);
        assert_eq!(remaining_handoff_ms(after_origin, evidence), 10_000);
        assert_eq!(remaining_handoff_ms(evidence, present), 17_000);
        assert_eq!(
            remaining_handoff_ms(start + Duration::from_secs(29), present),
            1_000
        );

        let late_origin = start + Duration::from_secs(29);
        let evidence = opening_evidence_deadline(late_origin, present);
        assert_eq!(remaining_handoff_ms(late_origin, evidence), 500);
        assert_eq!(remaining_handoff_ms(evidence, present), 500);
        assert_eq!(remaining_handoff_ms(present, present), 0);

        let close = start + Duration::from_millis(HANDOFF_CLOSE_MS);
        assert_eq!(
            remaining_handoff_ms(start + Duration::from_millis(6_001), close),
            3_999
        );
        assert_eq!(
            remaining_handoff_ms(start + Duration::from_millis(10_000), close),
            0
        );
    }
}
