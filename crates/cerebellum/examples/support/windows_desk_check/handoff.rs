use super::{fixture, window_owner, Duration, Instant, Result, Run};
use cerebellum_windows::{
    foreground_window_number, retain_process_handle_for_image, window_at_point, InputHooks,
    RawInputEvent,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};

const LEFT_DOWN: u32 = 0x0201; // WM_LBUTTONDOWN in the low-level mouse hook.
const HANDOFF_BOUND: Duration = Duration::from_secs(90);

#[derive(Clone, Copy)]
pub(super) struct Foreground {
    hwnd: Option<u32>,
    owner: Option<(u32, u32)>,
}

impl Foreground {
    pub(super) fn observe() -> Self {
        let hwnd = foreground_window_number();
        let owner = hwnd.and_then(|number| window_owner(number).ok());
        Self { hwnd, owner }
    }

    pub(super) fn window_and_process(self) -> Option<(u32, u32)> {
        self.hwnd.zip(self.owner.map(|(pid, _)| pid))
    }

    pub(super) fn matches(self, hwnd: u32, pid: u32) -> bool {
        crate::setup::may_test_foreground((hwnd, pid), self.window_and_process())
    }

    pub(super) fn describe(self) -> String {
        let image = self.owner.and_then(|(pid, tid)| {
            let process = retain_process_handle_for_image(pid).ok()?;
            let path = process.image_path().ok()?;
            (process.wait_for_exit_signal(0).ok() == Some(false)
                && window_owner(self.hwnd?).ok() == Some((pid, tid)))
            .then_some(path)
        });
        format!(
            "observed_hwnd={:?} observed_pid={:?} observed_tid={:?} observed_image={image:?}",
            self.hwnd,
            self.owner.map(|(pid, _)| pid),
            self.owner.map(|(_, tid)| tid),
        )
    }
}

pub(super) async fn operator(
    run: &mut Run,
    child: &mut fixture::Process,
    a: u32,
    b: u32,
) -> Result<bool> {
    let pid = child.pid();
    let result = match child.handoff_prompt(a, b, Some(fixture::PromptBy::Click)) {
        Ok(()) => observe_click(run, a, pid).await,
        Err(error) => Err(error.into()),
    };
    child.handoff_prompt(a, b, None)?;
    let observed = Foreground::observe();
    let confirmed = match &result {
        Ok((checkpoint, clicked)) => {
            let confirmed = *clicked && observed.matches(a, pid);
            run.checkpoints.record(*checkpoint, confirmed);
            confirmed
        }
        Err(error) => {
            run.skip_checkpoint(
                crate::setup::Checkpoint::FixtureTitleBar,
                format_args!("{error}"),
            )?;
            false
        }
    };
    run.line(format_args!(
        "foreground setup checkpoint ended: confirmed={confirmed} result={:?} {}; no foreground call issued",
        result.as_ref().map(|(_, clicked)| clicked).map_err(|error| error.to_string()),
        observed.describe(),
    ))?;
    Ok(confirmed)
}

async fn observe_click(run: &mut Run, a: u32, pid: u32) -> Result<(usize, bool)> {
    let [left, top, right, bottom] = fixture::title_bar(a)
        .filter(|&[left, top, right, bottom]| {
            left < right
                && top < bottom
                && window_at_point(((left + right) / 2, (top + bottom) / 2)) == Some(a)
        })
        .ok_or("the owned Win32 fixture's title bar is not visible")?;
    let (observed, clicks) = mpsc::sync_channel(1);
    let armed = Arc::new(AtomicBool::new(false));
    let watching = Arc::clone(&armed);
    let hooks = InputHooks::start(None, Duration::from_secs(2), move |event| {
        if let RawInputEvent::Mouse {
            message: LEFT_DOWN,
            injected: false,
            point,
            ..
        } = event
        {
            if watching.load(Ordering::Acquire)
                && (left..right).contains(&point.0)
                && (top..bottom).contains(&point.1)
                && window_at_point(point) == Some(a)
                && window_owner(a).is_ok_and(|(p, _)| p == pid)
            {
                let _ = observed.try_send(Instant::now());
            }
        }
        false
    })?;
    armed.store(true, Ordering::Release);
    let checkpoint = run.begin_checkpoint(
        crate::setup::Checkpoint::FixtureTitleBar,
        format!(
            "Click the title bar of the large owned Win32 fixture (HWND {a}, PID {pid}) marked {:?}, then leave input alone",
            fixture::HANDOFF_BANNER,
        ),
        HANDOFF_BOUND,
    )?;
    let deadline = Instant::now() + HANDOFF_BOUND;
    let mut click = None;
    let mut confirmed = false;
    while Instant::now() < deadline {
        click = clicks.try_iter().last().or(click);
        let observed = Foreground::observe();
        if crate::setup::handoff_confirmed(
            click.map(|when| when.elapsed()),
            (a, pid),
            observed.hwnd.zip(observed.owner.map(|(owner, _)| owner)),
        ) {
            confirmed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(hooks);
    Ok((checkpoint, confirmed))
}
