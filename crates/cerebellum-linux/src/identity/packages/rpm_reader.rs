use super::*;

/// What a protected rpm inventory says about the stable Chrome package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpmChromeStableStatus {
    NoDatabase,
    NotInstalled,
    Installed,
}

const CHROME_STABLE_PACKAGE: &str = "google-chrome-stable";

pub(super) enum RpmQuery<'a> {
    FileOwner(&'a Path),
    ChromeStableStatus,
}

impl RpmQuery<'_> {
    pub(super) fn arguments(&self, command: &mut Command) {
        match self {
            // Only read digests for the package owning the file.
            Self::FileOwner(path) => command
                .args([
                    "--qf",
                    "%{NAME}\\t%{FILEDIGESTALGO}\\n[%{FILENAMES:shescape}\\t%{FILEDIGESTS}\\n]",
                    "-qf",
                ])
                .arg(path),
            // rpm cannot report ownership for some missing paths. Ask only
            // about the exact supported package, without accepting a name from callers.
            Self::ChromeStableStatus => {
                command.args(["-q", "--qf", "%{NAME}\\n", CHROME_STABLE_PACKAGE])
            }
        };
    }

    pub(super) fn confirms_absence(&self, code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> bool {
        code == Some(1)
            && stderr.is_empty()
            && match self {
                Self::FileOwner(path) => rpm_reports_unowned(stdout, path),
                Self::ChromeStableStatus => {
                    stdout == b"package google-chrome-stable is not installed\n"
                }
            }
    }
}

impl Database {
    pub(in crate::identity) fn rpm_chrome_stable_status(
        &mut self,
        root: &File,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
        deadline: Instant,
    ) -> Result<RpmChromeStableStatus, Refusal> {
        let Some(db) = rpm_database(root)? else {
            return Ok(RpmChromeStableStatus::NoDatabase);
        };
        let deadline = self.verify_rpm_reader(root, &db, &digest, Some(deadline))?;
        match query_rpm(root, &db, RpmQuery::ChromeStableStatus, deadline)
            .map_err(|_| AppIdentityUnproven)?
        {
            None => Ok(RpmChromeStableStatus::NotInstalled),
            Some(output) if output == b"google-chrome-stable\n" => {
                Ok(RpmChromeStableStatus::Installed)
            }
            Some(_) => Err(AppIdentityUnproven),
        }
    }

    pub(super) fn verify_rpm_reader(
        &mut self,
        root: &File,
        db: &Path,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
        caller_deadline: Option<Instant>,
    ) -> Result<Instant, Refusal> {
        let paths = candidates(Path::new(RPM));
        let from_dpkg = self.dpkg_record(root, &paths)?;
        if let Some(record) = &from_dpkg {
            verify_rpm_install(root, record, &digest)?;
        }
        let deadline = rpm_deadline(Instant::now(), caller_deadline);
        if from_dpkg.is_none() {
            // Use the rpm-native inventory only after checking rpm's own
            // installed checksum against that inventory.
            let record =
                rpm_records_for_paths(root, db, &paths, deadline)?.ok_or(AppIdentityUnproven)?;
            verify_rpm_install(root, &record, &digest)?;
        }
        Ok(deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_status_requires_exact_absence_with_exit_one_and_no_stderr() {
        let query = RpmQuery::ChromeStableStatus;
        let absent = b"package google-chrome-stable is not installed\n";
        assert!(query.confirms_absence(Some(1), absent, b""));
        for code in [None, Some(0), Some(2)] {
            assert!(!query.confirms_absence(code, absent, b""));
        }
        assert!(!query.confirms_absence(Some(1), absent, b"error: cannot open database\n"));
        assert!(!query.confirms_absence(Some(1), b"", absent));
        for stdout in [
            b"package google-chrome-stable is not installed".as_slice(),
            b"package google-chrome-stable is not installed\r\n",
            b"package google-chrome-stable is not installed\nwarning: db locked\n",
            b"package google-chrome-beta is not installed\n",
            b"package google-chrome-unstable is not installed\n",
            b"google-chrome-stable\n",
            b"file /opt/google/chrome/chrome is not owned by any package\n",
            b"",
        ] {
            assert!(!query.confirms_absence(Some(1), stdout, b""), "{stdout:?}");
        }
    }
}
