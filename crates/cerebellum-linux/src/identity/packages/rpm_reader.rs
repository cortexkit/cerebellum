use super::*;

/// What a protected rpm inventory says about the stable Chrome package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpmChromeStableStatus {
    NoDatabase,
    NotInstalled,
    Installed,
}

/// An installed rpm package that owns a browser's program file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpmBrowserOwner {
    pub name: String,
    /// `epoch:version-release`, without the epoch when the package has none.
    pub evr: String,
}

/// The browser packages that rpm can be asked about. A caller picks one of them
/// and can't name another package or file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpmBrowser {
    ChromeStable,
    FedoraChromium,
}

impl RpmBrowser {
    pub const fn package(self) -> &'static str {
        match self {
            Self::ChromeStable => "google-chrome-stable",
            Self::FedoraChromium => "chromium",
        }
    }

    /// The program file, not the script that starts it.
    pub const fn image(self) -> &'static str {
        match self {
            Self::ChromeStable => "/opt/google/chrome/chrome",
            Self::FedoraChromium => "/usr/lib64/chromium-browser/chromium-browser",
        }
    }
}

pub(super) enum RpmQuery<'a> {
    FileOwner(&'a Path),
    InstalledNames,
    DesktopPaths(&'a str),
    BrowserStatus(RpmBrowser),
    BrowserImageOwners(RpmBrowser),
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
            Self::InstalledNames => command.args(["-qa", "--qf", "%{NAME}\\n"]),
            Self::DesktopPaths(package) => {
                command.args(["-q", "--qf", "[%{FILENAMES:shescape}\\n]", "--", package])
            }
            // rpm cannot report ownership for some missing paths. Ask only
            // about the exact supported package, without accepting a name from callers.
            Self::BrowserStatus(browser) => {
                command.args(["-q", "--qf", "%{NAME}\\n", browser.package()])
            }
            // The caller can't choose the file here either.
            Self::BrowserImageOwners(browser) => {
                command.args(["--qf", "%{NAME}\\t%{EVR}\\n", "-qf", browser.image()])
            }
        };
    }

    pub(super) fn confirms_absence(&self, code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> bool {
        code == Some(1)
            && stderr.is_empty()
            && match self {
                Self::FileOwner(path) => rpm_reports_unowned(stdout, path),
                Self::InstalledNames => false,
                Self::DesktopPaths(package) => not_installed(stdout, package),
                Self::BrowserStatus(browser) => not_installed(stdout, browser.package()),
                Self::BrowserImageOwners(browser) => {
                    rpm_reports_unowned(stdout, Path::new(browser.image()))
                }
            }
    }
}

fn not_installed(stdout: &[u8], package: &str) -> bool {
    stdout == format!("package {package} is not installed\n").as_bytes()
}

#[derive(Debug)]
pub(super) struct DesktopPaths {
    db: PathBuf,
    stamp: Vec<RpmDbEntry>,
    by_name: HashMap<String, Vec<PathBuf>>,
}

fn desktop_db_stamp(root: &File, db: &Path) -> Result<Vec<RpmDbEntry>, Refusal> {
    let dir = walk(root, db, true).map_err(|_| AppIdentityUnproven)?;
    rpm_db_files(&dir, "read desktop path cache stamp", db).map_err(|_| AppIdentityUnproven)
}

impl Database {
    pub(in crate::identity) fn rpm_desktop_paths(
        &mut self,
        root: &File,
        name: &str,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
    ) -> Result<Vec<PathBuf>, Refusal> {
        if !package_name(name) {
            return Ok(Vec::new());
        }
        let Some(db) = rpm_database(root)? else {
            self.rpm_desktop = None;
            return Ok(Vec::new());
        };
        let stamp = desktop_db_stamp(root, &db)?;
        if self
            .rpm_desktop
            .as_ref()
            .is_none_or(|cache| cache.db != db || cache.stamp != stamp)
        {
            self.rpm_desktop = Some(DesktopPaths {
                db: db.clone(),
                stamp: stamp.clone(),
                by_name: HashMap::new(),
            });
        }
        let name = name.to_ascii_lowercase();
        if let Some(paths) = self
            .rpm_desktop
            .as_ref()
            .and_then(|cache| cache.by_name.get(&name))
        {
            return Ok(paths.clone());
        }
        let deadline = self.verify_rpm_reader(root, &db, &digest, None)?;
        let query = |query| query_rpm(root, &db, query, deadline).map_err(|_| AppIdentityUnproven);
        let names = query(RpmQuery::InstalledNames)?.unwrap_or_default();
        let names = std::str::from_utf8(&names).map_err(|_| AppIdentityUnproven)?;
        let mut paths = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for package in names
            .lines()
            .filter(|package| package.eq_ignore_ascii_case(&name))
        {
            if !seen.insert(package) {
                continue;
            }
            let output = query(RpmQuery::DesktopPaths(package))?.unwrap_or_default();
            let mut output = output.as_slice();
            while !output.is_empty() {
                check_rpm_time(deadline).map_err(|_| AppIdentityUnproven)?;
                if !output.starts_with(b"'") {
                    return Err(AppIdentityUnproven);
                }
                let path = rpm_path(&mut output)?;
                output = output.strip_prefix(b"\n").ok_or(AppIdentityUnproven)?;
                if path.ends_with(b".desktop") {
                    paths.push(PathBuf::from(OsString::from_vec(path)));
                }
            }
        }
        if desktop_db_stamp(root, &db)? != stamp {
            return Err(AppIdentityUnproven);
        }
        if let Some(cache) = &mut self.rpm_desktop {
            // A sequence of unmatched targets must not grow the cache forever.
            if cache.by_name.len() >= 128 {
                cache.by_name.clear();
            }
            cache.by_name.insert(name, paths.clone());
        }
        Ok(paths)
    }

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
        let browser = RpmBrowser::ChromeStable;
        let output = query_rpm(root, &db, RpmQuery::BrowserStatus(browser), deadline)
            .map_err(|_| AppIdentityUnproven)?;
        Ok(if browser_installed(browser, output.as_deref())? {
            RpmChromeStableStatus::Installed
        } else {
            RpmChromeStableStatus::NotInstalled
        })
    }

    pub(in crate::identity) fn rpm_browser_owners(
        &mut self,
        root: &File,
        browser: RpmBrowser,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
        deadline: Instant,
    ) -> Result<Vec<RpmBrowserOwner>, Refusal> {
        let Some(db) = rpm_database(root)? else {
            return Ok(Vec::new());
        };
        let deadline = self.verify_rpm_reader(root, &db, &digest, Some(deadline))?;
        single_browser_owners(browser, |query| {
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

fn browser_installed(browser: RpmBrowser, output: Option<&[u8]>) -> Result<bool, Refusal> {
    match output.map(|output| output.strip_suffix(b"\n")) {
        None => Ok(false),
        Some(Some(name)) if name == browser.package().as_bytes() => Ok(true),
        Some(_) => Err(AppIdentityUnproven),
    }
}

/// `query` is `None` when rpm says plainly that the package isn't installed, or
/// that no package owns the file.
fn single_browser_owners(
    browser: RpmBrowser,
    query: impl Fn(RpmQuery<'_>) -> Result<Option<Vec<u8>>, Refusal>,
) -> Result<Vec<RpmBrowserOwner>, Refusal> {
    // If the package is installed in two versions, rpm can name only one of them
    // as the file's owner. Asking for the package by name lists both, and that
    // is an error.
    let status = query(RpmQuery::BrowserStatus(browser))?;
    if !browser_installed(browser, status.as_deref())? {
        return Ok(Vec::new());
    }
    query(RpmQuery::BrowserImageOwners(browser))?
        .map_or(Ok(Vec::new()), |output| browser_owners(&output))
}

/// Every line of the answer has to be a package name and its version.
fn browser_owners(output: &[u8]) -> Result<Vec<RpmBrowserOwner>, Refusal> {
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
                Ok(RpmBrowserOwner {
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

    const BROWSERS: [RpmBrowser; 2] = [RpmBrowser::ChromeStable, RpmBrowser::FedoraChromium];

    #[test]
    fn two_installed_versions_of_a_browser_are_an_error() {
        for browser in BROWSERS {
            let installed = |output: &str| browser_installed(browser, Some(output.as_bytes()));
            let line = format!("{}\n", browser.package());
            assert_eq!(installed(&line), Ok(true));
            assert_eq!(browser_installed(browser, None), Ok(false));
            assert!(installed(&line.repeat(2)).is_err());
            for other in ["", "\n", browser.package(), "chromium-common\n"] {
                assert!(installed(other).is_err(), "{other:?}");
            }
        }
    }

    /// rpm names one owner of Chrome's file even when two versions are installed.
    #[test]
    fn the_owner_of_a_browsers_file_counts_only_if_one_version_is_installed() {
        for browser in BROWSERS {
            owner_counts_only_for_one_version(browser);
        }
    }

    fn owner_counts_only_for_one_version(browser: RpmBrowser) {
        let owners = |by_name: Result<Option<&[u8]>, Refusal>, by_file: Option<&[u8]>| {
            single_browser_owners(browser, |query| match query {
                RpmQuery::BrowserStatus(asked) if asked == browser => {
                    by_name.map(|answer| answer.map(<[u8]>::to_vec))
                }
                RpmQuery::BrowserImageOwners(asked) if asked == browser => {
                    Ok(by_file.map(<[u8]>::to_vec))
                }
                _ => panic!("a question about something else"),
            })
        };
        let name = browser.package();
        let (one, two, owner) = (
            format!("{name}\n"),
            format!("{name}\n{name}\n"),
            format!("{name}\t143.0-1\n"),
        );
        let one = Some(one.as_bytes());
        let two = Some(two.as_bytes());
        let owner = Some(owner.as_bytes());
        let found = owners(Ok(one), owner).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].evr, "143.0-1");

        assert_eq!(owners(Ok(two), owner), Err(AppIdentityUnproven));
        assert_eq!(
            owners(Err(AppIdentityUnproven), owner),
            Err(AppIdentityUnproven)
        );
        assert_eq!(owners(Ok(None), owner), Ok(vec![]));
        assert_eq!(owners(Ok(one), None), Ok(vec![]));
    }

    #[test]
    fn owners_keep_every_record_and_refuse_malformed_lines() {
        let owner = |name: &str, evr: &str| RpmBrowserOwner {
            name: name.into(),
            evr: evr.into(),
        };
        assert_eq!(
            browser_owners(b"google-chrome-stable\t143.0.7499.169-1\nother\t1:2-3\n"),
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
            assert!(browser_owners(malformed).is_err(), "{malformed:?}");
        }
    }

    #[test]
    fn an_unowned_chrome_image_needs_rpms_exact_answer() {
        let query = RpmQuery::BrowserImageOwners(RpmBrowser::ChromeStable);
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
        let query = RpmQuery::BrowserStatus(RpmBrowser::ChromeStable);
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
