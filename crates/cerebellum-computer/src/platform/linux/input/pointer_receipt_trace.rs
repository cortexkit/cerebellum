//! Diagnostics confined to the native GTK pointer receipt test.

use std::cell::RefCell;

use super::{Echo, Error, InputDrainError, InputReading, RawInput};

thread_local! {
    static OBSERVATIONS: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

pub(in crate::platform::linux) fn capture<T>(release: impl FnOnce() -> T) -> (T, Vec<String>) {
    OBSERVATIONS.with_borrow_mut(|slot| assert!(slot.replace(Vec::new()).is_none()));
    let result = release();
    let observations = OBSERVATIONS.with_borrow_mut(|slot| slot.take().unwrap());
    (result, observations)
}

pub(super) fn record_stop(result: &Result<(), Error>) {
    OBSERVATIONS.with_borrow_mut(|slot| {
        if let Some(lines) = slot {
            lines.push(format!("RECORD stop: {result:?}"));
        }
    });
}

pub(super) fn drain(
    echo: Option<Echo>,
    pointer: u16,
    result: Option<&Result<Vec<InputReading>, InputDrainError>>,
) {
    let Some(Echo {
        raw: RawInput::Button(button, false),
        ..
    }) = echo
    else {
        return;
    };
    OBSERVATIONS.with_borrow_mut(|slot| {
        let Some(lines) = slot else { return };
        let readings = match result {
            None => {
                lines.push("seat not live before echo drain".into());
                return;
            }
            Some(Err(error)) => {
                lines.push(format!("observer drain failed before echo matching: {error:?}"));
                return;
            }
            Some(Ok(readings)) => readings,
        };
        let releases: Vec<_> = readings.iter().filter_map(|reading| match *reading {
            InputReading::Raw(source, RawInput::Button(detail, false), time) => Some((source, detail, time)),
            _ => None,
        }).collect();
        let matched = releases.iter().any(|&(source, detail, _)| source == pointer && detail == button);
        lines.push(format!(
            "XI2 release echo matched={matched}; expected source={pointer} button={button}; raw releases (source, button, time)={releases:?}"
        ));
    });
}
