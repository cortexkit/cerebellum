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

fn private_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_dir()
            && meta.mode() & 0o7777 == 0o700
            && meta.uid() == rustix::process::geteuid().as_raw()
    })
}

fn approved(approval: Option<OsString>) -> bool {
    approval.as_deref() == Some(OsStr::new("1"))
}

fn scratch_ready(scratch: Option<OsString>) -> bool {
    let root = Path::new(ROOT);
    let Some(scratch) = scratch.map(PathBuf::from) else {
        return false;
    };
    let Ok(relative) = scratch.strip_prefix(root) else {
        return false;
    };
    let mut at = root.to_path_buf();
    !relative.as_os_str().is_empty()
        && private_dir(root)
        && relative.components().all(|component| {
            let Component::Normal(name) = component else {
                return false;
            };
            at.push(name);
            private_dir(&at)
        })
}

struct Args {
    from: String,
    send_to: Option<String>,
}

impl Args {
    fn read() -> Option<Self> {
        Self::read_from(env::args_os().skip(1))
    }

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

fn create_log() -> io::Result<fs::File> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let name = format!("run-mail-{}-{}.log", std::process::id(), stamp.as_nanos());
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(Path::new(ROOT).join(name))
}

/// Run only after the operator has explicitly approved the attended check.
pub fn run() -> ExitCode {
    if !approved(env::var_os("CK_DESK_PROBE_APPROVED"))
        || !scratch_ready(env::var_os("XDG_DATA_HOME"))
    {
        return ExitCode::from(2);
    }
    let Some(args) = Args::read() else {
        return ExitCode::from(2);
    };
    let Ok(mut log) = create_log() else {
        return ExitCode::from(2);
    };
    match probe(&args, &mut log) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) | Err(_) => ExitCode::FAILURE,
    }
}

fn probe(args: &Args, log: &mut impl Write) -> io::Result<bool> {
    let mut adapter = Native::default();
    let mut budget = Budget {
        deadline: Instant::now() + ADAPTER_BUDGET,
        remaining: ADAPTER_BUDGET,
    };
    let accounts = match budget.event(Duration::ZERO, |time| adapter.accounts(time)) {
        Ok(accounts) => accounts,
        Err(error) => return refused(log, "accounts", error.refusal()),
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
        Err(error) => return refused(log, "sender", error),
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
            return Ok(false);
        }
        adapter = next;
    }
    if let Some(address) = &args.send_to {
        let effect = send_effect(args).expect("an explicit recipient enables the send sample");
        return sample(
            adapter,
            &sender,
            "explicit send",
            std::slice::from_ref(address),
            "Attended Apple Mail send check",
            effect,
            log,
        )
        .map(|(_, passed)| passed);
    }
    Ok(true)
}

#[derive(Clone, Copy)]
enum Effect {
    ReadBack,
    Save,
    Send,
}

fn send_effect(args: &Args) -> Option<Effect> {
    // Sending is never a default effect of the rehearsal. Only the explicit
    // recipient flag enables the one Send sample.
    args.send_to.as_ref().map(|_| Effect::Send)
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
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    struct RemoveScratch(PathBuf);

    impl Drop for RemoveScratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn approval_private_scratch_and_explicit_recipient_gate_the_probe() {
        assert!(!approved(None));
        assert!(!approved(Some(OsString::from("0"))));
        assert!(approved(Some(OsString::from("1"))));

        assert!(!scratch_ready(None));
        assert!(!scratch_ready(Some(OsString::from(ROOT))));
        assert!(!scratch_ready(Some(OsString::from("/tmp"))));
        let root = Path::new(ROOT);
        if fs::symlink_metadata(root).is_err() {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700).create(root).unwrap();
        }
        assert!(private_dir(root), "the test requires a private {ROOT}");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let scratch = root.join(format!("gates-{}-{stamp}", std::process::id()));
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).create(&scratch).unwrap();
        let _remove = RemoveScratch(scratch.clone());
        assert!(scratch_ready(Some(scratch.clone().into_os_string())));
        fs::set_permissions(&scratch, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!scratch_ready(Some(scratch.into_os_string())));

        let from = || OsString::from("from@example.net");
        let no_send = Args::read_from([OsString::from("--from"), from()]).unwrap();
        assert!(send_effect(&no_send).is_none());
        let explicit_send = Args::read_from([
            OsString::from("--from"),
            from(),
            OsString::from("--send-to"),
            OsString::from("probe@example.invalid"),
        ])
        .unwrap();
        assert!(matches!(send_effect(&explicit_send), Some(Effect::Send)));
    }
}
