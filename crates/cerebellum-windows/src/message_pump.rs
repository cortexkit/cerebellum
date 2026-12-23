//! The message loop of a thread that only answers Windows' callbacks.
//!
//! Windows calls a low-level hook while its thread asks for messages. A loop
//! that sleeps between two looks therefore holds up every key press and mouse
//! move of the session, the person's and ours, by the length of its sleep. This
//! one waits until there is something to do.

use std::io;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    System::Threading::{CreateEventW, SetEvent, INFINITE},
    UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, MSG, MWMO_INPUTAVAILABLE,
        PM_REMOVE, QS_ALLINPUT, WM_QUIT,
    },
};

/// Ends the loop of [`run`], whether or not a message ever comes.
pub(crate) struct Stop(usize);

impl Stop {
    pub(crate) fn new() -> io::Result<Arc<Self>> {
        // SAFETY: Null attributes and name create a private event with manual reset.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) } as usize;
        if event == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Arc::new(Self(event)))
    }

    fn handle(&self) -> HANDLE {
        self.0 as HANDLE
    }

    pub(crate) fn set(&self) {
        // SAFETY: The event stays open for as long as `self`.
        unsafe { SetEvent(self.handle()) };
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        // SAFETY: This closes the owned event once.
        unsafe { CloseHandle(self.handle()) };
    }
}

/// Dispatch this thread's messages, hooks and window events until `stop` is set.
pub(crate) fn run(stop: &Stop) {
    let event = stop.handle();
    let mut message = MSG::default();
    loop {
        // SAFETY: The pointer refers to one event that `stop` keeps open.
        let ready = unsafe {
            MsgWaitForMultipleObjectsEx(1, &event, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if ready != WAIT_OBJECT_0 + 1 {
            break;
        }
        // SAFETY: The writable buffer receives a message from this thread's queue.
        if unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if message.message == WM_QUIT {
                break;
            }
            // SAFETY: Dispatch the unmodified queued message.
            unsafe { DispatchMessageW(&message) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use windows_sys::core::w;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, SendMessageW, HWND_MESSAGE, WM_NULL,
    };

    const LONG: Duration = Duration::from_secs(10);

    /// Run the pump on a thread that owns a window, and call `with` with both.
    fn with_pump<T>(with: impl FnOnce(usize, &Stop, &mpsc::Receiver<()>) -> T) -> T {
        let stop = Stop::new().unwrap();
        let stopping = Arc::clone(&stop);
        let (window, started) = mpsc::channel();
        let (ended, end) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            // SAFETY: The static names are terminated, and the message-only
            // window lives on this thread until the thread ends.
            let own = unsafe {
                CreateWindowExW(
                    0,
                    w!("STATIC"),
                    w!(""),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            window.send(own as usize).unwrap();
            run(&stopping);
            ended.send(()).unwrap();
        });
        let result = with(started.recv_timeout(LONG).unwrap(), &stop, &end);
        stop.set();
        thread.join().unwrap();
        result
    }

    #[test]
    fn a_quiet_pump_ends_when_it_is_told_to() {
        with_pump(|_, stop, end| {
            assert!(end.recv_timeout(Duration::from_millis(50)).is_err());
            stop.set();
            end.recv_timeout(LONG)
                .expect("the pump must end without a message");
        });
    }

    #[test]
    fn events_that_come_one_after_the_other_are_not_held_up() {
        // Windows gives a hook the events of one SendInput call as it gives a
        // window the messages of another thread: the next one only after this
        // one was answered. Thirty-two characters are 65 events: a press and a
        // release for each, and a marker at the end. A pause of a millisecond
        // before each event would add up to at least 65 milliseconds.
        const EVENTS: u32 = 65;
        with_pump(|window, _, _| {
            assert_ne!(window, 0);
            // The quickest of a few rounds, because a busy machine can stop
            // either thread at any time.
            let quickest = (0..10)
                .map(|_| {
                    let began = Instant::now();
                    for _ in 0..EVENTS {
                        // SAFETY: The window belongs to the running pump, and
                        // this message carries no pointer.
                        unsafe { SendMessageW(window as _, WM_NULL, 0, 0) };
                    }
                    began.elapsed()
                })
                .min()
                .unwrap();
            assert!(
                quickest < Duration::from_millis(EVENTS.into()),
                "{EVENTS} events took {quickest:?}"
            );
        });
    }
}
