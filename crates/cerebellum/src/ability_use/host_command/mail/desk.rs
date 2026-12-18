//! Feature-gated, attended Mail check. No daemon services or journals are opened.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::{fs::MetadataExt, fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

use cerebellum_ability::app_command::{address_parts, decode, AppCommand, CommandArgs};

use super::{native::Native, *};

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
        Path::new(ROOT),
        |_, meta| meta.uid(),
        draft_probe,
        send_probe,
    )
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

fn draft_probe(args: &Args, log: &mut fs::File) -> io::Result<Option<(Native, Sender)>> {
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
enum Effect {
    ReadBack,
    Save,
    Send,
}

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

fn issue(
    work: &mut Work<Native>,
    sender: &Sender,
    effect: Effect,
) -> Result<(&'static str, bool), Refusal> {
    sender.check(&work.reread_accounts()?)?;
    work.read_back(sender)?;
    let target = work.message.as_mut().expect("constructed specimen");
    let mut issued = false;
    let result = work
        .budget
        .event(Native::DELETE_TIMEOUT, |time| match effect {
            Effect::Save => work
                .adapter
                .save(time, target, || issued = true)
                .map(|()| true),
            Effect::Send => work.adapter.send(time, target, || issued = true),
            Effect::ReadBack => unreachable!(),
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
        cell::Cell,
        os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
    };

    fn mkdir(path: &Path, mode: u32) {
        fs::DirBuilder::new().mode(mode).create(path).unwrap();
    }

    #[test]
    fn approval_private_scratch_and_explicit_recipient_gate_the_probe() {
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
        // Only the leaf reports a different owner. No chown or privileged test user is needed.
        let owner =
            |path: &Path, meta: &fs::Metadata| meta.uid() ^ u32::from(path == foreign.as_path());
        let from = ["--from", "from@example.net"];
        let explicit = [from[0], from[1], "--send-to", "probe@example.invalid"];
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
            assert_eq!(
                run_with::<()>(
                    approval.map(OsString::from),
                    home.map(|path| path.as_os_str().to_owned()),
                    explicit.map(OsString::from),
                    &root,
                    owner,
                    |_, _| panic!("{case} reached the draft probe"),
                    |_, _, _| panic!("{case} reached the send probe"),
                ),
                ExitCode::from(2),
                "{case}",
            );
        }

        let visits = Cell::new(0);
        let draft = |args: &Args, _: &mut fs::File| {
            assert_eq!(args.from, from[1]);
            visits.set(visits.get() + 1);
            Ok(Some(()))
        };
        assert_eq!(
            run_with(
                Some("1".into()),
                Some(scratch.clone().into_os_string()),
                from.map(OsString::from),
                &root,
                owner,
                draft,
                |(), _, _| { panic!("the draft-only rehearsal must not send") }
            ),
            ExitCode::SUCCESS
        );
        assert_eq!(visits.get(), 1);

        let sent = Cell::new(false);
        assert_eq!(
            run_with(
                Some("1".into()),
                Some(scratch.into_os_string()),
                explicit.map(OsString::from),
                &root,
                owner,
                draft,
                |(), recipient, _| {
                    assert_eq!(recipient, explicit[3]);
                    sent.set(true);
                    Ok(true)
                }
            ),
            ExitCode::SUCCESS
        );
        assert_eq!(visits.get(), 2);
        assert!(sent.get());
    }
}
