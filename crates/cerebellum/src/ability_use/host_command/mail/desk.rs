//! Feature-gated, attended Mail check. No daemon services or journals are opened.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::{fs::MetadataExt, fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

use cerebellum_ability::app_command::address_parts;

#[cfg(not(test))]
use super::{native::Native, *};
#[cfg(not(test))]
use crate::mail_handoffs::{Registry, Signal};
#[cfg(not(test))]
use cerebellum_ability::app_command::{decode, AppCommand, CommandArgs};
#[cfg(not(test))]
use std::{env, io::Write};

#[cfg(test)]
use self::tests::{draft_probe, env, owner, scratch_root, send_probe};

const ROOT: &str = "/tmp/cereb-desk";

fn private_dir(path: &Path, uid: u32, owner: &impl Fn(&Path, &fs::Metadata) -> u32) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_dir() && meta.mode() & 0o7777 == 0o700 && owner(path, &meta) == uid
    })
}

fn approved(approval: Option<OsString>) -> bool {
    approval.as_deref() == Some(OsStr::new("1"))
}

fn scratch_ready(
    scratch: Option<OsString>,
    root: &Path,
    uid: u32,
    owner: &impl Fn(&Path, &fs::Metadata) -> u32,
) -> bool {
    let Some(scratch) = scratch.map(PathBuf::from) else {
        return false;
    };
    let Ok(relative) = scratch.strip_prefix(root) else {
        return false;
    };
    let mut at = root.to_path_buf();
    !relative.as_os_str().is_empty()
        && private_dir(root, uid, owner)
        && relative.components().all(|component| {
            let Component::Normal(name) = component else {
                return false;
            };
            at.push(name);
            private_dir(&at, uid, owner)
        })
}

struct Args {
    from: String,
    send_to: Option<String>,
}

impl Args {
    fn read_from(args: impl IntoIterator<Item = OsString>) -> Option<Self> {
        let mut args = args.into_iter();
        let mut from = None;
        let mut send_to = None;
        while let Some(flag) = args.next() {
            let target = match flag.to_str()? {
                "--from" if from.is_none() => &mut from,
                "--send-to" if send_to.is_none() => &mut send_to,
                _ => return None,
            };
            let value = args.next()?.into_string().ok()?;
            address_parts(&value)?;
            *target = Some(value);
        }
        Some(Self {
            from: from?,
            send_to,
        })
    }
}

/// Whether the person approved this run and gave it a private folder. The other
/// attended Mail program asks here too, so both accept the same conditions.
pub fn attended_run_ready() -> bool {
    approved(env::var_os("CK_DESK_PROBE_APPROVED"))
        && scratch_ready(
            env::var_os("XDG_DATA_HOME"),
            &scratch_root(Path::new(ROOT)),
            rustix::process::geteuid().as_raw(),
            &owner,
        )
}

fn create_log(root: &Path) -> io::Result<fs::File> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let name = format!("run-mail-{}-{}.log", std::process::id(), stamp.as_nanos());
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(root.join(name))
}

/// Run only after the operator has explicitly approved the attended check.
pub fn run() -> ExitCode {
    run_with(
        env::var_os("CK_DESK_PROBE_APPROVED"),
        env::var_os("XDG_DATA_HOME"),
        env::args_os().skip(1),
        &scratch_root(Path::new(ROOT)),
        owner,
        draft_probe,
        send_probe,
    )
}

#[cfg(not(test))]
fn scratch_root(root: &Path) -> PathBuf {
    root.to_path_buf()
}

#[cfg(not(test))]
fn owner(_: &Path, meta: &fs::Metadata) -> u32 {
    meta.uid()
}

fn run_with<T>(
    approval: Option<OsString>,
    scratch: Option<OsString>,
    args: impl IntoIterator<Item = OsString>,
    root: &Path,
    owner: impl Fn(&Path, &fs::Metadata) -> u32,
    drafts: impl FnOnce(&Args, &mut fs::File) -> io::Result<Option<T>>,
    send: impl FnOnce(T, String, &mut fs::File) -> io::Result<bool>,
) -> ExitCode {
    if !approved(approval)
        || !scratch_ready(scratch, root, rustix::process::geteuid().as_raw(), &owner)
    {
        return ExitCode::from(2);
    }
    let Some(args) = Args::read_from(args) else {
        return ExitCode::from(2);
    };
    let Ok(mut log) = create_log(root) else {
        return ExitCode::from(2);
    };
    match drafts(&args, &mut log).and_then(|prepared| match (prepared, args.send_to) {
        (Some(prepared), Some(recipient)) => send(prepared, recipient, &mut log),
        (Some(_), None) => Ok(true),
        (None, _) => Ok(false),
    }) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) | Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(not(test))]
fn draft_probe(args: &Args, log: &mut fs::File) -> io::Result<Option<(Native, Sender)>> {
    // `run_with` has checked the person's approval before it calls this.
    cerebellum_macos::apple_mail::open_events_for_attended_check();
    let mut adapter = Native::default();
    let mut budget = Budget {
        deadline: Instant::now() + ADAPTER_BUDGET,
        remaining: ADAPTER_BUDGET,
    };
    let accounts = match budget.event(Duration::ZERO, |time| adapter.accounts(time)) {
        Ok(accounts) => accounts,
        Err(error) => {
            refused(log, "accounts", error.refusal())?;
            return Ok(None);
        }
    };
    writeln!(
        log,
        "accounts: total={} enabled={} eligible_addresses={}",
        accounts.len(),
        accounts.iter().filter(|account| account.enabled).count(),
        accounts
            .iter()
            .flat_map(|account| &account.addresses)
            .filter(|address| address_parts(address).is_some())
            .count(),
    )?;
    let sender = match Sender::resolve(&accounts, Some(&args.from)) {
        Ok(sender) => sender,
        Err(error) => {
            refused(log, "sender", error)?;
            return Ok(None);
        }
    };
    let one = ["probe-0@example.invalid".to_owned()];
    let many: Vec<_> = (0..50)
        .map(|i| format!("probe-{i}@example.invalid"))
        .collect();
    let big = "内容\n".repeat(9_362) + "ab";
    assert_eq!(big.len(), 65_536);
    for (name, to, body, effect) in [
        (
            "multi-line LF",
            one.as_slice(),
            "First\nSecond",
            Effect::ReadBack,
        ),
        (
            "trailing newline",
            one.as_slice(),
            "First\n",
            Effect::ReadBack,
        ),
        (
            "non-ASCII",
            one.as_slice(),
            "日本語 café 🧪",
            Effect::ReadBack,
        ),
        (
            "65,536-byte body",
            one.as_slice(),
            big.as_str(),
            Effect::ReadBack,
        ),
        (
            "50 recipients",
            many.as_slice(),
            "Attended Apple Mail draft check",
            Effect::Save,
        ),
    ] {
        let (next, passed) = sample(adapter, &sender, name, to, body, effect, log)?;
        if !passed {
            return Ok(None);
        }
        adapter = next;
    }
    Ok(Some((adapter, sender)))
}

#[cfg(not(test))]
fn send_probe(
    (adapter, sender): (Native, Sender),
    recipient: String,
    log: &mut fs::File,
) -> io::Result<bool> {
    sample(
        adapter,
        &sender,
        "explicit send",
        &[recipient],
        "Attended Apple Mail send check",
        Effect::Send,
        log,
    )
    .map(|(_, passed)| passed)
}

#[derive(Clone, Copy)]
#[cfg(not(test))]
enum Effect {
    ReadBack,
    Save,
    Send,
}

#[cfg(not(test))]
fn sample(
    adapter: Native,
    sender: &Sender,
    name: &str,
    to: &[String],
    body: &str,
    effect: Effect,
    log: &mut impl Write,
) -> io::Result<(Native, bool)> {
    let input =
        json!({"from":sender.address,"to":to,"subject":"Apple Mail desk check","body":body});
    let CommandArgs::MailCreateDraft(draft) = decode(
        AppCommand::MailCreateDraft,
        &serde_json::to_vec(&input).map_err(io::Error::other)?,
    )
    .map_err(|_| io::Error::other("probe input refused"))?
    else {
        return Err(io::Error::other("unexpected probe input"));
    };
    let mut work = Work::new(adapter, draft, Instant::now() + ADAPTER_BUDGET);
    let compare = work
        .make_and_set(sender, || Ok(()))
        .and_then(|()| work.read_back(sender));
    let result = compare.and_then(|()| match effect {
        Effect::ReadBack => Ok(("checked", true)),
        _ => issue(&mut work, sender, effect),
    });
    // The target is removed from work as soon as Save or Send is issued.
    // Otherwise delete only the unsaved message this sample made.
    let remaining = work.message.take().is_some_and(|mut target| {
        work.budget
            .event(Duration::ZERO, |time| {
                work.adapter.delete(time, &mut target)
            })
            .is_err()
    });
    let passed = match result {
        Err(mut error) => {
            error.residual_message |= remaining;
            refused(log, name, error)?
        }
        Ok((status, passed)) => {
            writeln!(
                log,
                "{name}: read-back matched; {status}; residual_unsaved={remaining}"
            )?;
            passed && !remaining
        }
    };
    Ok((work.adapter, passed))
}

#[cfg(not(test))]
fn issue(
    work: &mut Work<Native>,
    sender: &Sender,
    effect: Effect,
) -> Result<(&'static str, bool), Refusal> {
    sender.check(&work.reread_accounts()?)?;
    work.read_back(sender)?;
    let target = work.message.as_mut().expect("constructed specimen");
    let mut issued = false;
    let result = work.budget.event(Native::DELETE_TIMEOUT, |time| {
        let on_issue = || {
            issued = true;
            // No withdrawal runs in this program, so nothing waits for this.
            Ok(Registry::default().register("", Signal::default(), None))
        };
        match effect {
            Effect::Save => work.adapter.save(time, target, on_issue).map(|()| true),
            Effect::Send => work.adapter.send(time, target, || Ok(on_issue)),
            Effect::ReadBack => unreachable!(),
        }
    });
    if !issued {
        return Err(Work::<Native>::message_error(
            &mut work.message,
            result.err().unwrap_or(MailError::Failed),
        ));
    }
    let mut target = work.message.take().expect("issued against own specimen");
    match (effect, result) {
        (Effect::Save, Ok(true)) => {
            let observation = work
                .budget
                .event(Duration::ZERO, |time| work.adapter.id(time, &mut target));
            Ok(match observation {
                Ok(()) => ("save confirmed; outgoing object still addressable", true),
                Err(MailError::ObjectGone) => {
                    ("save replied; outgoing object no longer addressable", true)
                }
                Err(_) => ("save replied; outgoing object state unknown", false),
            })
        }
        (Effect::Send, Ok(true)) => Ok(("send confirmed", true)),
        (Effect::Save, _) => Ok(("save uncertain; not retried", false)),
        (Effect::Send, _) => Ok(("send uncertain; not retried", false)),
        (Effect::ReadBack, _) => unreachable!(),
    }
}

#[cfg(not(test))]
fn refused(log: &mut impl Write, name: &str, error: Refusal) -> io::Result<bool> {
    writeln!(
        log,
        "{name}: {}; cause={}; residual_unsaved={}",
        error.code,
        error.cause.unwrap_or("none"),
        error.residual_message
    )?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
    };

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Draft(String),
        Send(String, String),
    }

    struct Invocation {
        approval: Option<OsString>,
        home: Option<OsString>,
        args: Vec<OsString>,
        root: PathBuf,
        foreign: PathBuf,
        calls: Vec<Call>,
    }

    // The test can call run() without changing the process environment or reaching Mail.
    thread_local! {
        static INVOCATION: RefCell<Option<Invocation>> = const { RefCell::new(None) };
    }

    fn with_invocation<T>(f: impl FnOnce(&mut Invocation) -> T) -> T {
        INVOCATION.with_borrow_mut(|slot| f(slot.as_mut().expect("desk test invocation")))
    }

    pub(super) mod env {
        use super::{with_invocation, OsString};

        pub(in super::super) fn var_os(key: &str) -> Option<OsString> {
            with_invocation(|input| match key {
                "CK_DESK_PROBE_APPROVED" => input.approval.clone(),
                "XDG_DATA_HOME" => input.home.clone(),
                _ => panic!("unexpected environment lookup: {key}"),
            })
        }

        pub(in super::super) fn args_os() -> impl Iterator<Item = OsString> {
            with_invocation(|input| std::mem::take(&mut input.args).into_iter())
        }
    }

    pub(super) fn scratch_root(root: &Path) -> PathBuf {
        assert_eq!(root, Path::new("/tmp/cereb-desk"));
        with_invocation(|input| input.root.clone())
    }

    pub(super) fn owner(path: &Path, meta: &fs::Metadata) -> u32 {
        with_invocation(|input| meta.uid() ^ u32::from(path == input.foreign))
    }

    pub(super) fn draft_probe(args: &Args, _: &mut fs::File) -> io::Result<Option<String>> {
        with_invocation(|input| input.calls.push(Call::Draft(args.from.clone())));
        Ok(Some(args.from.clone()))
    }

    pub(super) fn send_probe(from: String, to: String, _: &mut fs::File) -> io::Result<bool> {
        with_invocation(|input| input.calls.push(Call::Send(from, to)));
        Ok(true)
    }

    fn mkdir(path: &Path, mode: u32) {
        fs::DirBuilder::new().mode(mode).create(path).unwrap();
    }

    #[test]
    fn run_uses_approval_private_scratch_and_an_explicit_recipient() {
        let temp = cortexkit_test_support::ScratchDir::new("mail-desk-gates");
        let root = temp.join("cereb-desk");
        let scratch = root.join("private");
        let link = root.join("link");
        let foreign = root.join("foreign");
        let public = root.join("public");
        let outside = temp.join("outside");
        for dir in [&root, &scratch, &foreign, &outside] {
            mkdir(dir, 0o700);
        }
        mkdir(&public, 0o700);
        fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&scratch, &link).unwrap();
        let from = ["--from", "from@example.net"];
        let explicit = [from[0], from[1], "--send-to", "probe@example.invalid"];
        let invoke = |approval: Option<&str>, home: Option<&PathBuf>, args: &[&str]| {
            assert!(INVOCATION
                .replace(Some(Invocation {
                    approval: approval.map(OsString::from),
                    home: home.map(|path| path.as_os_str().to_owned()),
                    args: std::iter::once("mail_desk_check")
                        .chain(args.iter().copied())
                        .map(OsString::from)
                        .collect(),
                    root: root.clone(),
                    foreign: foreign.clone(),
                    calls: Vec::new(),
                }))
                .is_none());
            let code = run();
            (code, INVOCATION.take().unwrap().calls)
        };
        for (case, approval, home) in [
            ("missing approval", None, Some(&scratch)),
            ("wrong approval", Some("0"), Some(&scratch)),
            ("missing scratch", Some("1"), None),
            ("root is not a scratch home", Some("1"), Some(&root)),
            ("outside root", Some("1"), Some(&outside)),
            ("symlink", Some("1"), Some(&link)),
            ("foreign owner", Some("1"), Some(&foreign)),
            ("non-private mode", Some("1"), Some(&public)),
        ] {
            let (code, calls) = invoke(approval, home, &explicit);
            assert!(
                calls.is_empty(),
                "{case} reached a Mail callback: {calls:?}"
            );
            assert_eq!(code, ExitCode::from(2), "{case}");
        }

        let (code, calls) = invoke(Some("1"), Some(&scratch), &from);
        assert_eq!(code, ExitCode::SUCCESS, "draft-only rehearsal");
        assert_eq!(calls, [Call::Draft(from[1].into())]);

        let (code, calls) = invoke(Some("1"), Some(&scratch), &explicit);
        assert_eq!(code, ExitCode::SUCCESS, "explicit send rehearsal");
        assert_eq!(
            calls,
            [
                Call::Draft(from[1].into()),
                Call::Send(from[1].into(), explicit[3].into()),
            ],
        );
    }
}
