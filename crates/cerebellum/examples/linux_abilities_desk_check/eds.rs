use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use super::Check;

const PREFIX: &str = "ck-scratch-";
const HELPER: &str = include_str!("seed.py");

fn helper(action: &str, ids: &[String]) -> Result<String, &'static str> {
    let output = Command::new("/usr/bin/python3")
        .args(["-IB", "-c", HELPER, action])
        .args(ids)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        // Let the Rust guard handle terminal Ctrl-C. Wait for the seed helper
        // to finish before removal, so cleanup cannot race a later creation.
        .process_group(0)
        .output()
        .map_err(|_| "could not start Ubuntu EDS fixture helper")?;
    if !output.status.success() {
        return Err(match output.status.code() {
            Some(3) => "missing Ubuntu EDS introspection bindings",
            Some(4) => "could not reach the EDS registry on the session bus",
            Some(5) => "EDS refused scratch source or fixture setup",
            Some(6) => "EDS refused scratch source removal",
            _ => "EDS fixture helper failed",
        });
    }
    String::from_utf8(output.stdout).map_err(|_| "invalid EDS fixture helper output")
}

fn scratch_list() -> Result<Vec<String>, &'static str> {
    Ok(helper("list", &[])?
        .lines()
        .filter(|uid| uid.starts_with(PREFIX))
        .map(str::to_owned)
        .collect())
}

fn cleanup_targets(owned: &[String; 3], listed: &[String]) -> Vec<String> {
    owned
        .iter()
        .filter(|uid| uid.starts_with(PREFIX) && listed.contains(uid))
        .cloned()
        .collect()
}

pub(super) struct Cleanup {
    owned: [String; 3],
    armed: bool,
}

impl Cleanup {
    pub fn new(owned: [String; 3]) -> Self {
        Self {
            owned,
            armed: false,
        }
    }

    pub fn ids(&self) -> &[String; 3] {
        &self.owned
    }

    pub fn seed(&mut self) -> Check {
        if !scratch_list()?.is_empty() {
            return Err("pre-existing ck-scratch- source; no sources created");
        }
        self.armed = true;
        helper("seed", &self.owned)?;
        Ok(())
    }

    pub fn finish(&mut self) -> Check {
        let result = self.remove_and_verify();
        self.armed = false;
        result
    }

    fn remove_and_verify(&self) -> Check {
        if self.armed {
            let mut last_error = "scratch sources still present";
            for attempt in 0..3 {
                if attempt != 0 {
                    thread::sleep(Duration::from_millis(250));
                }
                let listed = scratch_list();
                // If listing is unavailable, the helper can still try exact
                // registry lookups. A fresh listing must prove absence.
                let targets =
                    cleanup_targets(&self.owned, listed.as_deref().unwrap_or(&self.owned));
                if !targets.is_empty() {
                    if let Err(error) = helper("remove", &targets) {
                        last_error = error;
                    }
                }
                match scratch_list() {
                    Ok(listed) if listed.is_empty() => return Ok(()),
                    Ok(_) => {}
                    Err(error) => last_error = error,
                }
            }
            return Err(last_error);
        }
        if scratch_list()?.is_empty() {
            Ok(())
        } else {
            Err("scratch sources still present")
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.remove_and_verify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_requires_an_exact_owned_uid_never_a_prefix_or_non_scratch_uid() {
        let owned = [
            "ck-scratch-run-calendar",
            "ck-scratch-run-tasks",
            "personal",
        ]
        .map(str::to_owned);
        let listed = [
            "ck-scratch-run-calendar",
            "ck-scratch-run-tasks-extra",
            "ck-scratch-other-calendar",
            "personal",
        ]
        .map(str::to_owned);
        assert_eq!(
            cleanup_targets(&owned, &listed),
            ["ck-scratch-run-calendar"]
        );
    }
}
