//! `--front-by-keys`: the rows that need the fixture in front wait for a real
//! key press from outside the program, such as Alt+Tab from a virtual
//! machine's host, instead of a click on its title bar.
//!
//! Send the keys after the line `FRONT waiting-for-key`, as often as needed,
//! until the line `FRONT in-front` or `FRONT not-reached`. Nothing here ever
//! brings the fixture forward. As after a click, only the fixture itself, once
//! it is in front, passes the foreground on to its own cover window.
//!
//! `front_keys.rs` decides which observations end the wait.

use super::{
    fixture::{Process, PromptBy},
    handoff::Foreground,
    rows::{establish_cover_foreground, wait_for_bracket_setup},
    Duration, Instant, Result, Run,
};
use crate::front_keys::{Key, KeyWait, Seen, WindowOwner};
use cerebellum_windows::{InputHooks, RawInputEvent};
use std::sync::mpsc;

pub(super) const FLAG: &str = "--front-by-keys";
/// The log line that asks for the keys. It is written alone on its line.
const WAITING: &str = "FRONT waiting-for-key";
const WAIT_BOUND: Duration = Duration::from_secs(90);

/// Show the fixture's window `a` and wait until a key press has brought it to
/// the front.
pub(super) async fn fixture_in_front(
    run: &mut Run,
    row: &str,
    child: &mut Process,
    a: u32,
    b: u32,
) -> Result<bool> {
    let owner = (a, child.pid());
    let reached = match child.handoff_prompt(a, b, Some(PromptBy::Keys)) {
        Ok(()) => wait_for_key(run, row, &[owner]).await,
        Err(error) => Err(error.into()),
    };
    child.handoff_prompt(a, b, None)?;
    Ok(reached? && Foreground::observe().matches(owner.0, owner.1))
}

/// Put the cover window in front of `a`. With `--front-by-keys`, a foreground
/// that another program has taken since is asked for again.
pub(super) async fn cover_in_front(
    run: &mut Run,
    row: &str,
    child: &mut Process,
    a: u32,
    cover: &mut Process,
    covering: u32,
) -> Result<bool> {
    if establish_cover_foreground(child, a, cover, covering).await? {
        return Ok(true);
    }
    if !run.front_by_keys {
        return Ok(false);
    }
    // The keys can choose either window. From `a`, the fixture brings its
    // cover to the front itself.
    let either = [(a, child.pid()), (covering, cover.pid())];
    Ok(wait_for_key(run, row, &either).await?
        && establish_cover_foreground(child, a, cover, covering).await?)
}

/// The console's idle time once the cover is in front and the keyboard and the
/// mouse have rested long enough for a fronting bracket: the short time in
/// which the product brings the target forward, acts, and puts the window that
/// was in front back. It doesn't start while somebody is typing or pointing.
pub(super) async fn bracket_setup(
    run: &mut Run,
    row: &str,
    child: &mut Process,
    a: u32,
    cover: &mut Process,
    covering: u32,
) -> Result<Option<u64>> {
    let idle_ms = wait_for_bracket_setup(covering, cover.pid()).await;
    let lost = !Foreground::observe().matches(covering, cover.pid());
    if idle_ms.is_none()
        && lost
        && run.front_by_keys
        && cover_in_front(run, row, child, a, cover, covering).await?
    {
        return Ok(wait_for_bracket_setup(covering, cover.pid()).await);
    }
    Ok(idle_ms)
}

async fn wait_for_key(run: &mut Run, row: &str, fixtures: &[WindowOwner]) -> Result<bool> {
    let began = Instant::now();
    let (heard, keys) = mpsc::channel();
    let hooks = InputHooks::start(None, Duration::from_secs(2), move |event| {
        if let RawInputEvent::Keyboard {
            key: code,
            up,
            injected,
            ..
        } = event
        {
            let _ = heard.send((began.elapsed(), Key { code, up, injected }));
        }
        false
    })?;
    run.line(format_args!("{WAITING}"))?;
    run.line(format_args!(
        "  {row} needs one of these windows (HWND, PID) in front: {fixtures:?}; waiting up to {} s; {}",
        WAIT_BOUND.as_secs(),
        Foreground::observe().describe()
    ))?;
    let mut wait = KeyWait::new(fixtures);
    let reached = loop {
        for (at, key) in keys.try_iter() {
            wait.key(at, key);
        }
        let at = began.elapsed();
        let front = Foreground::observe();
        match wait.observe(at, front.window_and_process()) {
            Seen::InFront => break true,
            Seen::Elsewhere => run.line(format_args!(
                "  the keys brought another window to the front: {}",
                front.describe()
            ))?,
            Seen::Waiting => (),
        }
        if at >= WAIT_BOUND {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    drop(hooks);
    run.line(format_args!(
        "FRONT {} row={row} waited_ms={} {}; no foreground call issued",
        if reached { "in-front" } else { "not-reached" },
        began.elapsed().as_millis(),
        Foreground::observe().describe()
    ))?;
    Ok(reached)
}
