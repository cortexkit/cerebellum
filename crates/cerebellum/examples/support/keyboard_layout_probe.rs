//! Two arms that need nobody at the desk: shortcuts on a French keyboard
//! layout, and keys while a menu of the scratch document is open.

use super::{attended_app_probe, read_state_outline, TextSelection};
use serde_json::{json, Value};
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const TARGET: &str = "com.apple.TextEdit";
const FRENCH: &str = "com.apple.keylayout.French";
/// Runs this program once more to change the layout, which only the main
/// thread of a process may do.
const SELECT_FLAG: &str = "--select-keyboard-layout";
const DISABLE_FLAG: &str = "--disable-keyboard-layout";
const POP_UP_MENU_LAYER: i64 = 101;
const SETTLE: Duration = Duration::from_secs(1);
const WAIT: Duration = Duration::from_secs(5);

/// The copy's side of [`SELECT_FLAG`]. Prints whether the layout was in the
/// person's input menu before, and answers `None` for any other arguments.
pub(super) fn entry(arguments: &[String]) -> Option<i32> {
    let (identifier, disable) = match arguments {
        [flag, identifier] if flag == SELECT_FLAG => (identifier, None),
        [flag, identifier, disable, other] if flag == SELECT_FLAG && disable == DISABLE_FLAG => {
            (identifier, Some(other.as_str()))
        }
        _ => return None,
    };
    let was_enabled = cerebellum_macos::keyboard_layout_is_enabled_for_probe(identifier);
    println!("{was_enabled}");
    let selected = cerebellum_macos::select_keyboard_layout_for_probe(identifier, disable);
    Some(i32::from(!selected))
}

/// Select a layout and answer whether it was enabled before.
fn select(arguments: &[&str]) -> Result<bool, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let output = std::process::Command::new(executable)
        .args(arguments)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("selecting a layout ended with {}", output.status));
    }
    Ok(output.stdout.starts_with(b"true"))
}

struct PersonLayout {
    identifier: String,
    french_was_enabled: bool,
}

/// The layout to give back, also when the arm fails, panics or is interrupted.
static PERSON_LAYOUT: Mutex<Option<PersonLayout>> = Mutex::new(None);

pub(super) fn give_layout_back() -> bool {
    let mut pending = PERSON_LAYOUT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(person) = pending.take() else {
        return true;
    };
    let mut arguments = vec![SELECT_FLAG, person.identifier.as_str()];
    if !person.french_was_enabled {
        arguments.extend([DISABLE_FLAG, FRENCH]);
    }
    let restored = select(&arguments).is_ok()
        && cerebellum_macos::keyboard_layout_identifier().as_ref() == Some(&person.identifier);
    println!(
        "RECORD keyboard layout given back: {restored} ({})",
        person.identifier
    );
    if !restored {
        eprintln!(
            "FAIL the keyboard layout is not back to {}",
            person.identifier
        );
    }
    restored
}

struct GiveLayoutBack;

impl Drop for GiveLayoutBack {
    fn drop(&mut self) {
        give_layout_back();
    }
}

/// Brings the application that was in front back when the arm ends.
struct GiveFrontBack(i32);

impl Drop for GiveFrontBack {
    fn drop(&mut self) {
        if let Ok(pid) = u32::try_from(self.0) {
            let _ = cerebellum_macos::request_frontmost(pid);
        }
    }
}

async fn until(mut holds: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < WAIT {
        if holds() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// Bring the scratch application to the front, so that keys go straight to it.
async fn front_scratch(pid: u32, person: i32) -> Option<GiveFrontBack> {
    let back = GiveFrontBack(person);
    let _ = cerebellum_macos::request_frontmost(pid);
    let front = until(|| {
        cerebellum_macos::frontmost_process_id()
            .is_some_and(|front| u32::try_from(front) == Ok(pid))
    })
    .await;
    tokio::time::sleep(SETTLE).await;
    if !front {
        eprintln!("UNMEASURABLE: the scratch application did not come to the front");
    }
    front.then_some(back)
}

fn keys(names: &[&str]) -> Value {
    json!({"target": TARGET, "keys": names})
}

struct Checks {
    failed: bool,
}

impl Checks {
    fn check(&mut self, name: &str, holds: bool, evidence: &Value) {
        println!("{} {name}: {evidence}", if holds { "PASS" } else { "FAIL" });
        self.failed |= !holds;
    }

    fn code(&self) -> i32 {
        i32::from(self.failed)
    }
}

fn refused(reply: &Value, reason: &str) -> bool {
    reply["reason"] == reason
        && reply["effect_status"] == "not_dispatched"
        && reply["posts_returned"] == 0
}

pub(super) async fn keyboard_layout<F: Future<Output = Value>>(
    pid: u32,
    person: i32,
    still_owned: impl Fn() -> bool,
    selection: impl Fn() -> Result<TextSelection, String>,
    call: impl Fn(&'static str, Value) -> F,
) -> i32 {
    let evidence = attended_app_probe::reply_evidence;
    let Some(_front) = front_scratch(pid, person).await else {
        return 2;
    };
    let _ = call(
        "computer.type",
        json!({"target": TARGET, "text": "layout probe"}),
    )
    .await;
    tokio::time::sleep(SETTLE).await;
    let whole = match selection() {
        Ok(before) if before.length == 0 && before.text_length > 0 => before.text_length,
        other => {
            eprintln!("UNMEASURABLE: need text with nothing selected: {other:?}");
            return 2;
        }
    };

    let Some(identifier) = cerebellum_macos::keyboard_layout_identifier() else {
        eprintln!("UNMEASURABLE: macOS does not name the current keyboard layout");
        return 2;
    };
    *PERSON_LAYOUT.lock().unwrap() = Some(PersonLayout {
        identifier: identifier.clone(),
        french_was_enabled: true,
    });
    let back = GiveLayoutBack;
    match select(&[SELECT_FLAG, FRENCH]) {
        Ok(was_enabled) => {
            if let Some(person) = PERSON_LAYOUT.lock().unwrap().as_mut() {
                person.french_was_enabled = was_enabled;
            }
        }
        Err(error) => {
            eprintln!("UNMEASURABLE: cannot select the French layout: {error}");
            return 2;
        }
    }
    tokio::time::sleep(SETTLE).await;
    let started = Instant::now();
    let named = cerebellum_macos::keyboard_layout_identifier();
    let identifier_ms = started.elapsed().as_secs_f64() * 1000.0;
    if named.as_deref() != Some(FRENCH) {
        eprintln!("UNMEASURABLE: this process reads {named:?} after the switch to French");
        return 2;
    }
    let started = Instant::now();
    let read = (cerebellum::keyboard_layout_reader().0)(Some(FRENCH), started + WAIT).is_some();
    println!(
        "RECORD keyboard_layout {}",
        json!({"identifier_ms": identifier_ms, "layout_read": read,
            "layout_ms": started.elapsed().as_secs_f64() * 1000.0})
    );

    let mut checks = Checks { failed: false };
    let all = call("computer.keys", keys(&["command", "a"])).await;
    let selected = until(|| selection().is_ok_and(|now| now.length == whole)).await;
    let reply = evidence(&all);
    checks.check("command+a selects everything", selected, &reply);
    checks.check("TextEdit is still running", still_owned(), &reply);

    let log_out = call("computer.keys", keys(&["command", "shift", "q"])).await;
    checks.check(
        "command+shift+q is refused",
        log_out["outcome"] == "chord_blocked" && refused(&log_out, "logout"),
        &evidence(&log_out),
    );

    // Sent only once Command-A has shown which key this layout gets: on the
    // wrong key it would be Log Out. TextEdit has no command for it.
    if checks.failed {
        eprintln!("FAIL command+shift+a was not sent, because an earlier check failed");
    } else {
        let harmless = call("computer.keys", keys(&["command", "shift", "a"])).await;
        tokio::time::sleep(SETTLE).await;
        let front = cerebellum_macos::frontmost_process_id();
        checks.check(
            "command+shift+a goes to TextEdit and logs nobody out",
            harmless["outcome"] == "delivery_unconfirmed"
                && still_owned()
                && front.is_some_and(|front| u32::try_from(front) == Ok(pid))
                && selection().is_ok_and(|now| now.text_length == whole),
            &evidence(&harmless),
        );
    }
    drop(back);
    checks.check(
        "the person's layout is back",
        PERSON_LAYOUT.lock().unwrap().is_none()
            && cerebellum_macos::keyboard_layout_identifier().as_ref() == Some(&identifier),
        &json!(cerebellum_macos::keyboard_layout_identifier()),
    );
    checks.code()
}

fn menu_shown(pid: u32) -> bool {
    cerebellum_macos::on_screen_window_layers(pid)
        .is_some_and(|layers| layers.contains(&POP_UP_MENU_LAYER))
}

pub(super) async fn menu_keys<F: Future<Output = Value>>(
    pid: u32,
    person: i32,
    still_owned: impl Fn() -> bool,
    selection: impl Fn() -> Result<TextSelection, String>,
    edit_title_highlighted: impl Fn() -> Result<bool, String>,
    call: impl Fn(&'static str, Value) -> F,
) -> i32 {
    let evidence = attended_app_probe::reply_evidence;
    let Some(_front) = front_scratch(pid, person).await else {
        return 2;
    };
    let menu_bar = call(
        "computer.read_state",
        json!({"target": TARGET, "zoom": "menubar"}),
    )
    .await;
    let outline = read_state_outline(&menu_bar).unwrap_or_default();
    let Some(edit) = attended_app_probe::control_id(outline, "menu bar item", "Edit") else {
        eprintln!(
            "UNMEASURABLE: no Edit title in the menu bar: {}",
            evidence(&menu_bar)
        );
        return 2;
    };
    let before = selection();
    if menu_shown(pid) || before.is_err() {
        eprintln!("UNMEASURABLE: need a readable document and no open menu: {before:?}");
        return 2;
    }
    let press = call(
        "computer.press_element",
        json!({"target": TARGET, "element_id": edit}),
    )
    .await;
    if !until(|| menu_shown(pid)).await {
        eprintln!(
            "UNMEASURABLE: no menu window after the press; layers {:?}, reply {}",
            cerebellum_macos::on_screen_window_layers(pid),
            evidence(&press)
        );
        let _ = call("computer.keys", keys(&["escape"])).await;
        return 2;
    }
    let started = Instant::now();
    let layers = cerebellum_macos::on_screen_window_layers(pid);
    let window_list_ms = started.elapsed().as_secs_f64() * 1000.0;
    let started = Instant::now();
    let highlighted = edit_title_highlighted();
    println!(
        "RECORD menu_keys {}",
        json!({"layers": layers, "window_list_ms": window_list_ms,
            "accessibility_answer": format!("{highlighted:?}"),
            "accessibility_ms": started.elapsed().as_secs_f64() * 1000.0})
    );

    let mut checks = Checks { failed: false };
    for key in ["left_arrow", "return"] {
        let reply = call("computer.keys", keys(&[key])).await;
        tokio::time::sleep(SETTLE).await;
        checks.check(
            &format!("{key} is refused and the Edit menu stays open"),
            refused(&reply, "menu_open")
                && menu_shown(pid)
                && edit_title_highlighted() == Ok(true)
                && still_owned(),
            &evidence(&reply),
        );
    }
    let escape = call("computer.keys", keys(&["escape"])).await;
    checks.check(
        "escape closes the menu",
        until(|| !menu_shown(pid)).await,
        &evidence(&escape),
    );
    let after = selection();
    checks.check(
        "the document is unchanged",
        matches!((&before, &after), (Ok(before), Ok(after)) if before.text_length == after.text_length),
        &json!(format!("{after:?}")),
    );
    checks.code()
}
