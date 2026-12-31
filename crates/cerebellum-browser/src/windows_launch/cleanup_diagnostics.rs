//! Read-only diagnostics after Windows refuses to delete a test scratch tree.

use std::fmt::Write as _;
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use cerebellum_windows::{
    identity::checked_path_forms, restart_manager_file_holders, retain_process_handle_for_image,
    ProcessStartTime,
};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

pub fn report(root: &Path) -> String {
    let mut report = String::from("Paths remaining after the failed removal:\n");
    let mut files = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(path) = pending.pop() {
        let _ = writeln!(report, "  {path:?}");
        let result = fs::symlink_metadata(&path).and_then(|metadata| {
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Ok(());
            }
            if metadata.is_file() {
                files.push(path.clone());
            } else if metadata.is_dir() {
                for entry in fs::read_dir(&path)? {
                    pending.push(entry?.path());
                }
            }
            Ok(())
        });
        if let Err(error) = result {
            let _ = writeln!(report, "    could not inspect {path:?}: {error}");
        }
    }

    describe_holders(&mut report, &files);
    report
}

fn describe_holders(report: &mut String, files: &[PathBuf]) {
    let files: Vec<_> = files
        .iter()
        .filter_map(|path| match checked_path_forms(path.as_os_str()) {
            Ok(forms) => Some(forms.spawn().to_owned()),
            Err(error) => {
                let _ = writeln!(report, "Restart Manager: skipping {path:?}: {error:?}");
                None
            }
        })
        .collect();
    if files.is_empty() {
        report.push_str("Restart Manager: no remaining regular files to query\n");
        return;
    }
    match restart_manager_file_holders(&files) {
        Ok(holders) if holders.is_empty() => {
            report.push_str("Restart Manager: no file holders reported at query time\n");
        }
        Ok(holders) => {
            report.push_str("Restart Manager file holders:\n");
            for holder in holders {
                let pid = holder.pid;
                let image = image(pid, holder.start_time);
                let kind = match holder.app_type {
                    0 => "unknown",
                    1 => "main window",
                    2 => "other window",
                    3 => "service",
                    4 => "Explorer",
                    5 => "console",
                    1000 => "critical",
                    _ => "unrecognized",
                };
                let _ = writeln!(
                    report,
                    "  PID={pid} image={image:?} app={:?} type={kind} ({}) service={:?}",
                    holder.app_name, holder.app_type, holder.service_name,
                );
            }
        }
        Err(error) => {
            let _ = writeln!(report, "Restart Manager: {error}");
        }
    }
}

fn image(pid: u32, start_time: u64) -> Option<PathBuf> {
    let handle = retain_process_handle_for_image(pid).ok()?;
    // The holder may have exited and its numeric PID may already name another process.
    if handle.creation_time() != ProcessStartTime::Started(start_time) {
        return None;
    }
    handle.image_path().ok()
}

#[test]
fn test_home_removal_failure_names_the_leftover_file() {
    use std::os::windows::fs::OpenOptionsExt;

    let home = super::attachment_tests::TestHome::new();
    let root = home.0.clone();
    let locked_path = root.join("held-open.txt");
    let handle = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE, not FILE_SHARE_DELETE
        .open(&locked_path)
        .unwrap();

    let result = std::panic::catch_unwind(|| drop(home));
    drop(handle);
    if root.exists() {
        fs::remove_dir_all(&root).unwrap();
    }

    let failure = result.expect_err("cleanup succeeded despite the open file");
    let message = failure.downcast_ref::<String>().unwrap();
    assert!(message.contains(&root.display().to_string()), "{message}");
    assert!(message.contains(&format!("{locked_path:?}")), "{message}");
    assert!(message.contains("Restart Manager"), "{message}");
}
