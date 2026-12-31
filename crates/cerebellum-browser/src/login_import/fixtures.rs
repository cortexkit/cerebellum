use super::*;

pub(super) struct TestRoot(PathBuf);

impl TestRoot {
    pub(super) fn new(label: &str) -> Self {
        let path = unique_path(&std::env::temp_dir(), &format!("login-import-test-{label}"));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
#[derive(Clone, Copy)]
pub(super) struct Cookie<'a> {
    pub(super) host: &'a str,
    pub(super) name: &'a str,
    pub(super) path: &'a str,
    pub(super) persistent: bool,
    pub(super) encrypted: &'a [u8],
}

pub(super) fn source(id: &'static str, name: &'static str, root: &Path) -> BrowserSource {
    let executable = root.join(format!("{id}-browser"));
    fs::write(&executable, b"fixture executable").unwrap();
    BrowserSource {
        id,
        display_name: name,
        data_directory: PathBuf::from(id),
        executable,
    }
}

#[cfg(unix)]
pub(super) fn cookie_store(application_support: &Path, source: &BrowserSource) -> PathBuf {
    application_support
        .join(&source.data_directory)
        .join(COOKIES_RELATIVE_PATH)
}

#[cfg(unix)]
pub(super) fn create_store(path: &Path, cookies: &[Cookie<'_>]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut sql = String::from(
        "CREATE TABLE cookies(\
         host_key TEXT NOT NULL,\
         name TEXT NOT NULL,\
         path TEXT NOT NULL,\
         has_expires INTEGER NOT NULL,\
         encrypted_value BLOB NOT NULL,\
         value TEXT NOT NULL DEFAULT '');",
    );
    for cookie in cookies {
        let encrypted = cookie
            .encrypted
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        sql.push_str(&format!(
            "INSERT INTO cookies(host_key,name,path,has_expires,encrypted_value,value) \
             VALUES({},{},{},{},X'{}','');",
            sql_literal(cookie.host),
            sql_literal(cookie.name),
            sql_literal(cookie.path),
            u8::from(cookie.persistent),
            encrypted,
        ));
    }
    sqlite_write(Path::new(SQLITE_PROGRAM), path, &sql).unwrap();
}

#[cfg(unix)]
pub(super) fn encrypted_hex(path: &Path, name: &str) -> String {
    sqlite_read(
        Path::new(SQLITE_PROGRAM),
        path,
        &format!(
            "SELECT hex(encrypted_value) FROM cookies WHERE name = {};",
            sql_literal(name)
        ),
    )
    .unwrap()
    .trim()
    .to_string()
}

#[cfg(unix)]
pub struct OpenImportProfile {
    root: TestRoot,
    chrome: BrowserSource,
    data: PathBuf,
    profile: PathBuf,
}

#[cfg(unix)]
impl OpenImportProfile {
    pub fn create() -> Self {
        let root = TestRoot::new("open-session");
        let chrome = source("chrome", "Chrome", root.path());
        let data = root.path().join("data");
        create_store(
            &cookie_store(&data, &chrome),
            &[Cookie {
                host: ".x.com",
                name: "session",
                path: "/",
                persistent: true,
                encrypted: b"secret",
            }],
        );
        let profile = root.path().join("managed/profile");
        fs::create_dir_all(&profile).unwrap();
        Self {
            root,
            chrome,
            data,
            profile,
        }
    }

    pub fn executable(&self) -> &Path {
        &self.chrome.executable
    }

    pub fn plan(
        &self,
        agent: &str,
        events: &Arc<std::sync::Mutex<Vec<&'static str>>>,
    ) -> LoginImportPlan {
        let PreparedImport::Ready(plan) = prepare_import(
            "https://x.com",
            agent,
            &self.chrome.executable,
            DurableProfileLocation {
                managed_root: self.root.path().join("managed"),
                profile_directory: self.profile.clone(),
            },
            ImportSettings::for_test(
                PathBuf::from(SQLITE_PROGRAM),
                self.data.clone(),
                self.root.path().join("safari"),
                vec![self.chrome.clone()],
            ),
        ) else {
            panic!("plan")
        };
        assert!(plan.permits_transfer(Some("transfer:chrome")));
        let copy_events = events.clone();
        plan.with_profile_write_observer_for_test(Arc::new(move |_: &Path| {
            let mut events = copy_events.lock().unwrap();
            assert_eq!(
                *events,
                ["close"],
                "copy must follow graceful close and precede launch"
            );
            events.push("copy");
            Ok(())
        }))
    }

    pub fn copied_value(&self) -> String {
        encrypted_hex(&self.profile.join(COOKIES_RELATIVE_PATH), "session")
    }
}
