use super::*;

/// What the protected dpkg status inventory says about a named package.
/// An installed row does not establish ownership or integrity of any file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DpkgPackageStatus {
    NoDatabase,
    NotInstalled,
    Installed,
}

pub(in crate::identity) fn read_dpkg_package_status_at(
    root: &File,
    package: &str,
) -> Result<DpkgPackageStatus, Refusal> {
    if !package_name(package) {
        return Err(AppIdentityUnproven);
    }
    let Some(inventory) = DpkgInventory::open(root)? else {
        return Ok(DpkgPackageStatus::NoDatabase);
    };
    let bytes = inventory.read_status()?;
    let status = DpkgStatus::read(&bytes)?.package_status(package)?;
    inventory.check_current(root)?;
    Ok(status)
}

pub(super) struct DpkgInventory {
    status: File,
    status_stamp: ImageKey,
    pub(super) info: File,
    pub(super) info_stamp: ImageKey,
}

impl DpkgInventory {
    pub(super) fn open(root: &File) -> Result<Option<Self>, Refusal> {
        let path = Path::new(DPKG);
        let status = optional_owned(root, &path.join("status"))?;
        let info = optional_owned(root, &path.join("info"))?;
        Self::from_files(status, info)
    }

    /// Both files have passed the checks of owner and permissions.
    fn from_files(status: Option<File>, info: Option<File>) -> Result<Option<Self>, Refusal> {
        let refused = |_: io::Error| AppIdentityUnproven;
        let has_content = match &status {
            Some(status) => {
                let meta = status.metadata().map_err(refused)?;
                !meta.is_file() || meta.len() != 0
            }
            None => false,
        };
        let has_lists = match &info {
            Some(info) => has_package_lists(info).map_err(refused)?,
            None => false,
        };
        // dpkg has installed nothing here. Fedora has a package of the dpkg program,
        // for example to unpack .deb files, and it leaves three such states:
        // - It brings an empty status file and no info directory.
        // - Installing a .deb file adds the directory. Once that package is removed,
        //   only the file `format` is left there, and the status file is empty again.
        // - When rpm then removes the dpkg program, it deletes the empty status file,
        //   but not the directory, which it doesn't know.
        // Where dpkg does have packages, their lists show it even if the status file
        // is lost or has lost its content.
        if !has_content && !has_lists {
            return Ok(None);
        }
        // Lists without a status file, or the reverse, may be a partial installation
        // or an update. Neither establishes package absence.
        let (Some(status), Some(info)) = (status, info) else {
            return Err(AppIdentityUnproven);
        };
        let status_stamp = image_key(&status.metadata().map_err(refused)?);
        let info_stamp = image_key(&info.metadata().map_err(refused)?);
        Ok(Some(Self {
            status,
            status_stamp,
            info,
            info_stamp,
        }))
    }

    pub(super) fn read_status(&self) -> Result<Vec<u8>, Refusal> {
        regular_read(&self.status)
            .and_then(|file| read_limited(file, PKG_FILE_LIMIT))
            .map_err(|_| AppIdentityUnproven)
    }

    pub(super) fn check_current(&self, root: &File) -> Result<(), Refusal> {
        let path = Path::new(DPKG);
        for (name, stamp) in [("info", self.info_stamp), ("status", self.status_stamp)] {
            let current = walk(root, &path.join(name), true)
                .and_then(|file| file.metadata())
                .map_err(|_| AppIdentityUnproven)?;
            if image_key(&current) != stamp {
                return Err(AppIdentityUnproven);
            }
        }
        Ok(())
    }
}

/// Fails if `info` isn't a directory.
fn has_package_lists(info: &File) -> io::Result<bool> {
    for entry in fs::read_dir(fd_path(info))? {
        if entry?.file_name().as_encoded_bytes().ends_with(b".list") {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) struct DpkgStatus<'a>(HashMap<(&'a str, &'a str), &'a str>);

impl<'a> DpkgStatus<'a> {
    pub(super) fn read(bytes: &'a [u8]) -> Result<Self, Refusal> {
        let mut entries = HashMap::new();
        let text = std::str::from_utf8(bytes).map_err(|_| AppIdentityUnproven)?;
        if text.contains('\0') {
            return Err(AppIdentityUnproven);
        }
        for stanza in text.split("\n\n").filter(|stanza| !stanza.is_empty()) {
            let mut fields = HashMap::new();
            let mut previous = None;
            for line in stanza.lines() {
                if line.starts_with([' ', '\t']) {
                    if matches!(previous, None | Some("package" | "architecture" | "status")) {
                        return Err(AppIdentityUnproven);
                    }
                    continue;
                }
                let (name, value) = line.split_once(':').ok_or(AppIdentityUnproven)?;
                if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_graphic()) {
                    return Err(AppIdentityUnproven);
                }
                let name = name.to_ascii_lowercase();
                previous = Some(match name.as_str() {
                    "package" => "package",
                    "architecture" => "architecture",
                    "status" => "status",
                    _ => "other",
                });
                if fields
                    .insert(name, value.trim_start_matches([' ', '\t']))
                    .is_some()
                {
                    return Err(AppIdentityUnproven);
                }
            }
            let name = *fields
                .get("package")
                .filter(|name| package_name(name))
                .ok_or(AppIdentityUnproven)?;
            let arch = *fields
                .get("architecture")
                .filter(|arch| package_name(arch))
                .ok_or(AppIdentityUnproven)?;
            let status = *fields.get("status").ok_or(AppIdentityUnproven)?;
            if entries.insert((name, arch), status).is_some() {
                return Err(AppIdentityUnproven);
            }
        }
        Ok(Self(entries))
    }

    pub(super) fn require_installed(&self, package: &str) -> Result<(), Refusal> {
        let installed = if let Some((name, arch)) = package.split_once(':') {
            self.0
                .get(&(name, arch))
                .is_some_and(|status| is_installed(status))
        } else {
            let mut matches = self.0.iter().filter(|((name, _), _)| *name == package);
            matches
                .next()
                .is_some_and(|(_, status)| is_installed(status))
                && matches.next().is_none()
        };
        if !installed {
            return Err(AppIdentityUnproven);
        }
        Ok(())
    }

    fn package_status(&self, package: &str) -> Result<DpkgPackageStatus, Refusal> {
        // An empty status file could be truncated. It cannot establish absence.
        if self.0.is_empty() {
            return Err(AppIdentityUnproven);
        }
        let mut installed = false;
        for (&(name, _), status) in &self.0 {
            let absent = dpkg_reports_absent(status)?;
            if name != package {
                continue;
            }
            if is_installed(status) && !installed {
                installed = true;
            } else if !absent {
                // A partial install, broken package, or ambiguous architecture
                // cannot establish either an installed package or its absence.
                return Err(AppIdentityUnproven);
            }
        }
        Ok(if installed {
            DpkgPackageStatus::Installed
        } else {
            DpkgPackageStatus::NotInstalled
        })
    }
}

fn is_installed(status: &str) -> bool {
    matches!(status, "install ok installed" | "hold ok installed")
}

fn dpkg_reports_absent(status: &str) -> Result<bool, Refusal> {
    let mut fields = status.split(' ');
    let desired = fields.next();
    let error = fields.next();
    let state = fields.next();
    if !matches!(
        desired,
        Some("unknown" | "install" | "hold" | "deinstall" | "purge")
    ) || !matches!(error, Some("ok" | "reinstreq"))
        || fields.next().is_some()
    {
        return Err(AppIdentityUnproven);
    }
    match state {
        Some("not-installed" | "config-files") => Ok(error == Some("ok")),
        Some(
            "half-installed" | "unpacked" | "half-configured" | "triggers-awaited"
            | "triggers-pending" | "installed",
        ) => Ok(false),
        _ => Err(AppIdentityUnproven),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chromium_status(inventory: &str) -> Result<DpkgPackageStatus, Refusal> {
        DpkgStatus::read(inventory.as_bytes())?.package_status("chromium")
    }

    #[test]
    fn absence_needs_no_negative_package_row() {
        assert_eq!(
            chromium_status(
                "Package: chromium-browser\nArchitecture: amd64\nStatus: install ok installed\n"
            ),
            Ok(DpkgPackageStatus::NotInstalled)
        );
        assert_eq!(
            chromium_status(
                "Package: chromium\nArchitecture: amd64\nStatus: deinstall ok config-files\n"
            ),
            Ok(DpkgPackageStatus::NotInstalled)
        );
    }

    #[test]
    fn zero_entry_inventory_is_indeterminate() {
        for inventory in ["", "\n\n", "\n\n\n\n"] {
            assert_eq!(
                chromium_status(inventory),
                Err(AppIdentityUnproven),
                "{inventory:?}"
            );
        }
    }

    /// The real folder must belong to root, which a test can't arrange. The files
    /// here have the same content, and start after the check of the owner.
    #[test]
    fn a_missing_or_empty_status_file_means_no_database_only_without_package_lists() {
        let root = PathBuf::from(format!("/tmp/ck-dpkg-empty-{}", std::process::id()));
        let read = |status: Option<&str>, info: Option<&[&str]>| {
            fs::create_dir(&root).unwrap();
            if let Some(status) = status {
                fs::write(root.join("status"), status).unwrap();
            }
            if let Some(names) = info {
                fs::create_dir(root.join("info")).unwrap();
                for name in names {
                    fs::write(root.join("info").join(name), "1\n").unwrap();
                }
            }
            let inventory = DpkgInventory::from_files(
                status.map(|_| open_path(&root.join("status")).unwrap()),
                info.map(|_| open_path(&root.join("info")).unwrap()),
            );
            let status = inventory.and_then(|inventory| match inventory {
                None => Ok(DpkgPackageStatus::NoDatabase),
                Some(inventory) => {
                    let bytes = inventory.read_status()?;
                    DpkgStatus::read(&bytes)?.package_status("google-chrome-stable")
                }
            });
            fs::remove_dir_all(&root).unwrap();
            status
        };
        let no_database = Ok(DpkgPackageStatus::NoDatabase);
        let installed = "Package: tiny\nArchitecture: all\nStatus: install ok installed\n";

        // Fedora's dpkg package: installed, used, and removed again.
        assert_eq!(read(Some(""), None), no_database);
        assert_eq!(read(Some(""), Some(&["format"])), no_database);
        assert_eq!(read(None, Some(&["format"])), no_database);
        assert_eq!(read(None, None), no_database);

        // Debian with a status file that is lost or has lost its content.
        let debian: &[&str] = &["format", "tiny.list", "tiny.md5sums"];
        assert_eq!(read(None, Some(debian)), Err(AppIdentityUnproven));
        assert_eq!(read(Some(""), Some(debian)), Err(AppIdentityUnproven));
        // Any content counts, also when it names no package.
        assert_eq!(read(Some("\n"), None), Err(AppIdentityUnproven));
        assert_eq!(
            read(Some("\n"), Some(&["format"])),
            Err(AppIdentityUnproven)
        );
        assert_eq!(read(Some(installed), None), Err(AppIdentityUnproven));
        assert_eq!(
            read(Some(installed), Some(debian)),
            Ok(DpkgPackageStatus::NotInstalled)
        );
    }

    #[test]
    fn installed_status_is_read_without_an_image() {
        assert_eq!(
            chromium_status("Package: chromium\nArchitecture: amd64\nStatus: hold ok installed\n"),
            Ok(DpkgPackageStatus::Installed)
        );
    }

    #[test]
    fn indeterminate_inventory_does_not_report_absence() {
        let package = "Package: chromium\nArchitecture: amd64\n";
        let installed = format!("{package}Status: install ok installed\n");
        for inventory in [
            package.to_owned(),
            format!("{package}Status: install ok unpacked\n"),
            format!("{package}Status: install reinstreq not-installed\n"),
            format!("{package}Status: purge ok installed\n"),
            format!("{package}Status: install ok\n"),
            format!("{installed}\n{package}Status: purge ok not-installed\n"),
            format!("{installed}\nPackage: chromium\nArchitecture: arm64\nStatus: install ok installed\n"),
            "Package: unrelated\nArchitecture: amd64\nStatus: unknown state\n".to_owned(),
        ] {
            assert_eq!(chromium_status(&inventory), Err(AppIdentityUnproven), "{inventory}");
        }
    }
}
