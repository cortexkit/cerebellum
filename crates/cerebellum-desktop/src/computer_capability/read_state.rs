use super::*;
use cerebellum_computer::app_state::image::release_window_image;
use cerebellum_computer::app_state::render::{render_state_bounded, MAX_STATE_TEXT_BYTES};
use cerebellum_computer::app_state::source::ReadLimitsHit;
use cerebellum_computer::platform::ProcessGrant;

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
use cerebellum_linux::desk_trace as read_state_desk_trace;
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
use cerebellum_windows::desk_trace as read_state_desk_trace;

#[cfg(any(
    test,
    desktop_fixtures,
    feature = "desk-probe",
    macos_picture_text_reviewed
))]
pub(crate) mod picture_text;
#[cfg(any(test, desktop_fixtures))]
pub(crate) use picture_text::PictureTextWorkerTest;

fn partial_read_note(limits: ReadLimitsHit, unreadable: usize) -> String {
    fn count(number: usize) -> String {
        if number >= 1000 {
            format!("{},{:03}", count(number / 1000), number % 1000)
        } else {
            number.to_string()
        }
    }

    let mut reasons = Vec::new();
    if let Some(elements) = limits.elements {
        reasons.push(format!("stopped at the {}-element limit", count(elements)));
    }
    if let Some(depth) = limits.depth {
        reasons.push(format!("stopped at depth {}", count(depth)));
    }
    if limits.time {
        reasons.push("ran out of time".into());
    }
    if unreadable != 0 {
        let part = if unreadable == 1 { "part" } else { "parts" };
        reasons.push(format!("{} {part} couldn't be read", count(unreadable)));
    }
    if reasons.is_empty() {
        String::new()
    } else {
        format!(
            "Partial read: {}. Something not shown may still exist; zoom into a container or filter to read it.\n",
            reasons.join("; ")
        )
    }
}

fn spawn_read_state_worker<T: Send + 'static>(
    read: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    // Keep platform observations under the request's trace after switching threads.
    #[cfg(all(
        any(target_os = "linux", all(windows, debug_assertions)),
        feature = "desk-probe"
    ))]
    let read = read_state_desk_trace::carry(read);
    tokio::task::spawn_blocking(read)
}

#[cfg(all(
    test,
    any(windows, target_os = "linux"),
    feature = "desk-probe",
    debug_assertions
))]
#[tokio::test]
async fn desk_read_state_worker_keeps_the_request_trace() {
    let trace = read_state_desk_trace::Trace::default();
    let value = trace
        .scope("computer.read_state", async {
            spawn_read_state_worker(|| {
                #[cfg(windows)]
                let step = read_state_desk_trace::Step::start("fixture.worker");
                #[cfg(target_os = "linux")]
                let step = read_state_desk_trace::Step::start("fixture.worker", "read_state");
                step.result(Ok::<_, ()>(42))
            })
            .await
            .unwrap()
            .unwrap()
        })
        .await;
    assert_eq!(value, 42);
    let (_, events) = trace.drain();
    assert_eq!(events.len(), 1, "the worker's trace event was lost");
    let event = events[0].to_string();
    assert!(
        event.starts_with("trace computer.read_state") && event.contains("fixture.worker"),
        "{event}"
    );
}

#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
fn trace_windows_focus_reply(reply: &Value) {
    let focused = reply["focused_element_id"].as_str();
    // The header can name a focused ID whose numbered row was not rendered.
    let numbered_row = focused.is_some_and(|id| {
        reply[STATE_TEXT_FIELD].as_str().is_some_and(|text| {
            text.lines().skip(1).any(|line| {
                line.trim_start()
                    .split_once(' ')
                    .is_some_and(|(first, _)| first == id)
            })
        })
    });
    cerebellum_windows::desk_note!(
        "uia.focus.reply",
        "focused_id={focused:?} numbered_row_in_state_text={numbered_row}"
    );
}

#[cfg(all(test, windows, feature = "desk-probe", debug_assertions))]
mod windows_focus_trace_tests {
    use super::*;

    #[test]
    fn windows_focus_trace_distinguishes_a_numbered_row_from_a_header_only_id() {
        let trace = cerebellum_windows::desk_trace::Trace::default();
        for (reply, expected) in [
            (
                json!({"focused_element_id": "fs28", "state_text": "Edge · focused fs28\n  fs28 text area\n"}),
                "focused_id=Some(\"fs28\") numbered_row_in_state_text=true",
            ),
            (
                json!({"focused_element_id": "fs28", "state_text": "Edge · focused fs28\n  fs280 text area\n"}),
                "focused_id=Some(\"fs28\") numbered_row_in_state_text=false",
            ),
            (
                json!({"state_text": "Edge\n  fs28 text area\n"}),
                "focused_id=None numbered_row_in_state_text=false",
            ),
        ] {
            trace.observe("computer.read_state", || trace_windows_focus_reply(&reply));
            let (omitted, events) = trace.drain();
            assert_eq!(omitted, 0);
            assert_eq!(events.len(), 1);
            let line = events[0].to_string();
            assert!(
                line.contains(": uia.focus.reply ") && line.ends_with(expected),
                "{line}"
            );
        }
    }
}

pub enum ReadBackend<B> {
    Legacy(LegacyReadBackend<B>),
    #[cfg(target_os = "linux")]
    Linux(LinuxReadBackend),
}

pub struct LegacyReadBackend<B> {
    backend: B,
    #[cfg(any(test, desktop_fixtures))]
    synthetic_capture: Option<picture_text::SyntheticCapture>,
}

#[cfg(any(test, desktop_fixtures))]
pub fn synthetic_legacy_read_backend<B>(
    backend: B,
    capture: picture_text::SyntheticCapture,
) -> ReadBackend<B> {
    ReadBackend::Legacy(LegacyReadBackend {
        backend,
        synthetic_capture: Some(capture),
    })
}

struct TreeRead {
    raw: Result<RawAppState, StateReadFailure>,
    seen: Option<SeenMarks>,
    #[cfg(any(
        test,
        desktop_fixtures,
        feature = "desk-probe",
        macos_picture_text_reviewed
    ))]
    retained_window_number: Option<u32>,
}

fn read_opening_menus(
    _leave: cerebellum_computer::dispatch::MayAct,
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    element: Option<&ElementHandle>,
) -> Result<RawAppState, StateReadFailure> {
    if let Some(element) = element {
        source
            .read_element_state(grant, element, ReadBounds::default(), true)
            .map_err(zoom_read_failure)
    } else {
        source
            .read_app_state_expanding_menus(grant, ReadBounds::default())
            .map_err(StateReadFailure::Application)
    }
}

fn zoom_read_failure(error: ElementReadError) -> StateReadFailure {
    match error {
        ElementReadError::Gone => StateReadFailure::ZoomGone,
        ElementReadError::Unreadable => StateReadFailure::ZoomUnreadable,
    }
}

#[cfg(target_os = "linux")]
pub struct LinuxReadBackend {
    backend: cerebellum_computer::platform::linux::picture::Backend,
    #[cfg(any(test, desktop_fixtures))]
    front_test: Option<std::sync::Arc<super::linux::PictureFrontTest>>,
}

#[cfg(target_os = "linux")]
impl LinuxReadBackend {
    fn finish(
        &mut self,
        pending: cerebellum_computer::capture::PendingVisionWindowFrame,
    ) -> Result<cerebellum_computer::app_state::image::WindowImageCapture, ImageUnavailable> {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(test) = &self.front_test {
            (test.before_encode)();
        }
        self.backend.finish(pending)
    }
}

impl<B, D> ComputerPlane<B, D>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    /// Read the named application's state as a text tree, numbering its
    /// elements for this conversation, with one image of its frontmost window
    /// when asked for.
    ///
    /// The read resets the diff baseline that later actions report against.
    /// Filters narrow what is shown, never what is read, so the baseline
    /// always covers everything the read reached.
    pub(super) async fn serve_read_state<C: MonotonicClock>(
        &self,
        arguments: &Value,
        context: ServeContext<'_, C>,
        make_backend: impl FnOnce(&cerebellum_computer::platform::ProcessGrant) -> B,
    ) -> Value {
        let mut parsed = match parse_read_state_request(arguments) {
            Ok(parsed) => parsed,
            Err(refusal) => return refusal,
        };
        let linux_read = self.uses_linux_semantics();
        if !linux_read {
            parsed.target = match self
                .resolve_expected_target_name(&parsed.target, &context.consent)
                .await
            {
                Ok(bundle_identity) => bundle_identity,
                Err(refusal) => return refusal,
            };
        }
        let ServeContext {
            cancel,
            grantee: _,
            identity,
            apps: app_services,
            consent,
            clock: _,
            now_ms,
        } = context;
        let (grant, admission) = match self
            .admit_app(app_services, &parsed.target, &consent, &cancel)
            .await
        {
            Ok(admitted) => admitted,
            Err(AppRefusal::Consent(ConsentRefusal::Cancelled)) => {
                return json!({"outcome": "cancelled"})
            }
            Err(refusal) => return refusal.reply(&parsed.target),
        };
        if let Some(locked) = self.locked_after_wait(admission.waited, &admission) {
            return locked;
        }
        let work = quarantine::CallWork::current();
        work.note_app(&grant.bundle_identity);
        if let Some(mut busy) = work.bind(&self.serializer.quarantine, &grant).await {
            crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut busy);
            return busy;
        }
        // Foreground mode brings the application to the front before it is
        // read. A front that stops for a reason the person or the platform
        // caused falls back to an unfronted read; one that stops because the
        // call is ending reads nothing at all.
        let foreground = if linux_read {
            None
        } else {
            self.front_for_foreground(
                fronting::FrontCall {
                    grant: &grant,
                    consent: &consent,
                    cancel: &cancel,
                    app_services,
                    conversation_key: &identity.conversation_key,
                    input_follows: false,
                },
                &identity.witness,
            )
            .await
        };
        if let Some(stop) = foreground.and_then(|front| front.stop) {
            if fronting::stop_ends_call(stop) {
                let mut reply = if stop == cerebellum_computer::dispatch::FrontingStop::Cancelled {
                    json!({"outcome": "cancelled"})
                } else {
                    quarantine::stopped_before_dispatch_reply()
                };
                if let Some(front) = foreground {
                    front.fronting.apply(&mut reply);
                }
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                return reply;
            }
        }
        let fronting_admission = self.fronting_admission(&consent, false);
        let bring_to_front = !linux_read
            && parsed.include_image
            && parsed.bring_to_front
            && fronting_admission.mode == cerebellum_core::config::AppUse::Background;
        if !B::BACKGROUND_WINDOW_PICTURE
            && bring_to_front
            && fronting_admission.may_front_image().is_ok()
        {
            if let Some(mut refusal) = self
                .refuse_if_person_changed(
                    app_services,
                    &identity.conversation_key,
                    &grant,
                    person::ActsOn::NamedElement,
                )
                .await
            {
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut refusal);
                return refusal;
            }
        }
        let sessions = app_services.app_state_sessions().clone();
        let conversation_key = identity.conversation_key.clone();

        // An id from another application, another process generation or
        // another conversation names nothing here; refused before reading so
        // the caller learns it at once.
        let zoom = parsed.zoom.as_deref().map(Zoom::parse);
        let zoom_element = if let Some(Zoom::Element(zoomed)) = zoom {
            match sessions.resolve(&conversation_key, zoomed) {
                ElementResolution::Live {
                    handle,
                    bundle_identity,
                    pid,
                    process_generation,
                } if bundle_identity == grant.bundle_identity
                    && pid == grant.pid
                    && process_generation == grant.process_generation_evidence =>
                {
                    Some((zoomed.to_owned(), handle))
                }
                ElementResolution::PreviousRun => {
                    let mut reply = element_actions::previous_run_reply();
                    crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                    return reply;
                }
                _ => {
                    let mut reply = stale_zoom_reply();
                    crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                    return reply;
                }
            }
        } else {
            None
        };

        // Screen Recording serves only the optional image, never the tree.
        // Do not construct a capture backend when the startup reading was not
        // live: a later grant still requires restarting cerebellum.
        let image_permission_live = self
            .permissions
            .startup_report()
            .state(cerebellum_computer::platform::PermissionService::ScreenRecording)
            == PermissionLiveness::Live;
        #[cfg(any(test, desktop_fixtures))]
        let (
            test_now,
            test_sleep,
            synthetic_capture,
            picture_job,
            prepare_test_background,
            test_restore_inline,
        ) = crate::computer_capability::picture_slot::PICTURE_TEXT_TEST
            .try_with(|fixture| {
                (
                    fixture.now.clone(),
                    fixture.sleep.clone(),
                    fixture.capture.take().map(|capture| {
                        picture_text::SyntheticCapture(capture, fixture.job.recorder.clone())
                    }),
                    Some(fixture.job.clone()),
                    fixture.prepare_background,
                    fixture.restore_inline,
                )
            })
            .unwrap_or_default();
        let source = self.app_state_source.clone();
        let read_grant = grant.clone();
        let expand_menus =
            sessions.zoom_expands_menus(&conversation_key, &grant, parsed.zoom.as_deref());
        #[cfg(any(
            test,
            desktop_fixtures,
            feature = "desk-probe",
            macos_picture_text_reviewed
        ))]
        let picture_route = !expand_menus
            && picture_text::route_allows_picture_text(&parsed, linux_read, image_permission_live);
        #[cfg(any(
            test,
            desktop_fixtures,
            feature = "desk-probe",
            macos_picture_text_reviewed
        ))]
        let read_cancel = cancel.clone();
        let read_zoom_element = zoom_element.clone();
        let read_work = work.clone();
        let witness = identity.witness.clone();
        let check_permission = cerebellum_permissions::grant_enforcement::commit_checker();
        let read = spawn_read_state_worker(move || {
            let _ax = read_work.bound_ax();
            if !read_work.process_live(&read_grant) || read_work.must_end() {
                return None;
            }
            // Read before the tree, so a change the person makes while the
            // tree is read shows up at the next action rather than passing
            // as something this read showed.
            let seen = SeenMarks::read(source.as_ref(), &read_grant);
            // A window that shows only its own buttons is usually a WebKit
            // page still being built: wait once and read that window again.
            // The wait is skipped when it would run past the call's work
            // deadline; the re-reads together are held to the tree read's
            // allowance and to that deadline. Runs on the tree as read: the
            // full tree for a full read, the zoomed subtree for a zoomed
            // read, in both cases before any filter narrows what is shown,
            // so a narrowed read gets the same recovery as a full one.
            #[cfg(any(test, desktop_fixtures))]
            let now = || match &test_now {
                Some(now) => now(),
                None => std::time::Instant::now(),
            };
            #[cfg(not(any(test, desktop_fixtures)))]
            let now = std::time::Instant::now;
            #[cfg(any(test, desktop_fixtures))]
            let sleep = |delay| match &test_sleep {
                Some(sleep) => sleep(delay),
                None => std::thread::sleep(delay),
            };
            #[cfg(not(any(test, desktop_fixtures)))]
            let sleep = std::thread::sleep;
            #[cfg(any(
                test,
                desktop_fixtures,
                feature = "desk-probe",
                macos_picture_text_reviewed
            ))]
            let mut retained_window_number = None;
            let reread_shell = |raw: &mut RawAppState| {
                let timing = RereadTiming {
                    phase: std::time::Duration::from_millis(
                        crate::computer_capability::budgets::AX_TREE_PHASE_MS,
                    ),
                    now: &now,
                    call_end: read_work.deadline(),
                };
                #[cfg(any(
                    test,
                    desktop_fixtures,
                    feature = "desk-probe",
                    macos_picture_text_reviewed
                ))]
                if picture_route {
                    retained_window_number = picture_text::reread_numbered_shell(
                        raw,
                        source.as_ref(),
                        &read_grant,
                        timing,
                        &read_work,
                        &read_cancel,
                        sleep,
                    );
                    return;
                }
                raw.reread_shell_windows(source.as_ref(), &read_grant, timing, |delay| {
                    if read_work.must_end() || now() + delay >= read_work.deadline() {
                        return false;
                    }
                    sleep(delay);
                    !read_work.must_end()
                });
            };
            #[cfg(any(
                test,
                desktop_fixtures,
                feature = "desk-probe",
                macos_picture_text_reviewed
            ))]
            let mut reread_shell = reread_shell;
            let read = |element: Option<&ElementHandle>| {
                if expand_menus {
                    // Expanding menus presses them. Check at the point where a
                    // zoom or full read first asks the app to open a menu.
                    let leave =
                        read_work.may_act(Some(&read_grant), &witness, &check_permission)?;
                    let effect = read_work.begin_effect();
                    let read = read_opening_menus(leave, source.as_ref(), &read_grant, element);
                    read_work.effect_returned(effect);
                    Some(read)
                } else if let Some(element) = element {
                    Some(
                        source
                            .read_element_state(&read_grant, element, ReadBounds::default(), false)
                            .map_err(zoom_read_failure),
                    )
                } else {
                    Some(
                        source
                            .read_app_state(&read_grant, ReadBounds::default())
                            .map_err(StateReadFailure::Application),
                    )
                }
            };
            let raw = if let Some((_, element)) = read_zoom_element {
                match source.element_facts(&element) {
                    Ok(facts) if facts.pid.is_none_or(|pid| pid == read_grant.pid) => {
                        read(Some(&element))?.map(|mut zoomed| {
                            // A zoom into a window whose page is still building
                            // re-reads like a full read; any other zoomed
                            // subtree is no shell window, so this is free.
                            reread_shell(&mut zoomed);
                            zoomed
                        })
                    }
                    Ok(_) | Err(ElementActionError::Gone) => Err(StateReadFailure::ZoomGone),
                    Err(_) => Err(StateReadFailure::ZoomUnreadable),
                }
            } else {
                read(None)?.map(|mut raw| {
                    reread_shell(&mut raw);
                    raw
                })
            };
            Some(TreeRead {
                raw,
                seen: Some(seen),
                #[cfg(any(
                    test,
                    desktop_fixtures,
                    feature = "desk-probe",
                    macos_picture_text_reviewed
                ))]
                retained_window_number,
            })
        })
        .await
        .unwrap_or(Some(TreeRead {
            raw: Err(StateReadFailure::Application(AppStateReadError::Unreadable)),
            seen: None,
            #[cfg(any(
                test,
                desktop_fixtures,
                feature = "desk-probe",
                macos_picture_text_reviewed
            ))]
            retained_window_number: None,
        }));
        let Some(read) = read else {
            return quarantine::stopped_before_dispatch_reply();
        };
        #[cfg(any(
            test,
            desktop_fixtures,
            feature = "desk-probe",
            macos_picture_text_reviewed
        ))]
        let retained_window_number = read.retained_window_number;
        let TreeRead { raw, seen, .. } = read;
        // Before the read becomes what this conversation was shown: an
        // interface the lock hid would read as an app with nothing in it, and
        // later replies would report their changes against that.
        let raw = if work.screen_locked() {
            Err(StateReadFailure::Application(AppStateReadError::Unreadable))
        } else {
            raw
        };
        let mut raw = match raw {
            Ok(raw) => raw,
            #[cfg(target_os = "linux")]
            Err(error) if self.linux_session.is_some() => {
                let session = self.linux_session.as_ref().expect("Linux semantic session");
                let reason = session
                    .verify_bound(&grant)
                    .await
                    .err()
                    .unwrap_or(match error {
                        StateReadFailure::ZoomGone
                        | StateReadFailure::Application(AppStateReadError::TargetGone) => {
                            "stale_reference"
                        }
                        _ => "accessibility_tree_unavailable",
                    });
                let mut reply = super::linux::semantic_read_refusal(reason);
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                return reply;
            }
            Err(StateReadFailure::Application(AppStateReadError::TargetGone)) => {
                let mut reply = json!({
                    "outcome": "not_running",
                    "bundle_identity": parsed.target,
                    "remedy": "the application quit while it was being read; start it and read again",
                });
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                return reply;
            }
            Err(StateReadFailure::Application(error)) => {
                let mut reply = if work.screen_locked() {
                    screen_locked_reply()
                } else {
                    unreadable_application_reply(error)
                };
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                return reply;
            }
            Err(StateReadFailure::ZoomGone) => {
                let mut reply = stale_zoom_reply();
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                return reply;
            }
            Err(StateReadFailure::ZoomUnreadable) => RawAppState {
                roots: Vec::new(),
                focused: None,
                unreadable_subtrees: 1,
                limits_hit: Default::default(),
            },
        };
        if let Some((_, element)) = &zoom_element {
            match raw.roots.first() {
                Some(root)
                    if raw.roots.len() == 1 && root.handle.same_element(element.as_ref()) => {}
                Some(_) => {
                    let mut reply = stale_zoom_reply();
                    crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                    return reply;
                }
                None if raw.is_complete() => {
                    let mut reply = stale_zoom_reply();
                    crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                    return reply;
                }
                None => raw.unreadable_subtrees = raw.unreadable_subtrees.max(1),
            }
        }
        // The picture is scheduled after the read. A zoom or one unambiguous
        // filter match names the element being read; otherwise focus remains
        // the best available target. Geometry and window-follow work stays off
        // the read's reply path.
        let unpopulated = raw.mark_unpopulated_content();
        let observed = if let Some((element_id, _)) = &zoom_element {
            sessions.observe_zoomed_subtree(&conversation_key, &grant, element_id, &raw)
        } else {
            sessions.observe(&conversation_key, &grant, &raw)
        };
        let focused = raw.focused.clone();
        let zoomed = zoom_element.as_ref().map(|(_, element)| element.clone());
        let filtered = if zoomed.is_none()
            && (!parsed.role_filter.is_empty() || parsed.text_filter.is_some())
        {
            single_filter_match(
                &observed.roots,
                &StateRequest {
                    zoom,
                    roles: &parsed.role_filter,
                    text: parsed.text_filter.as_deref(),
                },
            )
            .and_then(|node| node.element_id.as_deref())
            .and_then(|element_id| {
                match sessions.resolve(&conversation_key, element_id) {
                    ElementResolution::Live {
                        handle,
                        bundle_identity,
                        pid,
                        process_generation,
                    } if bundle_identity == grant.bundle_identity
                        && pid == grant.pid
                        && process_generation == grant.process_generation_evidence =>
                    {
                        Some(handle)
                    }
                    _ => None,
                }
            })
        } else {
            None
        };
        let app_name = app_services.application_name(&grant);
        // A read of one element (a zoom or a single filter match) previews
        // that element's window; any other read previews the application's
        // frontmost window.
        let window = if zoomed.is_some() || filtered.is_some() {
            cursor::WindowChoice::Element
        } else {
            cursor::WindowChoice::Frontmost
        };
        self.badges(app_name.clone())
            .schedule(
                cursor::Identity::current(identity.agent_project_id.clone()),
                cerebellum_computer::cursor::CursorKind::Reading,
                grant.clone(),
                cursor::ReadAim {
                    preferred: read_cursor_target(zoomed, filtered, focused.clone()),
                    focused,
                },
                None,
                window,
            )
            .wait_for_placement()
            .await;
        let partial = partial_read_note(
            raw.limits_hit,
            raw.unreadable_subtrees
                .saturating_sub(unpopulated.unreadable_covered),
        );
        let mut rendered = render_state_bounded(
            &StateHeader {
                app_name: &app_name,
                focused_element_id: observed.focused_element_id.as_deref(),
            },
            &observed.roots,
            &StateRequest {
                zoom,
                roles: &parsed.role_filter,
                text: parsed.text_filter.as_deref(),
            },
            MAX_STATE_TEXT_BYTES - partial.len(),
        );
        if !partial.is_empty() {
            let header_end = rendered.text.find('\n').map_or(0, |end| end + 1);
            rendered.text.insert_str(header_end, &partial);
        }
        // An application that is not the active one has no key window and no
        // main window, so controls that act on a window find no target and
        // read as disabled. Said once, and only when this reply shows a
        // disabled element, since otherwise the sentence explains nothing
        // the caller sees. It uses the same frontmost reading the keystroke
        // rows use; when that reading fails, nothing is said.
        if rendered.shows_disabled {
            if let Some(sentence) =
                background_app_sentence(&app_name, self.app_state_source.frontmost_pid(), &grant)
            {
                rendered.text.push_str(&sentence);
            }
        }
        if unpopulated.shells > 0 {
            rendered.text.push_str("Accessibility content incomplete: a window or web area exposes only an empty shell; it may still be loading. Read again.\n");
        }
        // The partial-read header already explains other gaps. Only suggest
        // that the page may still be loading when the read found a shell.
        if !rendered.filter_matched
            && (!parsed.role_filter.is_empty() || parsed.text_filter.is_some())
            && unpopulated.shells > 0
        {
            rendered
                .text
                .push_str("no matches; the page content isn't readable yet.\n");
        }
        if !rendered.zoom_found {
            if !observed.complete && matches!(zoom, Some(Zoom::Element(_))) {
                // An incomplete read cannot prove that a previously live element is gone.
                rendered.text.push_str(
                    "That part couldn't be read this time; read the state again without zoom, then try again.\n",
                );
            } else {
                let mut reply = stale_zoom_reply();
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                return reply;
            }
        }

        let mut reply = json!({
            "outcome": "completed",
            STATE_TEXT_FIELD: rendered.text,
            "unreadable_subtrees": observed.unreadable_subtrees,
        });
        fn has_window(nodes: &[cerebellum_computer::app_state::source::RawElement]) -> bool {
            nodes
                .iter()
                .any(|node| node.role.as_deref() == Some("AXWindow") || has_window(&node.children))
        }
        if raw.is_complete() && !has_window(&raw.roots) && parsed.zoom.is_none() {
            if let Some(text) = reply[STATE_TEXT_FIELD].as_str() {
                reply[STATE_TEXT_FIELD] =
                    json!(format!("{text}\nThis application has no open window.\n"));
            }
        }
        if let Some(focused) = observed.focused_element_id {
            reply["focused_element_id"] = json!(focused);
        }
        #[cfg(all(windows, feature = "desk-probe", debug_assertions))]
        if cerebellum_windows::desk_trace::Context::capture().is_some() {
            trace_windows_focus_reply(&reply);
        }
        if let Some(truncation) = rendered.truncation {
            reply["truncation"] = json!({
                "reason": truncation.reason.as_str(),
                "omitted_elements": truncation.omitted_elements,
            });
        }
        fn count_elements(nodes: &[cerebellum_computer::app_state::source::RawElement]) -> usize {
            nodes
                .iter()
                .map(|node| 1 + count_elements(&node.children))
                .sum()
        }
        work.note_items_read(count_elements(&raw.roots));
        // Foreground mode uses its ordinary one-way front. Only background
        // mode temporarily brings an app forward for its picture and restores.
        let mut image_hooks = None;
        let mut image_fronting = None;
        #[cfg(target_os = "linux")]
        let linux_backend =
            if let Some(session) = self.linux_session.as_ref().filter(|_| parsed.include_image) {
                let backend = Box::pin(session.picture_backend()).await;
                if parsed.bring_to_front
                    && backend.can_capture()
                    && fronting_admission.may_front_image().is_ok()
                    && linux_observer_live((self.make_synthetic_driver)().input_observer_liveness())
                {
                    let call = fronting::FrontCall {
                        grant: &grant,
                        consent: &consent,
                        cancel: &cancel,
                        app_services,
                        conversation_key: &conversation_key,
                        input_follows: false,
                    };
                    if let Ok(parts) = self.prepare_image_front(call, &admission).await {
                        image_hooks = Some(fronting::CellHooks::picture(parts));
                    }
                }
                Some(ReadBackend::Linux(LinuxReadBackend {
                    backend,
                    #[cfg(any(test, desktop_fixtures))]
                    front_test: session.picture_front_for_test.clone(),
                }))
            } else {
                None
            };
        let background_picture = (!linux_read
            && B::BACKGROUND_WINDOW_PICTURE
            && parsed.include_image
            && image_permission_live)
            .then(|| {
                use std::time::{Duration, Instant};
                let phase_end = Instant::now()
                    + Duration::from_millis(crate::computer_capability::budgets::CAPTURE_IMAGE_MS);
                let end = phase_end.min(work.deadline());
                let fallback = bring_to_front.then(|| {
                    fronting_admission.may_front_image_with_release(self.fronting_bracket_admitted)
                });
                read_image_background::PicturePlan::new(end, fallback)
            });
        #[cfg(windows)]
        let background_picture = if let Some(mut picture) = background_picture {
            if bring_to_front
                && work.terminal.is_some()
                && fronting_admission
                    .may_front_image_with_release(self.fronting_bracket_admitted)
                    .is_ok()
            {
                let call = fronting::FrontCall {
                    grant: &grant,
                    consent: &consent,
                    cancel: &cancel,
                    app_services,
                    conversation_key: &conversation_key,
                    input_follows: false,
                };
                picture.prepare(self.prepare_windows_image_front(call, &admission).await);
            }
            Some(picture)
        } else {
            None
        };
        #[cfg(any(test, desktop_fixtures))]
        let background_picture = if let Some(mut picture) = background_picture {
            // Exercise the actual front, capture and restore sequence with a
            // synthetic driver when Windows picture preparation is unavailable.
            if prepare_test_background && bring_to_front && !cfg!(windows) {
                let call = fronting::FrontCall {
                    grant: &grant,
                    consent: &consent,
                    cancel: &cancel,
                    app_services,
                    conversation_key: &conversation_key,
                    input_follows: false,
                };
                picture.prepare(Box::pin(self.prepare_image_front(call, &admission)).await);
            }
            Some(picture)
        } else {
            None
        };
        if !B::BACKGROUND_WINDOW_PICTURE
            && bring_to_front
            && image_permission_live
            && fronting_admission.may_front_image().is_ok()
        {
            let call = fronting::FrontCall {
                grant: &grant,
                consent: &consent,
                cancel: &cancel,
                app_services,
                conversation_key: &conversation_key,
                input_follows: false,
            };
            match self.prepare_image_front(call, &admission).await {
                Ok(parts) => {
                    let hooks = fronting::CellHooks::picture(parts);
                    let gate = work.gate();
                    let admission = admission.clone();
                    hooks.allow_second_front(fronting::SecondFront::retaking(
                        self.fronting_lock.clone(),
                        Arc::clone(&self.held_input),
                        move || gate.begin_mutation() && admission.commit(),
                    ));
                    image_hooks = Some(hooks);
                }
                Err(prepared) => {
                    if let Some(change) = prepared.change {
                        let mut refusal =
                            element_actions::state_changed_by_person_reply(&app_name, change);
                        crate::computer_capability::hidden_apps::decorate_grant(
                            &admission,
                            &mut refusal,
                        );
                        return refusal;
                    }
                    image_fronting = Some(fronting::Fronting::stopped(
                        fronting_admission.mode,
                        fronting::Purpose::NeedsFront,
                        prepared.stop,
                    ));
                }
            }
        }
        #[cfg(any(test, desktop_fixtures))]
        if test_restore_inline {
            if let Some(hooks) = &image_hooks {
                hooks.restore_inline_for_test();
            }
        }
        let backend = (!linux_read && parsed.include_image && image_permission_live).then(|| {
            ReadBackend::Legacy(LegacyReadBackend {
                backend: make_backend(&grant),
                #[cfg(any(test, desktop_fixtures))]
                synthetic_capture,
            })
        });
        #[cfg(target_os = "linux")]
        let backend = linux_backend.or(backend);
        #[cfg(any(
            test,
            desktop_fixtures,
            feature = "desk-probe",
            macos_picture_text_reviewed
        ))]
        let mut picture_to_supplement = None;
        #[cfg(any(
            test,
            desktop_fixtures,
            feature = "desk-probe",
            macos_picture_text_reviewed
        ))]
        let capture_cancel = cancel.clone();
        #[cfg(not(any(
            test,
            desktop_fixtures,
            feature = "desk-probe",
            macos_picture_text_reviewed
        )))]
        let capture_cancel = cancel;
        if std::time::Instant::now() >= work.dispatch_deadline() {
            let mut reply = quarantine::stopped_before_dispatch_reply();
            crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
            return reply;
        }
        match self
            .read_window_image(
                &grant,
                &identity.witness,
                backend,
                ImageReadPlan {
                    bring_to_front,
                    cancel: Some(capture_cancel),
                    now_ms,
                    gate: None,
                    hooks: image_hooks.clone(),
                    background_picture,
                },
            )
            .await
        {
            Ok((Some(image), _, fronting, background_fronting))
                if !work.must_end()
                    && cerebellum_permissions::grant_enforcement::commit_current() =>
            {
                image_fronting = background_fronting.or(image_fronting);
                if let Some(fronting) = &fronting {
                    reply["image_fronting"] = json!(fronting);
                }
                let registered = RegisteredImage {
                    bundle_identity: grant.bundle_identity.clone(),
                    pid: grant.pid,
                    process_generation: grant.process_generation_evidence.clone(),
                    width_px: image.width_px,
                    height_px: image.height_px,
                    mapping: image.mapping,
                };
                // The captured window is remembered with the image, so a
                // coordinate action can refuse a point that lands in another
                // window. A window id that is not a window-server number is
                // not remembered, and such an image refuses every coordinate
                // action rather than acting on an unconfirmed window.
                let window_number = image.window_id.parse::<u32>().ok().filter(|&id| id != 0);
                let image_id = match window_number {
                    Some(window_number) => sessions.register_framed_window_image(
                        &conversation_key,
                        registered,
                        window_number,
                        image.window_frame,
                    ),
                    None => sessions.register_image(&conversation_key, registered),
                };
                reply["image"] = json!({
                    "image_id": image_id,
                    "mime": "image/jpeg",
                    "data_b64": cerebellum_core::serde_base64::encode(&image.jpeg),
                    "width_px": image.width_px,
                    "height_px": image.height_px,
                });
                #[cfg(any(
                    test,
                    desktop_fixtures,
                    feature = "desk-probe",
                    macos_picture_text_reviewed
                ))]
                {
                    picture_to_supplement = Some((image, image_id, background_fronting));
                }
            }
            Ok((None, Some((reason, detail, note)), fronting, background_fronting)) => {
                if let Some(note) = note {
                    crate::computer_capability::picture_slot::withheld_picture_note(note);
                }
                image_fronting = background_fronting.or(image_fronting);
                reply["image_unavailable"] = json!({"reason": reason.as_str()});
                if let Some(detail) = detail {
                    reply["image_unavailable"]["detail"] = detail;
                }
                if let Some(fronting) = fronting {
                    reply["image_fronting"] = json!(fronting);
                }
            }
            Ok((None, None, _, _)) => {
                if parsed.include_image && !image_permission_live {
                    reply["image_unavailable"] = json!({
                        "reason": ImageUnavailable::ScreenRecordingNotLive.as_str(),
                    });
                }
            }
            Ok((Some(_), _, _, _)) | Err(ImageUnavailable::CaptureFailed) => {
                reply["image_unavailable"] = json!({"reason": "capture_failed"});
            }
            Err(reason) => {
                reply["image_unavailable"] = json!({"reason": reason.as_str()});
            }
        }
        #[cfg(any(
            test,
            desktop_fixtures,
            feature = "desk-probe",
            macos_picture_text_reviewed
        ))]
        let mut picture_hook_end = None;
        if let Some(hooks) = &image_hooks {
            let end = hooks.end();
            image_fronting = Some(fronting::hooked_fronting(
                fronting_admission.mode,
                fronting::Purpose::NeedsFront,
                &end,
            ));
            #[cfg(any(
                test,
                desktop_fixtures,
                feature = "desk-probe",
                macos_picture_text_reviewed
            ))]
            {
                picture_hook_end = Some(end);
            }
        }
        if linux_read && parsed.bring_to_front && reply.get("image_fronting").is_none() {
            reply["image_fronting"] = json!({
                "attempted": false, "restored": false, "longest_fronted_interval_ms": 0,
                "reason": "fronting_unavailable",
            });
        }
        let fronting = image_fronting.or(foreground.map(|front| front.fronting));
        if let Some(fronting) = fronting {
            fronting.apply(&mut reply);
        }
        // Bringing the app forward for the picture proves only that the app
        // switched, not which focus or window changes that switch caused. So
        // keep the person-activity baseline (focus, window and input time)
        // sampled before the tree was read: a baseline sampled after the
        // picture would hide changes or input this reply never showed.
        if let Some(seen) = seen {
            sessions.remember_seen(&conversation_key, &grant, seen);
        }
        if !work.must_end() && cerebellum_permissions::grant_enforcement::commit_current() {
            activity::observation_seen(&identity.witness);
        }
        crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
        #[cfg(any(
            test,
            desktop_fixtures,
            feature = "desk-probe",
            macos_picture_text_reviewed
        ))]
        if let (Some((image, image_id, background_fronting)), Some(number)) =
            (picture_to_supplement, retained_window_number)
        {
            // A one-way foreground switch owes no restore. A temporary
            // switch needs proof from the hooks, not from the reply summary.
            if picture_text::released_picture_is_eligible(
                &image,
                number,
                picture_hook_end.as_ref(),
                background_fronting,
            ) {
                Box::pin(picture_text::supplement_released_picture(
                    &image,
                    image_id,
                    work.dispatch_deadline(),
                    work.terminal.as_ref(),
                    &cancel,
                    #[cfg(any(test, desktop_fixtures))]
                    picture_job,
                ))
                .await;
            }
        }
        // Recognition can take long enough for the screen to lock or the
        // grant to be taken back after the ordinary picture was assembled.
        if reply.get("image").is_some()
            && (work.must_end() || !cerebellum_permissions::grant_enforcement::commit_current())
        {
            reply.as_object_mut().unwrap().remove("image");
            reply["image_unavailable"] = json!({"reason": "capture_failed"});
            #[cfg(any(
                test,
                desktop_fixtures,
                feature = "desk-probe",
                macos_picture_text_reviewed
            ))]
            let _ = crate::computer_capability::picture_slot::PICTURE_TEXT
                .try_with(|slot| slot.supplement.take());
        }
        reply
    }

    /// Capture one verified window, then use the JPEG frame's dimensions for the reply.
    pub(crate) async fn read_window_image(
        &self,
        grant: &ProcessGrant,
        witness: &cerebellum_core::dispatch_witness::DispatchWitness,
        backend: Option<ReadBackend<B>>,
        image_plan: ImageReadPlan,
    ) -> Result<
        (
            Option<ReleasedImage>,
            Option<(ImageUnavailable, Option<Value>, Option<&'static str>)>,
            Option<ImageFronting>,
            Option<fronting::Fronting>,
        ),
        ImageUnavailable,
    > {
        let Some(backend) = backend else {
            return Ok((None, None, None, None));
        };
        let grant = grant.clone();
        let witness = witness.clone();
        let check_permission = cerebellum_permissions::grant_enforcement::commit_checker();
        let freshness = self.image_freshness_source.clone();
        let make_driver = self.make_synthetic_driver.clone();
        let own_input = self.own_input.clone();
        let input_source = self.app_state_source.clone();
        let work = quarantine::CallWork::current();
        let mut image_plan = image_plan;
        image_plan.gate = Some(work.gate());
        #[cfg(all(windows, feature = "desk-probe"))]
        let image_phase = super::probe_observations::take_windows_image_phase();
        tokio::task::spawn_blocking(move || {
            let _ax = work.bound_ax();
            if work.must_end() || std::time::Instant::now() >= work.dispatch_deadline() {
                return Err(ImageUnavailable::CaptureFailed);
            }
            let trace = read_image::ImageReadTrace {
                fronting: Default::default(),
                withholding: std::cell::Cell::new(None),
                fronting_bound_ms: std::cell::Cell::new(None),
                background_fronting: std::cell::Cell::new(None),
            };
            let capture = || {
                if work.must_end() || !check_permission() {
                    return Err(ImageUnavailable::CaptureFailed);
                }
                activity::observation_seen(&witness);
                #[cfg(not(target_os = "linux"))]
                let ReadBackend::Legacy(legacy) = backend;
                #[cfg(target_os = "linux")]
                let legacy = match backend {
                    ReadBackend::Legacy(legacy) => legacy,
                    ReadBackend::Linux(backend) => {
                        return capture_linux_image(
                            backend,
                            &mut make_driver(),
                            &grant,
                            &image_plan,
                            &trace,
                            &work,
                            || {
                                let posting = own_input.begin_posting(person::last_input_instant(
                                    input_source.as_ref(),
                                ));
                                work.publish_posting(&own_input, &posting);
                                let own_input = own_input.clone();
                                move || own_input.end_posting(posting)
                            },
                        );
                    }
                };
                // Substitute pixels without skipping the checks for release.
                #[cfg(any(test, desktop_fixtures))]
                if let Some(picture_text::SyntheticCapture(capture, recorder)) =
                    legacy.synthetic_capture
                {
                    recorder
                        .captures
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Ok(capture);
                }
                let backend = legacy.backend;
                if let Some(plan) = &image_plan.background_picture {
                    #[cfg(all(windows, feature = "desk-probe"))]
                    let began = image_phase.as_ref().map(|_| std::time::Instant::now());
                    let captured = read_image_background::capture(
                        backend,
                        &grant,
                        plan,
                        image_plan.cancel.clone(),
                        image_plan.gate.clone(),
                        &trace,
                        make_driver.as_ref(),
                    );
                    #[cfg(all(windows, feature = "desk-probe"))]
                    if let Some((observed, began)) = image_phase.zip(began) {
                        let _ = observed.send(began.elapsed());
                    }
                    return captured;
                }
                // The observed bracket posts a heartbeat, just as keys does;
                // do not mistake that input for the person's next action.
                let mut posting = image_plan.hooks.as_ref().map(|_| {
                    let posting =
                        own_input.begin_posting(person::last_input_instant(input_source.as_ref()));
                    work.publish_posting(&own_input, &posting);
                    posting
                });
                let captured = read_image::capture(
                    backend,
                    &mut make_driver(),
                    freshness.as_ref(),
                    &grant,
                    &image_plan,
                    &trace,
                    &mut || {
                        if let Some(posting) = posting.take() {
                            own_input.end_posting(posting);
                        }
                    },
                );
                if let Some(posting) = posting {
                    own_input.end_posting(posting);
                }
                captured
            };
            let image = capture().and_then(|pixels| {
                if work.must_end() || !work.process_live(&grant) {
                    return Err(ImageUnavailable::CaptureFailed);
                }
                release_window_image(
                    pixels,
                    grant.pid,
                    cerebellum_core::reply_notes::IMAGE_HANDLE_MAX_BYTES,
                )
            });
            let fronting = trace.fronting.into_inner();
            let background_fronting = trace.background_fronting.get();
            Ok(match image {
                Ok(image) => (Some(image), None, fronting, background_fronting),
                Err(reason) => {
                    let withheld = match reason {
                        ImageUnavailable::FrontingBoundExceeded => None,
                        _ => image_withholding::record(reason, trace.withholding.get()),
                    };
                    let detail = match reason {
                        ImageUnavailable::FrontingBoundExceeded => trace
                            .fronting_bound_ms
                            .get()
                            .map(|bound_ms| json!({"bound_ms": bound_ms})),
                        _ => withheld.map(image_withholding::ImageWithholding::detail),
                    };
                    let note = withheld.and_then(image_withholding::ImageWithholding::note);
                    (
                        None,
                        Some((reason, detail, note)),
                        fronting,
                        background_fronting,
                    )
                }
            })
        })
        .await
        .unwrap_or(Err(ImageUnavailable::CaptureFailed))
    }
}

#[cfg(target_os = "linux")]
fn linux_observer_live(live: cerebellum_computer::platform::InputObserverLiveness) -> bool {
    live.session_tap_live && live.raw_hid_live && live.self_echo_filter_live
}

#[cfg(target_os = "linux")]
fn capture_linux_image<D: PlatformDriver, F: FnOnce()>(
    mut backend: LinuxReadBackend,
    driver: &mut D,
    grant: &cerebellum_computer::platform::ProcessGrant,
    plan: &ImageReadPlan,
    trace: &read_image::ImageReadTrace,
    work: &quarantine::CallWork,
    begin_posting: impl FnOnce() -> F,
) -> Result<cerebellum_computer::app_state::image::WindowImageCapture, ImageUnavailable> {
    use cerebellum_computer::dispatch::{BracketStop, RestoreStatus};
    use cerebellum_computer::platform::linux::picture::unavailable;
    use std::time::{Duration, Instant};

    let capture_end = work.deadline().min(
        Instant::now()
            + Duration::from_millis(crate::computer_capability::budgets::CAPTURE_IMAGE_MS),
    );
    let make_fence =
        |hooks: Option<fronting::CellHooks>| -> cerebellum_computer::capture::AcquisitionFence {
            let cancel = plan.cancel.clone();
            let gate = plan.gate.clone();
            std::sync::Arc::new(move || {
                Instant::now() < capture_end
                    && !cancel.as_ref().is_some_and(|cancel| cancel.is_cancelled())
                    && !gate.as_ref().is_some_and(|gate| gate.stopped())
                    && hooks
                        .as_ref()
                        .is_none_or(|hooks| hooks.picture_may_acquire())
            })
        };
    let capture_without_front = |backend: &mut LinuxReadBackend| {
        let pending = backend
            .backend
            .select_and_acquire(grant, plan.now_ms, &make_fence(None))
            .map_err(unavailable);
        backend.finish(pending?)
    };
    let Some(hooks) = plan.hooks.as_ref().filter(|_| {
        backend.backend.can_capture() && linux_observer_live(driver.input_observer_liveness())
    }) else {
        return capture_without_front(&mut backend);
    };
    if plan
        .gate
        .as_ref()
        .is_some_and(|gate| !gate.begin_mutation())
    {
        return Err(ImageUnavailable::FrontingUnavailable);
    }
    if !driver.accept_fronted_dispatch_hooks(fronting::boxed_hooks(hooks)) {
        return capture_without_front(&mut backend);
    }
    let bound = crate::computer_capability::budgets::FRONTING_BRACKET_MS;
    trace.fronting_bound_ms.set(Some(bound));
    let fence = make_fence(Some(hooks.clone()));
    let mut captured = Err(ImageUnavailable::FrontingUnavailable);
    let end_posting = begin_posting();
    let report = driver.read_fronted(
        grant,
        bound,
        &|| {
            plan.cancel
                .as_ref()
                .is_some_and(|cancel| cancel.is_cancelled())
                || plan.gate.as_ref().is_some_and(|gate| gate.stopped())
        },
        &mut || {
            let Some(_lock_hold) = hooks.hold_lock_for_read() else {
                return;
            };
            if !fence() {
                captured = Err(ImageUnavailable::FrontingBoundExceeded);
                return;
            }
            captured = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                backend
                    .backend
                    .select_and_acquire(grant, plan.now_ms, &fence)
            }))
            .map_err(|_| ImageUnavailable::CaptureFailed)
            .and_then(|result| result.map_err(unavailable));
            if !fence() {
                captured = Err(ImageUnavailable::FrontingBoundExceeded);
            }
        },
    );
    end_posting();
    let report = report.map_err(|_| ImageUnavailable::FrontingUnavailable)?;
    trace.fronting.set(Some(ImageFronting::from(&report)));
    if matches!(report.restore, RestoreStatus::Failed { .. }) {
        return Err(ImageUnavailable::RestoreFailed);
    }
    if hooks.cutoff_fired()
        || report.restore_started_by_cutoff
        || report.longest_fronted_interval_ms > bound
        || report.stop == Some(BracketStop::BoundExceeded)
    {
        return Err(ImageUnavailable::FrontingBoundExceeded);
    }
    if !report.held(bound) {
        return Err(ImageUnavailable::FrontingUnavailable);
    }
    let pending = captured?;
    // read_fronted has completed the restore; the encoder only sees the
    // captured bytes, never the now-background window.
    backend.finish(pending)
}
