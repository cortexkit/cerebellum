use super::*;

/// What a protected rpm inventory says about the stable Chrome package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpmChromeStableStatus {
    NoDatabase,
    NotInstalled,
    Installed,
}

/// An installed rpm package that owns Google Chrome's program file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpmChromeOwner {
    pub name: String,
    /// `epoch:version-release`, without the epoch when the package has none.
    pub evr: String,
}

const CHROME_STABLE_PACKAGE: &str = "google-chrome-stable";
const CHROME_STABLE_IMAGE: &str = "/opt/google/chrome/chrome";

pub(super) enum RpmQuery<'a> {
    FileOwner(&'a Path),
    ChromeStableStatus,
    ChromeImageOwners,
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
            // The caller can't choose the file here either.
            Self::ChromeImageOwners => {
                command.args(["--qf", "%{NAME}\\t%{EVR}\\n", "-qf", CHROME_STABLE_IMAGE])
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
                Self::ChromeImageOwners => {
                    rpm_reports_unowned(stdout, Path::new(CHROME_STABLE_IMAGE))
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
        let output = query_rpm(root, &db, RpmQuery::ChromeStableStatus, deadline)
            .map_err(|_| AppIdentityUnproven)?;
        chrome_stable_status(output.as_deref())
    }

    pub(in crate::identity) fn rpm_chrome_owners(
        &mut self,
        root: &File,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
        deadline: Instant,
    ) -> Result<Vec<RpmChromeOwner>, Refusal> {
        let Some(db) = rpm_database(root)? else {
            return Ok(Vec::new());
        };
        let deadline = self.verify_rpm_reader(root, &db, &digest, Some(deadline))?;
        single_chrome_owners(|query| {
            query_rpm(root, &db, query, deadline).map_err(|_| AppIdentityUnproven)
        })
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

fn chrome_stable_status(output: Option<&[u8]>) -> Result<RpmChromeStableStatus, Refusal> {
    match output {
        None => Ok(RpmChromeStableStatus::NotInstalled),
        Some(b"google-chrome-stable\n") => Ok(RpmChromeStableStatus::Installed),
        Some(_) => Err(AppIdentityUnproven),
    }
}

/// `query` is `None` when rpm says plainly that the package isn't installed, or
/// that no package owns the file.
fn single_chrome_owners(
    query: impl Fn(RpmQuery<'_>) -> Result<Option<Vec<u8>>, Refusal>,
) -> Result<Vec<RpmChromeOwner>, Refusal> {
    // If the package is installed in two versions, rpm can name only one of them
    // as the file's owner. Asking for the package by name lists both, and that
    // is an error.
    let status = query(RpmQuery::ChromeStableStatus)?;
    if chrome_stable_status(status.as_deref())? != RpmChromeStableStatus::Installed {
        return Ok(Vec::new());
    }
    query(RpmQuery::ChromeImageOwners)?.map_or(Ok(Vec::new()), |output| chrome_owners(&output))
}

/// Every line of the answer has to be a package name and its version.
fn chrome_owners(output: &[u8]) -> Result<Vec<RpmChromeOwner>, Refusal> {
    std::str::from_utf8(output)
        .ok()
        .and_then(|output| output.strip_suffix('\n'))
        .ok_or(AppIdentityUnproven)?
        .split('\n')
        .map(|line| match line.split_once('\t') {
            Some((name, evr))
                if package_name(name)
                    && !evr.is_empty()
                    && evr.bytes().all(|byte| byte.is_ascii_graphic()) =>
            {
                Ok(RpmChromeOwner {
                    name: name.to_owned(),
                    evr: evr.to_owned(),
                })
            }
            _ => Err(AppIdentityUnproven),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_installed_chrome_versions_are_an_error() {
        assert_eq!(
            chrome_stable_status(Some(b"google-chrome-stable\n")),
            Ok(RpmChromeStableStatus::Installed)
        );
        assert!(
            chrome_stable_status(Some(b"google-chrome-stable\ngoogle-chrome-stable\n")).is_err()
        );
        assert!(chrome_stable_status(Some(b"")).is_err());
    }

    /// rpm names one owner of Chrome's file even when two versions are installed.
    #[test]
    fn the_owner_of_chromes_file_counts_only_if_one_version_is_installed() {
        let owners = |by_name: Result<Option<&[u8]>, Refusal>, by_file: Option<&[u8]>| {
            single_chrome_owners(|query| match query {
                RpmQuery::ChromeStableStatus => by_name.map(|answer| answer.map(<[u8]>::to_vec)),
                RpmQuery::ChromeImageOwners => Ok(by_file.map(<[u8]>::to_vec)),
                RpmQuery::FileOwner(path) => panic!("unexpected question about {path:?}"),
            })
        };
        let one: Option<&[u8]> = Some(b"google-chrome-stable\n");
        let owner: Option<&[u8]> = Some(b"google-chrome-stable\t143.0-1\n");
        let found = owners(Ok(one), owner).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].evr, "143.0-1");

        let two: Option<&[u8]> = Some(b"google-chrome-stable\ngoogle-chrome-stable\n");
        assert_eq!(owners(Ok(two), owner), Err(AppIdentityUnproven));
        assert_eq!(
            owners(Err(AppIdentityUnproven), owner),
            Err(AppIdentityUnproven)
        );
        assert_eq!(owners(Ok(None), owner), Ok(vec![]));
        assert_eq!(owners(Ok(one), None), Ok(vec![]));
    }

    #[test]
    fn chrome_owners_keep_every_record_and_refuse_malformed_lines() {
        let owner = |name: &str, evr: &str| RpmChromeOwner {
            name: name.into(),
            evr: evr.into(),
        };
        assert_eq!(
            chrome_owners(b"google-chrome-stable\t143.0.7499.169-1\nother\t1:2-3\n"),
            Ok(vec![
                owner("google-chrome-stable", "143.0.7499.169-1"),
                owner("other", "1:2-3")
            ])
        );
        for malformed in [
            b"".as_slice(),
            b"\n",
            b"google-chrome-stable\t143.0-1",
            b"google-chrome-stable\n",
            b"google-chrome-stable\t\n",
            b"google chrome\t143.0-1\n",
            b"google-chrome-stable\t143.0-1\t\n",
            b"google-chrome-stable\t143.0-1\n\n",
            b"google-chrome-stable\t143.0-\xff\n",
        ] {
            assert!(chrome_owners(malformed).is_err(), "{malformed:?}");
        }
    }

    #[test]
    fn an_unowned_chrome_image_needs_rpms_exact_answer() {
        let query = RpmQuery::ChromeImageOwners;
        let unowned = b"file /opt/google/chrome/chrome is not owned by any package\n";
        assert!(query.confirms_absence(Some(1), unowned, b""));
        assert!(!query.confirms_absence(Some(1), unowned, b"error: db"));
        assert!(!query.confirms_absence(
            Some(1),
            b"file /opt/other is not owned by any package\n",
            b""
        ));
    }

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
