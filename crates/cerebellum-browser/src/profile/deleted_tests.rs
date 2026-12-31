use super::*;
use std::sync::atomic::AtomicU64;

const GONE: &str = "agent_00000000000000aa";
const OTHER: &str = "agent_00000000000000bb";

struct Home {
    path: PathBuf,
    registry: ProfileRegistry,
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

impl Home {
    /// A root with a saved browser of each Fonso, both closed.
    fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ck-deleted-profile-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        cerebellum_core::private_fs::create_dir_all(&path).unwrap();
        let home = Self {
            registry: open(&path),
            path,
        };
        home.save_browser(GONE);
        home.save_browser(OTHER);
        home
    }

    fn save_browser(&self, project: &str) {
        let context = stamped_bind_context(BindFacts {
            principal: "direct:agent".into(),
            conversation_key: format!("conversation of {project}"),
            agent_project_id: project.into(),
            session_kind: Some("primary".into()),
            session_kind_attested: true,
            profile_disposition: Some("durable".into()),
            effective_capability_scope: Some(vec!["*".into()]),
            provenance: "daemon_attested_spec_a".into(),
        })
        .unwrap();
        drop(self.registry.create_durable_record(&context).unwrap());
        let folder = self.folder(project);
        fs::create_dir_all(folder.join("Default/Network")).unwrap();
        fs::write(folder.join("Default/Network/Cookies"), project).unwrap();
        fs::write(folder.join("Local State"), "{}").unwrap();
    }

    /// Open the root again, as the next start does.
    fn start_again(&mut self) {
        self.registry = open(&self.path);
    }

    fn record(&self, project: &str) -> Option<RegistryRecord> {
        let document = self.registry.read_document().unwrap().unwrap();
        document.records.get(project).cloned()
    }

    fn folder(&self, project: &str) -> PathBuf {
        let target = self.record(project).unwrap().target;
        self.registry.root().canonical_path().join(target)
    }

    fn cookies(&self, project: &str) -> String {
        fs::read_to_string(self.folder(project).join("Default/Network/Cookies")).unwrap()
    }

    fn delete(&self) -> Result<DurableDeletion, RegistryError> {
        self.registry
            .delete_durable_for_good(GONE, |_| true, |_| Ok(()))
    }

    /// Names in the root that this module gave to a folder.
    fn moved(&self) -> Vec<String> {
        fs::read_dir(&self.path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(".deleted-") || name.starts_with(".removing-"))
            .collect()
    }

    fn profile_folders(&self) -> usize {
        fs::read_dir(self.path.join("profiles")).unwrap().count()
    }

    fn assert_only_the_other_is_left(&self) {
        assert_eq!(self.record(GONE), None);
        assert_eq!(self.moved(), Vec::<String>::new());
        assert_eq!(self.profile_folders(), 1);
        assert_eq!(self.cookies(OTHER), OTHER);
        // Every later Fonso can still get a browser of its own.
        assert!(!self.registry.conflicting_profile_path().unwrap());
    }
}

fn open(path: &Path) -> ProfileRegistry {
    ProfileRegistry::open_with_config(
        path,
        RegistryConfig {
            uuid_protocol_compatible: true,
            grant_verifier_available: true,
            sealing_available: true,
            ..RegistryConfig::default()
        },
    )
    .unwrap()
}

fn every_file(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(every_file(&path));
        } else {
            files.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    files
}

const STEPS: &[DeletionStep] = &[
    DeletionStep::Checked,
    #[cfg(unix)]
    DeletionStep::SetAside,
    DeletionStep::Renamed,
    DeletionStep::RecordRemoved,
];

#[test]
fn deleted_profile_goes_with_its_record_and_the_other_stays_byte_for_byte() {
    let home = Home::new();
    let (record, folder) = (home.record(OTHER), home.folder(OTHER));
    let files = every_file(&folder);

    assert_eq!(home.delete().unwrap(), DurableDeletion::Deleted);

    home.assert_only_the_other_is_left();
    assert_eq!(home.record(OTHER), record);
    assert_eq!(every_file(&folder), files);
    assert_eq!(home.delete().unwrap(), DurableDeletion::NoProfile);
}

#[test]
fn deleted_profile_ends_the_same_after_a_stop_at_every_step_and_a_new_start() {
    for stop in STEPS {
        let mut home = Home::new();
        let stopped = home.registry.delete_durable_for_good(
            GONE,
            |_| true,
            |step| {
                if step == *stop {
                    return Err(io::Error::other("the computer stopped"));
                }
                Ok(())
            },
        );
        assert!(stopped.is_err(), "{stop:?}");
        assert_eq!(
            home.record(GONE).is_none(),
            *stop == DeletionStep::RecordRemoved,
            "{stop:?}"
        );

        home.start_again();
        assert_eq!(home.registry.finish_deletions().unwrap(), 0, "{stop:?}");
        home.delete().unwrap();
        home.assert_only_the_other_is_left();
    }
}

#[test]
fn deleted_profile_that_is_in_use_or_not_at_rest_is_not_touched() {
    let home = Home::new();
    let files = every_file(&home.path.join("profiles"));
    assert!(home
        .registry
        .delete_durable_for_good(GONE, |_| false, |_| Ok(()))
        .is_err());

    type Change = fn(&mut RegistryRecord);
    let changes: [Change; 5] = [
        |record| record.state = ProfileState::Attached,
        |record| record.state = ProfileState::Unavailable,
        |record| record.attachment_id = Some("attached".into()),
        |record| {
            record.process = Some(ProcessIdentity {
                pid: 1,
                start_token: "s8-1".into(),
            });
        },
        |record| record.quarantine = Some(QuarantineReason::AmbiguousOwnership),
    ];
    let at_rest = home.record(GONE).unwrap();
    for (index, change) in changes.into_iter().enumerate() {
        let set = |change: &dyn Fn(&mut RegistryRecord)| {
            home.registry
                .update_record(GONE, |record| {
                    change(record);
                    Ok(())
                })
                .unwrap();
        };
        set(&change);
        assert!(home.delete().is_err(), "change {index}");
        set(&|record| *record = at_rest.clone());
    }
    assert_eq!(every_file(&home.path.join("profiles")), files);
    assert_eq!(home.moved(), Vec::<String>::new());
    assert_eq!(home.delete().unwrap(), DurableDeletion::Deleted);
}

#[test]
fn deleted_profile_leftovers_go_only_under_the_exact_name() {
    let home = Home::new();
    let deleted = format!(".deleted-{}", "0f".repeat(16));
    fs::create_dir_all(home.path.join(&deleted).join("Default")).unwrap();
    fs::write(home.path.join(&deleted).join("Default/Cookies"), "x").unwrap();
    let kept = [
        ".deleted-".to_owned(),
        ".deleted-notes".to_owned(),
        format!(".deleted-{}", "0F".repeat(16)),
        format!(".removing-{}", "0f".repeat(16)),
        "deleted".to_owned(),
    ];
    // Some volumes don't tell upper from lower case, so keep the names apart.
    for name in kept.iter().filter(|name| !name.contains("0F")) {
        fs::create_dir(home.path.join(name)).unwrap();
    }

    assert_eq!(home.registry.finish_deletions().unwrap(), 0);

    assert!(!home.path.join(deleted).exists());
    for name in kept.iter().filter(|name| !name.contains("0F")) {
        assert!(home.path.join(name).is_dir(), "{name}");
    }
    assert!(!is_deleted_name(&kept[2]));
    assert_eq!(home.cookies(GONE), GONE);
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn deleted_profile_replaced_by_a_link_is_not_touched() {
        let home = Home::new();
        let folder = home.folder(GONE);
        let elsewhere = home.path.join("elsewhere");
        fs::rename(&folder, &elsewhere).unwrap();
        symlink(&elsewhere, &folder).unwrap();
        let files = every_file(&elsewhere);

        assert!(home.delete().is_err());

        assert_eq!(fs::read_link(&folder).unwrap(), elsewhere);
        assert_eq!(every_file(&elsewhere), files);
        assert!(home.record(GONE).is_some());
        assert_eq!(home.moved(), Vec::<String>::new());
    }

    /// The folder is checked, then another one or a link takes its name.
    #[test]
    fn deleted_profile_swapped_after_the_check_is_put_back_and_not_deleted() {
        for link in [false, true] {
            let home = Home::new();
            let folder = home.folder(GONE);
            let (original, foreign) = (home.path.join("original"), home.path.join("foreign"));
            fs::create_dir(&foreign).unwrap();
            fs::write(foreign.join("letter"), "someone else's").unwrap();
            let deleted = home.registry.delete_durable_for_good(
                GONE,
                |_| true,
                |step| {
                    if step == DeletionStep::Checked {
                        fs::rename(&folder, &original)?;
                        if link {
                            symlink(&foreign, &folder)?;
                        } else {
                            fs::rename(&foreign, &folder)?;
                        }
                    }
                    Ok(())
                },
            );
            assert!(deleted.is_err());
            assert_eq!(
                fs::read_to_string(folder.join("letter")).unwrap(),
                "someone else's"
            );
            assert_eq!(folder.is_symlink(), link);
            assert!(original.join("Default/Network/Cookies").is_file());
            assert!(home.record(GONE).is_some());
            assert_eq!(home.moved(), Vec::<String>::new());
        }
    }

    /// The wrong folder was moved and something else has its name by now.
    /// Neither replaces the other, and no later start deletes either.
    #[test]
    fn deleted_profile_never_goes_back_over_a_new_folder() {
        let mut home = Home::new();
        let folder = home.folder(GONE);
        let original = home.path.join("original");
        let deleted = home.registry.delete_durable_for_good(
            GONE,
            |_| true,
            |step| {
                match step {
                    DeletionStep::Checked => {
                        fs::rename(&folder, &original)?;
                        fs::create_dir(&folder)?;
                        fs::write(folder.join("letter"), "first")?;
                    }
                    DeletionStep::SetAside => {
                        fs::create_dir(&folder)?;
                        fs::write(folder.join("letter"), "second")?;
                    }
                    _ => unreachable!("the wrong folder must not be deleted"),
                }
                Ok(())
            },
        );
        assert!(deleted.is_err());
        home.start_again();
        assert_eq!(home.registry.finish_deletions().unwrap(), 0);
        assert!(home.delete().is_err());

        let moved = home.moved();
        assert_eq!(moved.len(), 1);
        assert!(moved[0].starts_with(".removing-"));
        let letter = |folder: &Path| fs::read_to_string(folder.join("letter")).unwrap();
        assert_eq!(letter(&home.path.join(&moved[0])), "first");
        assert_eq!(letter(&folder), "second");
        assert!(original.is_dir());
    }

    #[test]
    fn deleted_profile_removes_a_link_inside_it_but_not_what_it_leads_to() {
        let home = Home::new();
        let outside = home.path.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("letter"), "stays").unwrap();
        symlink(&outside, home.folder(GONE).join("Default/linked folder")).unwrap();
        symlink(
            outside.join("letter"),
            home.folder(GONE).join("linked file"),
        )
        .unwrap();
        // A link with the name of an interrupted deletion isn't one of ours.
        let named = home.path.join(format!(".deleted-{}", "ab".repeat(16)));
        symlink(&outside, &named).unwrap();

        assert_eq!(home.delete().unwrap(), DurableDeletion::Deleted);
        assert_eq!(home.registry.finish_deletions().unwrap(), 1);

        assert!(named.is_symlink());
        assert_eq!(fs::read_to_string(outside.join("letter")).unwrap(), "stays");
    }

    #[test]
    fn deleted_profile_loses_everything_but_what_cannot_be_removed() {
        let home = Home::new();
        // The removal doesn't go down this far.
        let nest = "n/".repeat(80);
        let folder = home.folder(GONE);
        fs::create_dir_all(folder.join(&nest)).unwrap();
        fs::write(folder.join(&nest).join("letter"), "too deep").unwrap();
        // The listing has no order, so there is something on both sides.
        for name in 0..20 {
            fs::write(folder.join(format!("file {name}")), GONE).unwrap();
        }

        assert_eq!(home.delete().unwrap(), DurableDeletion::FolderLeft);
        assert_eq!(home.registry.finish_deletions().unwrap(), 1);

        assert_eq!(home.record(GONE), None);
        let [left] = &home.moved()[..] else {
            panic!("one folder is left")
        };
        let files = every_file(&home.path.join(left));
        assert_eq!(files.len(), 1, "{files:?}");
        assert!(files.keys().all(|path| path.ends_with("n/letter")));
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    const SHARE_READ_AND_WRITE: u32 = 3;

    #[test]
    fn windows_deleted_profile_with_an_open_handle_stays_whole_until_a_later_start() {
        let mut home = Home::new();
        let folder = home.folder(GONE);
        let files = every_file(&folder);
        // As Chrome keeps the files of a running browser open.
        let open = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_AND_WRITE)
            .open(folder.join("Default/Network/Cookies"))
            .unwrap();

        assert!(home.delete().is_err());
        assert_eq!(every_file(&folder), files);
        assert!(home.record(GONE).is_some());
        assert_eq!(home.moved(), Vec::<String>::new());

        drop(open);
        home.start_again();
        assert_eq!(home.delete().unwrap(), DurableDeletion::Deleted);
        home.assert_only_the_other_is_left();
    }

    #[test]
    fn windows_deleted_profile_loses_everything_but_what_cannot_be_removed() {
        let home = Home::new();
        let folder = home.path.join(format!(".deleted-{}", "0f".repeat(16)));
        fs::create_dir_all(folder.join("Default/Network")).unwrap();
        for name in ["a", "Default/Network/Cookies", "Default/letter", "z"] {
            fs::write(folder.join(name), name).unwrap();
        }
        let open = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_AND_WRITE)
            .open(folder.join("Default/letter"))
            .unwrap();

        assert_eq!(home.registry.finish_deletions().unwrap(), 1);
        let left: Vec<_> = every_file(&folder).into_keys().collect();
        assert_eq!(left, [folder.join("Default").join("letter")]);

        drop(open);
        assert_eq!(home.registry.finish_deletions().unwrap(), 0);
        assert!(!folder.exists());
    }

    #[test]
    fn windows_deleted_profile_replaced_by_another_folder_is_not_touched() {
        for swap_after_check in [false, true] {
            let home = Home::new();
            let folder = home.folder(GONE);
            let original = home.path.join("original");
            let swap = || -> io::Result<()> {
                fs::rename(&folder, &original)?;
                fs::create_dir(&folder)?;
                fs::write(folder.join("letter"), "someone else's")
            };
            if !swap_after_check {
                swap().unwrap();
            }
            let deleted = home.registry.delete_durable_for_good(
                GONE,
                |_| true,
                |step| {
                    // The held handle doesn't let the folder be moved away.
                    if swap_after_check && step == DeletionStep::Checked {
                        assert!(swap().is_err());
                    }
                    Ok(())
                },
            );
            if swap_after_check {
                assert_eq!(deleted.unwrap(), DurableDeletion::Deleted);
            } else {
                assert!(deleted.is_err());
                assert_eq!(
                    fs::read_to_string(folder.join("letter")).unwrap(),
                    "someone else's"
                );
                assert!(home.record(GONE).is_some());
            }
        }
    }
}
