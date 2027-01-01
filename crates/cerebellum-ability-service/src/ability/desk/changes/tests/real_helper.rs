//! Whole runs against the code of the real desk helper. Only EventKit and
//! Contacts are replaced, by stores in memory.

use std::os::unix::net::UnixStream;

use cerebellum_ability::helper_server::{Server, SystemClock, UnixTransport};
use cerebellum_ability_pim::synthetic::{
    Calendar, Contact, Contents, Event, Group, Reminder, World, ON_MY_MAC,
};

use super::*;

struct RealHelper(World);

impl Launcher for RealHelper {
    fn start<'a>(
        &'a self,
        _: UnitKind,
        _: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async {
            let (host, helper) = UnixStream::pair()?;
            let world = self.0.clone();
            let transport = UnixTransport::new(helper)?;
            std::thread::spawn(move || {
                Server::new(
                    transport,
                    SystemClock,
                    "build".into(),
                    move || world.open_desk_store(),
                    || Some(()),
                    |_, ()| true,
                )
                .serve()
            });
            host.set_nonblocking(true)?;
            let host = tokio::net::UnixStream::from_std(host)?;
            Ok(Box::new(HelperProcess(Some(host))) as Box<dyn Process>)
        })
    }
}

/// The person's own items, most of them in the account that the run uses.
fn contents() -> Contents {
    let place = |id: &str, account: &str| Calendar {
        id: id.into(),
        name: "Home".into(),
        account: account.into(),
        read_only: false,
    };
    let places = || vec![place("mine", ON_MY_MAC), place("synced", "iCloud")];
    let start = NOW_MS / 1000 + 90_000;
    Contents {
        calendars: places(),
        events: vec![Event {
            id: "meeting".into(),
            series: "meeting".into(),
            calendar: "mine".into(),
            title: "Meeting".into(),
            start,
            end: start + 3600,
            ..Default::default()
        }],
        lists: places(),
        reminders: vec![Reminder {
            id: "milk".into(),
            list: "mine".into(),
            title: "Buy milk".into(),
            ..Default::default()
        }],
        accounts: vec![
            ("icloud".into(), "iCloud".into()),
            ("local".into(), ON_MY_MAC.into()),
        ],
        groups: vec![Group {
            id: "family".into(),
            name: "Family".into(),
            account: "local".into(),
        }],
        contacts: vec![Contact {
            id: "ada".into(),
            account: "local".into(),
            groups: vec!["family".into()],
            given_name: "Ada".into(),
            ..Default::default()
        }],
    }
}

#[tokio::test]
async fn a_whole_run_leaves_the_stores_as_they_were() {
    let world = World::new(contents());
    let driver = driver(Arc::new(RealHelper(world.clone())));
    let (result, out) = run_arm(&driver, &["changes"]).await;
    assert_eq!(result, Ok(()), "{out}");
    assert_eq!(world.contents(), contents());
    let tokens = TOKENS.into_iter();
    let changes: usize = tokens.map(|token| steps(token, NAME, NOW_MS).len()).sum();
    assert_eq!(out.matches(": done id=").count(), changes, "{out}");
    // Besides the changes, three places are created and removed.
    assert_eq!(world.saves(), changes + 6);
}

/// Makes the save after this many printed lines fail.
struct FailsAfter {
    lines: usize,
    world: World,
    out: Vec<u8>,
}

impl Write for FailsAfter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.out.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        // The run flushes after each line and before it goes on.
        if self.out.iter().filter(|&&byte| byte == b'\n').count() == self.lines {
            let not_writable = ("CNErrorDomain", 206);
            self.world
                .before_next_save(Box::new(move |_| Err(not_writable)));
        }
        Ok(())
    }
}

#[tokio::test]
async fn after_any_failed_save_the_run_cleans_up_or_says_what_is_left() {
    for token in TOKENS {
        // One line announces the place, one confirms it, and each change has
        // one. The save after the last of them is the removal.
        let last = steps(token, NAME, NOW_MS).len() + 2;
        for lines in 1..=last {
            let world = World::new(contents());
            let driver = driver(Arc::new(RealHelper(world.clone())));
            let mut out = FailsAfter {
                lines,
                world: world.clone(),
                out: Vec::new(),
            };
            let arm = Arm::Changes(Some(token));
            let result = driver.execute(arm, &mut out, NOW_MS).await;
            let out = String::from_utf8(out.out).unwrap();
            assert_eq!(result, Err("changes check failed"), "{lines}: {out}");
            assert_eq!(world.contents() == contents(), lines != last, "{out}");
            // A place whose creation failed may still exist, for all the
            // helper knows.
            let left = lines == 1 || lines == last;
            assert_eq!(out.contains("NOT REMOVED"), left, "{lines}: {out}");
            assert!(!left || out.contains("CNErrorDomain/206"), "{out}");
        }
    }
}
