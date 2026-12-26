use super::*;
use cerebellum_windows::TokenElevationType;
use std::time::Duration;

thread_local! {
    /// How many logon proofs this thread began.
    pub(in super::super) static LOGON_PROOFS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

fn token_facts() -> DesktopTokenFacts {
    DesktopTokenFacts {
        session: 4,
        authentication_id: (11, 0),
        user_sid: vec![1],
        groups: vec![
            (vec![2], SE_GROUP_LOGON_ID | SE_GROUP_ENABLED),
            (vec![3], SE_GROUP_ENABLED),
            (vec![4], SE_GROUP_ENABLED | SE_GROUP_ENABLED_BY_DEFAULT),
        ],
        elevated: false,
        elevation_type: Some(TokenElevationType::Default),
        restricted: false,
        ownership_privilege: Some(false),
        token_id: (12, 0),
        modified_id: (13, 0),
    }
}

fn shell_facts() -> ShellWindowFacts {
    ShellWindowFacts {
        hwnd: 12,
        pid: 13,
        tid: 14,
        station: "WinSta0".into(),
        input_desktop: "Default".into(),
        thread_desktop: "Default".into(),
        shell_desktop: "Default".into(),
    }
}

#[test]
fn windows_console_logon_refuses_mismatched_token_facts() {
    let witness = token_facts();
    let mut subject = witness.clone();
    subject.groups.reverse();
    assert!(require_logon(&[1], 4, &subject, &witness, &[4]).is_ok());

    type Mutate = fn(&mut DesktopTokenFacts, &mut DesktopTokenFacts);
    let cases: &[(&str, Mutate)] = &[
        ("different evaluated account", |e, _| e.user_sid = vec![9]),
        ("different witness account", |_, w| w.user_sid = vec![9]),
        ("different evaluated session", |e, _| e.session = 5),
        ("different witness session", |_, w| w.session = 5),
        ("different authentication LUID", |e, _| {
            e.authentication_id.0 += 1
        }),
        ("elevated witness", |_, w| w.elevated = true),
        ("restricted witness", |_, w| w.restricted = true),
        ("restricted evaluated token", |e, _| e.restricted = true),
        ("different logon SID", |e, _| e.groups[0].0 = vec![9]),
        ("different logon group attributes", |e, _| {
            e.groups[0].1 ^= SE_GROUP_ENABLED
        }),
        ("missing logon SID", |e, w| {
            e.groups.remove(0);
            w.groups.remove(0);
        }),
        ("multiple logon SIDs", |e, w| {
            e.groups[1].1 |= SE_GROUP_LOGON_ID;
            w.groups[1].1 |= SE_GROUP_LOGON_ID;
        }),
        ("different group set", |e, _| e.groups[1].0 = vec![9]),
        ("different ordinary group attributes", |e, _| {
            e.groups[1].1 = 0
        }),
        ("extra deny-only group", |e, w| {
            e.groups[1].1 = SE_GROUP_USE_FOR_DENY_ONLY;
            w.groups[1].1 = SE_GROUP_USE_FOR_DENY_ONLY;
        }),
        ("duplicate group SID", |e, w| {
            e.groups.push(e.groups[1].clone());
            w.groups.push(w.groups[1].clone());
        }),
        ("non-filtered Administrators difference", |e, _| {
            e.groups[2].1 = 0
        }),
        (
            "different Administrators attributes beyond filtering",
            |e, _| e.groups[2].1 = SE_GROUP_USE_FOR_DENY_ONLY | 1,
        ),
    ];
    for (name, mutate) in cases {
        let mut evaluated = token_facts();
        let mut witness = token_facts();
        mutate(&mut evaluated, &mut witness);
        assert!(
            require_logon(&[1], 4, &evaluated, &witness, &[4]).is_err(),
            "console proof accepted: {name}"
        );
    }
}

#[test]
fn windows_console_logon_only_accepts_administrators_filter_toward_witness() {
    let enabled = token_facts();
    let mut deny_only = enabled.clone();
    deny_only.groups[2].1 = SE_GROUP_USE_FOR_DENY_ONLY;
    assert!(require_logon(&[1], 4, &enabled, &deny_only, &[4]).is_ok());
    assert!(require_logon(&[1], 4, &deny_only, &deny_only, &[4]).is_ok());
    assert!(
        require_logon(&[1], 4, &deny_only, &enabled, &[4]).is_err(),
        "console proof accepted: deny-only evaluated Administrators against enabled witness"
    );
    let mut disabled = enabled;
    disabled.groups[2].1 = 0;
    assert!(
        require_logon(&[1], 4, &disabled, &deny_only, &[4]).is_err(),
        "console proof accepted: disabled evaluated Administrators against deny-only witness"
    );
}

fn limited_local_admin_facts() -> DesktopTokenFacts {
    let local_admin = vec![1, 1, 0, 0, 0, 0, 0, 5, 114, 0, 0, 0];
    let mut token = token_facts();
    token.elevation_type = Some(TokenElevationType::Limited);
    token.groups[2].1 = SE_GROUP_USE_FOR_DENY_ONLY;
    token.groups.push((local_admin, SE_GROUP_USE_FOR_DENY_ONLY));
    token
}

#[test]
fn windows_console_logon_local_admin_sid_accepts_the_deny_only_pair_on_limited_tokens() {
    let limited = limited_local_admin_facts();
    require_logon(&[1], 4, &limited, &limited, &[4])
        .expect("matching medium tokens with both local admin groups deny-only must agree");
}

#[test]
fn windows_console_logon_local_admin_sid_refuses_mismatches_and_other_deny_only_sids() {
    let limited = limited_local_admin_facts();
    for (name, changed) in [
        ("Administrators not deny-only", {
            let mut token = limited.clone();
            token.groups[2].1 = SE_GROUP_ENABLED | SE_GROUP_ENABLED_BY_DEFAULT;
            token
        }),
        ("Administrators missing", {
            let mut token = limited.clone();
            token.groups.remove(2);
            token
        }),
        ("S-1-5-114 enabled", {
            let mut token = limited.clone();
            token.groups[3].1 = SE_GROUP_ENABLED | SE_GROUP_ENABLED_BY_DEFAULT;
            token
        }),
        ("extra deny-only S-1-5-113", {
            let mut token = limited.clone();
            let another_sid = vec![1, 1, 0, 0, 0, 0, 0, 5, 113, 0, 0, 0];
            token.groups.push((another_sid, SE_GROUP_USE_FOR_DENY_ONLY));
            token
        }),
    ] {
        for (evaluated, witness) in [
            (&changed, &limited),
            (&limited, &changed),
            (&changed, &changed),
        ] {
            assert!(
                require_logon(&[1], 4, evaluated, witness, &[4]).is_err(),
                "accepted: {name}"
            );
        }
    }
    for elevation_type in [
        Some(TokenElevationType::Default),
        Some(TokenElevationType::Full),
        None,
    ] {
        let changed = DesktopTokenFacts {
            elevation_type,
            ..limited.clone()
        };
        assert!(
            require_logon(&[1], 4, &changed, &limited, &[4]).is_err()
                && require_logon(&[1], 4, &limited, &changed, &[4]).is_err(),
            "accepted a token with {elevation_type:?} elevation type"
        );
    }
}

#[test]
fn windows_console_logon_requires_the_input_desktops_system_explorer() {
    assert!(require_input_shell(Some(shell_facts())).is_ok());
    assert!(require_input_shell(None).is_err(), "no shell was accepted");
    let shell = shell_facts();
    for (name, facts) in [
        (
            "non-interactive station",
            ShellWindowFacts {
                station: "Service".into(),
                ..shell.clone()
            },
        ),
        (
            "non-input calling desktop",
            ShellWindowFacts {
                thread_desktop: "Other".into(),
                ..shell.clone()
            },
        ),
        (
            "non-input shell desktop",
            ShellWindowFacts {
                shell_desktop: "Other".into(),
                ..shell
            },
        ),
    ] {
        assert!(
            require_input_shell(Some(facts)).is_err(),
            "console proof accepted: {name}"
        );
    }
    let system = Path::new(r"\\?\C:\Windows\explorer.exe");
    assert!(require_explorer_image(true, system, system).is_ok());
    assert!(
        require_explorer_image(false, system, system).is_err(),
        "a non-Explorer shell was accepted without the mapped file"
    );
    assert!(
        require_explorer_image(true, Path::new(r"\\?\C:\other\explorer.exe"), system).is_err(),
        "Explorer outside the system path was accepted"
    );
    assert!(require_microsoft_root(MicrosoftRootFacts::Chain {
        errors: 0,
        microsoft_root: 0
    })
    .is_ok());
    for chain in [
        MicrosoftRootFacts::Chain {
            errors: 1,
            microsoft_root: 0,
        },
        MicrosoftRootFacts::Chain {
            errors: 0,
            microsoft_root: 1,
        },
        MicrosoftRootFacts::Status(1),
        MicrosoftRootFacts::Unavailable,
        MicrosoftRootFacts::EmbeddedAbsent,
    ] {
        assert!(
            require_microsoft_root(chain).is_err(),
            "a non-Microsoft or invalid chain was accepted"
        );
    }
}

#[test]
fn windows_explorer_witness_accepts_system_path_case_difference() {
    assert!(
        require_explorer_image(
            true,
            Path::new(r"\\?\C:\Windows\explorer.exe"),
            Path::new(r"\\?\C:\WINDOWS\explorer.exe"),
        )
        .is_ok(),
        "Explorer was refused when only the system path case differed"
    );
}

#[test]
fn windows_explorer_witness_allows_only_the_cache_offline_chain_bits() {
    use cerebellum_windows::image_status::{
        CERT_TRUST_IS_NOT_TIME_VALID, CERT_TRUST_IS_REVOKED, CERT_TRUST_IS_UNTRUSTED_ROOT,
    };

    let offline = CERT_TRUST_IS_OFFLINE_REVOCATION | CERT_TRUST_REVOCATION_STATUS_UNKNOWN;
    let reading = |errors| MicrosoftRootFacts::Chain {
        errors,
        microsoft_root: 0,
    };
    for allowed in [
        0,
        CERT_TRUST_IS_OFFLINE_REVOCATION,
        CERT_TRUST_REVOCATION_STATUS_UNKNOWN,
        offline,
    ] {
        assert!(
            require_microsoft_root(reading(allowed)).is_ok(),
            "cached-revocation status {allowed:#010x} was refused"
        );
    }
    for (name, bit) in [
        ("revoked", CERT_TRUST_IS_REVOKED),
        ("untrusted root", CERT_TRUST_IS_UNTRUSTED_ROOT),
        ("not time-valid", CERT_TRUST_IS_NOT_TIME_VALID),
    ] {
        assert!(
            require_microsoft_root(reading(offline | bit)).is_err(),
            "accepted a {name} chain with cache-offline bits"
        );
    }
    for bit in (0..u32::BITS)
        .map(|bit| 1u32 << bit)
        .filter(|bit| bit & offline == 0)
    {
        assert!(
            require_microsoft_root(reading(offline | bit)).is_err(),
            "accepted unrelated chain status {bit:#010x}"
        );
    }
}

#[test]
fn windows_console_logon_refuses_a_changed_generation_after_access_check() {
    let before = Sample {
        account: ConsoleAccountFacts {
            session: 4,
            user_sid: vec![1],
            account_name: "PC\\user".encode_utf16().collect(),
        },
        shell: shell_facts(),
        generation: 9,
        evaluated: token_facts(),
        witness: token_facts(),
    };
    assert!(require_stable_logon(&before, &before).is_ok());
    type Mutate = fn(&mut Sample);
    let cases: &[(&str, Mutate)] = &[
        ("restarted shell", |sample| sample.generation += 1),
        ("different shell window", |sample| sample.shell.hwnd += 1),
        ("different console session", |sample| {
            sample.account.session += 1
        }),
        ("different evaluated session", |sample| {
            sample.evaluated.session += 1
        }),
        ("different witness LUID", |sample| {
            sample.witness.authentication_id.0 += 1
        }),
        ("modified witness token", |sample| {
            sample.witness.modified_id.0 += 1
        }),
    ];
    for (name, mutate) in cases {
        let mut after = before.clone();
        mutate(&mut after);
        assert!(
            require_stable_logon(&before, &after).is_err(),
            "console recheck accepted: {name}"
        );
    }
    assert!(
        super::super::facts_after_console_recheck((), || Err(IdentityError::ProcessChanged))
            .is_err(),
        "successful ACL evidence escaped a failed console recheck"
    );
}

#[test]
fn windows_identity_withholds_unproven_catalog_context() {
    let matches = [1, 2];
    let mut checked = Vec::new();
    let bound_read = |&member: &i32| {
        checked.push(member);
        match member {
            1 => Ok(MicrosoftRootFacts::Chain {
                errors: 0,
                microsoft_root: 0,
            }),
            2 => Err(IdentityError::ReadingUnavailable),
            _ => panic!("unexpected catalog member: {member}"),
        }
    };
    assert!(
        matches!(
            require_bound_catalog_roots(&matches, true, bound_read),
            Err(IdentityError::ReadingUnavailable)
        ),
        "a candidate whose held bytes and WinTrust leaf could not be bound is not shell proof"
    );
    assert_eq!(
        checked, matches,
        "every observed catalog must supply bound proof"
    );
    assert!(require_bound_catalog_roots(&matches[..1], true, |_| {
        Ok(MicrosoftRootFacts::Chain {
            errors: 0,
            microsoft_root: 0,
        })
    })
    .is_ok());
    assert!(require_bound_catalog_roots::<()>(&[], true, |_| {
        panic!("there is no catalog to verify")
    })
    .is_err());
}

#[test]
#[ignore = "manual: requires native Windows explorer.exe and WinTrust; can run in session 0"]
fn windows_native_explorer_embedded_signer_without_catalog() {
    let path = Path::new(r"C:\Windows\explorer.exe");
    let catalog_proven = false;
    let image = lock_image_file(Path::new(&global_path(path))).expect("lock the system image");
    let namespace = image
        .device_namespace()
        .expect("read the held image namespace");
    let mut saw_chain = false;
    let decision = explorer_signer(
        &namespace,
        Instant::now() + super::super::IDENTITY_BOUND,
        catalog_proven,
        |facts| {
            println!("path={path:?} HELD_CATALOG_PROVEN={catalog_proven} embedded={facts:?}");
            saw_chain = matches!(facts, MicrosoftRootFacts::Chain { .. });
        },
    );
    println!("console shell signer decision: {decision:?}");
    assert!(saw_chain, "WinTrust did not return an embedded chain");
    decision.expect("the production console shell signer accepts the embedded chain");
}

#[test]
fn windows_identity_never_consumes_the_observed_catalog_context_as_proof() {
    let live = include_str!("../../live.rs");
    let shell = include_str!("../console_logon.rs");
    let compact: String = live.split_whitespace().collect();
    assert!(compact.contains("ConsoleLogon::read(deadline,HELD_CATALOG_PROVEN))?;"));
    let reader = live.split_once("fn read_catalog_signer<T>(").unwrap().1;
    let (reader, live) = reader.split_once("fn signer_facts_with_logon(").unwrap();
    // The shell witness reads catalog roots only through the closure it hands
    // to `require_bound_catalog_roots`, which checks the gate before calling it.
    let signer = shell.split_once("fn explorer_signer(").unwrap().1;
    let bound = shell
        .split_once("fn require_bound_catalog_roots<T>(")
        .unwrap()
        .1;
    for (source, proof_gate, provider_read) in [
        (
            reader,
            "require_catalog_context(!matches.is_empty(), HELD_CATALOG_PROVEN)?;",
            "catalog_signer(matches.iter().map(read))",
        ),
        (
            live,
            "read_catalog_signer(&matches, |member|",
            "namespace.catalog_facts(member, &catalog)",
        ),
        (
            signer,
            "require_bound_catalog_roots(&matches, catalog_proven, |member|",
            "namespace.catalog_microsoft_root(member, &catalog)",
        ),
        (
            bound,
            "require_catalog_context(!matches.is_empty(), catalog_proven)?;",
            "read_bound_root(member)",
        ),
    ] {
        let gate = source
            .find(proof_gate)
            .expect("catalog proof gate must exist");
        let provider = source
            .find(provider_read)
            .expect("catalog provider call must exist");
        assert!(
            gate < provider,
            "catalog provider reading escaped its proof gate"
        );
    }
}

#[test]
fn windows_signer_namespace_requires_local_fixed_filesystem_and_denied_ancestor_writes() {
    use NamespaceWritability::{NotWritable, Unknown, Writable};
    let mut volume = ImageVolume {
        fixed_local: true,
        filesystem: "NTFS".into(),
    };
    assert!(matches!(
        signer_namespace_writable(&volume, NotWritable, false),
        Ok(false)
    ));
    assert!(matches!(
        signer_namespace_writable(&volume, Writable, false),
        Err(IdentityError::SessionWritable)
    ));
    assert!(matches!(
        signer_namespace_writable(&volume, Unknown, false),
        Err(IdentityError::ReadingUnavailable)
    ));
    volume.fixed_local = false;
    assert!(signer_namespace_writable(&volume, NotWritable, false).is_err());
    volume.fixed_local = true;
    volume.filesystem = "FAT32".into();
    assert!(signer_namespace_writable(&volume, NotWritable, false).is_err());
    volume.filesystem = "ReFS".into();
    assert!(matches!(
        signer_namespace_writable(&volume, NotWritable, false),
        Ok(false)
    ));
}

#[test]
fn windows_writable_executable_classification_does_not_accept_unknown_or_remote_paths() {
    use NamespaceWritability::{NotWritable, Unknown, Writable};
    let mut volume = ImageVolume {
        fixed_local: true,
        filesystem: "NTFS".into(),
    };
    assert!(matches!(
        signer_namespace_writable(&volume, Writable, true),
        Ok(true)
    ));
    assert!(matches!(
        signer_namespace_writable(&volume, NotWritable, true),
        Ok(false)
    ));
    assert!(matches!(
        signer_namespace_writable(&volume, Unknown, true),
        Err(IdentityError::ReadingUnavailable)
    ));
    volume.fixed_local = false;
    assert!(signer_namespace_writable(&volume, Writable, true).is_err());
}

#[test]
fn windows_namespace_verdict_stays_private_to_console_logon() {
    let console = include_str!("../console_logon.rs");
    let live = include_str!("../../live.rs");
    // Rust privacy keeps verdict variants out of any sibling or parent module.
    assert!(
        console
            .lines()
            .any(|line| line == "enum NamespaceWritability {"),
        "the namespace verdict must be private to console_logon"
    );
    assert!(
        !live.contains("NamespaceWritability") && !live.contains("InstallWritability"),
        "live identity must not construct a namespace verdict outside console_logon"
    );
}

#[test]
fn windows_console_logon_dacl_denial_requires_both_ownership_privilege_readings() {
    use NamespaceWritability::{NotWritable, Unknown, Writable};
    let access = |dacl_grants_write, evaluated_ownership_privilege| NamespaceAccessFacts {
        dacl_grants_write,
        evaluated_ownership_privilege,
    };
    let decide = ConsoleLogon::namespace_ownership_floor;
    let denied = || access(Some(false), Some(false));
    assert_eq!(decide(denied(), Some(false), Some(false)), NotWritable);
    assert_eq!(
        decide(access(None, Some(false)), Some(false), Some(false)),
        Unknown,
        "an incomplete namespace access reading was accepted as a denial"
    );
    for sample in [Some(true), None] {
        assert_eq!(
            decide(denied(), Some(false), sample),
            Unknown,
            "DACL denial was accepted with witness ownership privilege present or unreadable"
        );
        assert_eq!(
            decide(denied(), sample, Some(false)),
            Unknown,
            "DACL denial was accepted with evaluated ownership privilege present or unreadable"
        );
        assert_eq!(
            decide(access(Some(false), sample), Some(false), Some(false)),
            Unknown,
            "DACL denial was accepted with live ownership privilege present or unreadable"
        );
        assert_eq!(decide(access(Some(true), None), sample, sample), Writable);
    }
}

#[test]
fn windows_console_logon_measures_the_native_runner_subject() {
    let observed = shell_window_facts().expect("read the input desktop and shell");
    let shell = require_input_shell(observed.clone()).unwrap_or_else(|error| {
        panic!("console-logon: no shell on the current input desktop: {error:?}; shell reading={observed:?}")
    });
    let process = retain_image_process(shell.pid).unwrap();
    let account = console_account_facts().unwrap();
    let evaluated = DesktopAclToken::current().unwrap().facts().unwrap();
    let witness = process.primary_desktop_token_facts().unwrap();
    println!("console-logon: console session={}, evaluated session={}, shell session={}, evaluated elevated={}, shell elevated={}, shell restricted={}, same authentication LUID={}",
        account.session, evaluated.session, witness.session, evaluated.elevated, witness.elevated,
        witness.restricted, evaluated.authentication_id == witness.authentication_id);
    let verdict = require_logon(
        &account.user_sid,
        account.session,
        &evaluated,
        &witness,
        &administrators_sid().unwrap(),
    );
    if witness.elevated
        || (evaluated.elevated && evaluated.authentication_id != witness.authentication_id)
    {
        assert!(
            verdict.is_err(),
            "the elevated runner is not a positive console-logon witness"
        );
        println!("NOT VERIFIED: elevated runner, Explorer witness proof not exercised");
        return;
    }
    verdict.expect("an unelevated runner subject must match its shell");
    // Exercise the candidate with the production comparators; catalog evidence
    // is enabled only for this diagnostic, not for the live identity route.
    let proof = ConsoleLogon::read(Instant::now() + Duration::from_secs(20), true).unwrap();
    let system = cerebellum_windows::windows_system_directory().unwrap();
    let image = lock_image_file(&system.join("cmd.exe")).unwrap();
    let namespace = image.device_namespace().unwrap();
    assert!(!proof
        .executable_namespace_writable(&namespace, false)
        .unwrap());
    proof.recheck().unwrap();
    println!("console-logon: runner's unelevated logon and system Explorer proved");
}
