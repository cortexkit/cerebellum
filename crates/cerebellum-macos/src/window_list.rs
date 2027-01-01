//! WindowServer may never reply, even to a metadata-only query.

use std::sync::{mpsc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};

const READ_TIMEOUT: Duration = Duration::from_secs(1);
static READER: Reader = Reader::new();

/// One read at a time. Others wait for it, within their own time limit.
struct Reader {
    busy: Mutex<bool>,
    freed: Condvar,
}

/// The reader's only slot, given back when this is dropped.
struct Reading(&'static Reader);

impl Drop for Reading {
    fn drop(&mut self) {
        *self.0.busy.lock().unwrap_or_else(PoisonError::into_inner) = false;
        self.0.freed.notify_one();
    }
}

impl Reader {
    const fn new() -> Self {
        Self {
            busy: Mutex::new(false),
            freed: Condvar::new(),
        }
    }

    fn read<T: Send + 'static>(
        &'static self,
        read: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let deadline = Instant::now() + READ_TIMEOUT;
        let busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut busy, _) = self
            .freed
            .wait_timeout_while(busy, READ_TIMEOUT, |busy| *busy)
            .unwrap_or_else(PoisonError::into_inner);
        if *busy {
            return None;
        }
        *busy = true;
        drop(busy);
        // The helper owns the slot even after the caller times out. A stuck
        // server can therefore strand only one reader, not one per caller.
        let reading = Reading(self);
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("window-list-read".into())
            .spawn(move || {
                let result = read();
                drop(reading);
                let _ = send.send(result);
            })
            .ok()?;
        receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
            .flatten()
    }
}

type Dictionary = CFDictionary<CFString, CFType>;

pub(super) struct WindowList<'a>(&'a CFArray<Dictionary>);

pub(super) struct Window<'a>(&'a Dictionary);

impl<'a> WindowList<'a> {
    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = Window<'a>> + ExactSizeIterator {
        let array = self.0;
        (0..array.len()).map(move |index| {
            // SAFETY: the index is in bounds and the copied list is immutable.
            Window(unsafe { array.get_unchecked(index as isize) })
        })
    }
}

impl Window<'_> {
    pub(super) fn number(&self, key: &'static str) -> Option<f64> {
        number(self.0, key)
    }

    pub(super) fn integer(&self, key: &'static str) -> Option<i64> {
        self.0
            .get(&CFString::from_static_str(key))?
            .downcast::<CFNumber>()
            .ok()?
            .as_i64()
    }

    pub(super) fn owner_name(&self) -> Option<String> {
        self.0
            .get(&CFString::from_static_str("kCGWindowOwnerName"))?
            .downcast::<CFString>()
            .ok()
            .map(|name| name.to_string())
    }

    pub(super) fn is_on_screen(&self) -> Option<bool> {
        Some(
            self.0
                .get(&CFString::from_static_str("kCGWindowIsOnscreen"))?
                .downcast_ref::<CFBoolean>()?
                .as_bool(),
        )
    }

    pub(super) fn bounds(&self) -> Option<[f64; 4]> {
        let dictionary = self.bounds_dictionary()?;
        Some([
            number(&dictionary, "X")?,
            number(&dictionary, "Y")?,
            number(&dictionary, "Width")?,
            number(&dictionary, "Height")?,
        ])
    }

    #[cfg(feature = "desk-probe")]
    pub(super) fn size(&self) -> Option<[f64; 2]> {
        let dictionary = self.bounds_dictionary()?;
        Some([
            number(&dictionary, "Width")?,
            number(&dictionary, "Height")?,
        ])
    }

    fn bounds_dictionary(&self) -> Option<CFRetained<Dictionary>> {
        let dictionary = self
            .0
            .get(&CFString::from_static_str("kCGWindowBounds"))?
            .downcast::<CFDictionary>()
            .ok()?;
        // SAFETY: CoreGraphics documents window bounds as a string-keyed dictionary.
        Some(unsafe { CFRetained::cast_unchecked(dictionary) })
    }
}

fn number(dictionary: &Dictionary, key: &'static str) -> Option<f64> {
    dictionary
        .get(&CFString::from_static_str(key))?
        .downcast::<CFNumber>()
        .ok()?
        .as_f64()
}

/// Copy the list and project only the requested fields on the helper. The
/// projection can borrow the list but can return only owned data.
pub(super) fn read<T: Send + 'static>(
    options: CGWindowListOption,
    relative_to: u32,
    project: impl FnOnce(WindowList<'_>) -> Option<T> + Send + 'static,
) -> Option<T> {
    READER.read(move || {
        objc2::rc::autoreleasepool(|_| {
            let windows = CGWindowListCopyWindowInfo(options, relative_to)?;
            // SAFETY: CoreGraphics documents the list as string-keyed dictionaries.
            let windows = unsafe { windows.cast_unchecked() };
            project(WindowList(windows))
        })
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn a_stalled_read_times_out_without_giving_up_its_worker_slot() {
        static READER: Reader = Reader::new();
        thread_local! {
            // Dropping the sender on thread exit proves the worker released its slot.
            static EXIT: Cell<Option<mpsc::Sender<()>>> = const { Cell::new(None) };
        }
        let (entered, started) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (exit, exited) = mpsc::channel();
        let start = Instant::now();
        assert_eq!(
            READER.read(move || {
                EXIT.set(Some(exit));
                entered.send(()).unwrap();
                blocked.recv().ok()?;
                Some(1)
            }),
            None
        );
        assert!(start.elapsed() >= READ_TIMEOUT);
        assert!(start.elapsed() < READ_TIMEOUT * 2);
        started
            .try_recv()
            .expect("the worker is blocked in the read");

        let (second, attempted) = mpsc::channel();
        let start = Instant::now();
        assert_eq!(
            READER.read(move || {
                second.send(()).unwrap();
                Some(2)
            }),
            None
        );
        assert!(start.elapsed() < READ_TIMEOUT * 2);
        assert_eq!(attempted.try_recv(), Err(mpsc::TryRecvError::Disconnected));

        release.send(()).unwrap();
        assert_eq!(
            exited.recv_timeout(READ_TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(READER.read(|| Some(3)), Some(3));
    }

    #[test]
    fn a_second_caller_waits_for_the_read_that_is_running() {
        static READER: Reader = Reader::new();
        let (entered, started) = mpsc::channel();
        let (release, blocked) = mpsc::channel::<()>();
        let first = std::thread::spawn(move || {
            READER.read(move || {
                entered.send(()).unwrap();
                blocked.recv().ok()?;
                Some(1)
            })
        });
        started.recv().unwrap();
        let second = std::thread::spawn(|| READER.read(|| Some(2)));
        std::thread::sleep(READ_TIMEOUT / 20);
        assert!(!second.is_finished(), "it must not fail while it can wait");
        release.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Some(1));
        assert_eq!(second.join().unwrap(), Some(2));
    }

    fn fake_list() -> CFRetained<CFArray<Dictionary>> {
        fn fields(fields: &[(&str, &CFType)]) -> CFRetained<Dictionary> {
            let keys: Vec<_> = fields
                .iter()
                .map(|(key, _)| CFString::from_str(key))
                .collect();
            let keys: Vec<_> = keys.iter().map(|key| &**key).collect();
            let values: Vec<_> = fields.iter().map(|(_, value)| *value).collect();
            CFDictionary::from_slices(&keys, &values)
        }

        let bounds = fields(&[
            ("X", &CFNumber::new_f64(-15.5)),
            ("Y", &CFNumber::new_f64(3.0)),
            ("Width", &CFNumber::new_f64(640.0)),
            ("Height", &CFNumber::new_f64(480.0)),
        ]);
        let front = fields(&[
            ("kCGWindowOwnerPID", &CFNumber::new_i64(42)),
            ("kCGWindowOwnerName", &CFString::from_static_str("Example")),
            ("kCGWindowNumber", &CFNumber::new_i64(71)),
            ("kCGWindowBounds", &bounds),
            ("kCGWindowIsOnscreen", CFBoolean::new(true)),
        ]);
        let back = fields(&[
            ("kCGWindowNumber", &CFNumber::new_i64(19)),
            (
                "kCGWindowBounds",
                &CFString::from_static_str("not a rectangle"),
            ),
        ]);
        CFArray::from_objects(&[&*front, &*back])
    }

    #[derive(Debug, PartialEq)]
    struct PlainWindow {
        id: Option<f64>,
        pid: Option<i64>,
        owner: Option<String>,
        bounds: Option<[f64; 4]>,
        on_screen: Option<bool>,
    }

    fn project_fake_list() -> Vec<PlainWindow> {
        let list = fake_list();
        WindowList(&list)
            .iter()
            .map(|w| PlainWindow {
                id: w.number("kCGWindowNumber"),
                pid: w.integer("kCGWindowOwnerPID"),
                owner: w.owner_name(),
                bounds: w.bounds(),
                on_screen: w.is_on_screen(),
            })
            .collect()
    }

    #[test]
    fn window_fields_cross_the_thread_in_order_as_owned_rust_data() {
        static READER: Reader = Reader::new();
        assert_eq!(
            READER.read(|| Some(project_fake_list())),
            Some(vec![
                PlainWindow {
                    id: Some(71.0),
                    pid: Some(42),
                    owner: Some("Example".into()),
                    bounds: Some([-15.5, 3.0, 640.0, 480.0]),
                    on_screen: Some(true),
                },
                PlainWindow {
                    id: Some(19.0),
                    pid: None,
                    owner: None,
                    bounds: None,
                    on_screen: None
                },
            ])
        );
    }

    #[test]
    #[ignore = "measurement: latency of a direct and a bounded read, with CoreFoundation only"]
    fn compare_direct_and_bounded_read_cost() {
        static READER: Reader = Reader::new();
        const READS: u32 = 500;
        fn average(read: impl Fn() -> Vec<PlainWindow>) -> Duration {
            let start = Instant::now();
            for _ in 0..READS {
                std::hint::black_box(read());
            }
            start.elapsed() / READS
        }
        let direct = average(project_fake_list);
        let bounded = average(|| READER.read(|| Some(project_fake_list())).unwrap());
        println!(
            "Synthetic window list, mean of {READS} reads: direct {direct:?}, bounded {bounded:?}"
        );
    }
}
