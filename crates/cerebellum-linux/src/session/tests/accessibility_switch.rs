use super::*;

async fn get(fixture: &mut ReplyFixture, value: bool, sender: &str) {
    let request = fixture.request(SERVICE, "Get").await;
    assert_eq!(request.header().path().unwrap().as_str(), A11Y_PATH);
    assert_eq!(
        request.body().deserialize::<(&str, &str)>().unwrap(),
        (A11Y_STATUS, A11Y_ENABLED)
    );
    fixture.reply(
        Message::method_return(&request.header())
            .sender(sender)
            .build(&Variant::from(value))
            .unwrap(),
    );
}

async fn owner_uid(fixture: &mut ReplyFixture, uid: u32) {
    let request = fixture.request(DAEMON, "GetConnectionUnixUser").await;
    assert_eq!(request.body().deserialize::<&str>().unwrap(), SERVICE);
    fixture.reply(
        Message::method_return(&request.header())
            .sender(DAEMON)
            .build(&uid)
            .unwrap(),
    );
}

#[tokio::test]
async fn off_is_set_true_once_on_the_checked_owner_then_read_back() {
    let (session, mut fixture) = ReplyFixture::new().await;
    let (reading, ()) = tokio::join!(enable_switch_on(&session, 42), async {
        reply_owner(&mut fixture, A11Y, DAEMON, SERVICE).await;
        get(&mut fixture, false, SERVICE).await;
        owner_uid(&mut fixture, 42).await;
        reply_owner(&mut fixture, A11Y, DAEMON, SERVICE).await;
        let request = fixture.request(SERVICE, "Set").await;
        assert_eq!(request.header().path().unwrap().as_str(), A11Y_PATH);
        let body = request.body();
        let (interface, name, value) = body.deserialize::<(&str, &str, OwnedVariant)>().unwrap();
        assert_eq!((interface, name), (A11Y_STATUS, A11Y_ENABLED));
        assert!(bool::try_from(value).unwrap());
        fixture.reply(
            Message::method_return(&request.header())
                .sender(SERVICE)
                .build(&())
                .unwrap(),
        );
        get(&mut fixture, true, SERVICE).await;
        reply_owner(&mut fixture, A11Y, DAEMON, SERVICE).await;
    });
    assert_eq!(reading, Some((false, true)));
    fixture.assert_no_request();
}

#[tokio::test]
async fn on_or_unattributed_is_never_set() {
    for (sender, expected) in [(SERVICE, Some((true, true))), (OTHER, None)] {
        let (session, mut fixture) = ReplyFixture::new().await;
        let (reading, ()) = tokio::join!(enable_switch_on(&session, 42), async {
            reply_owner(&mut fixture, A11Y, DAEMON, SERVICE).await;
            get(&mut fixture, true, sender).await;
        });
        assert_eq!(reading, expected);
        fixture.assert_no_request();
    }
}

#[tokio::test]
async fn a_different_account_or_changed_owner_is_never_set() {
    for uid in [42, 43] {
        let (session, mut fixture) = ReplyFixture::new().await;
        let (reading, ()) = tokio::join!(enable_switch_on(&session, 42), async {
            reply_owner(&mut fixture, A11Y, DAEMON, SERVICE).await;
            get(&mut fixture, false, SERVICE).await;
            owner_uid(&mut fixture, uid).await;
            if uid == 42 {
                reply_owner(&mut fixture, A11Y, DAEMON, OTHER).await;
            }
        });
        assert_eq!(reading, None);
        fixture.assert_no_request();
    }
    let address = format!(
        "unix:abstract=ck-switch-{}-{}",
        std::process::id(),
        NEXT_BUS.fetch_add(1, Ordering::Relaxed)
    );
    let _bus = Bus::start(&address);
    let env = Environment::from([("DBUS_SESSION_BUS_ADDRESS".into(), address)]);
    assert!(switch_session(&env, effective_uid()).await.is_some());
    assert!(switch_session(&env, effective_uid().wrapping_add(1))
        .await
        .is_none());
}

#[tokio::test]
#[ignore = "ci: needs at-spi2-core, dbus-daemon, gsettings and the GNOME desktop schemas"]
async fn native_launcher_persists_the_switch_in_gnome_settings() {
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let serial = NEXT_BUS.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(format!(
        "/tmp/ck-accessibility-switch-{}-{serial}",
        std::process::id()
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .unwrap();
    let dir = Scratch(path);
    let address = format!("unix:path={}/bus", dir.0.display());
    let _bus = Bus::start(&address);
    let env = Environment::from([("DBUS_SESSION_BUS_ADDRESS".into(), address.clone())]);

    let fixture_command = |program: &std::ffi::OsStr| {
        let mut command = Command::new(program);
        // GLib's file-backed settings use the real GNOME schema and write to
        // this directory, independent of anyone's dconf or session bus.
        command
            .env("HOME", &dir.0)
            .env("XDG_CONFIG_HOME", &dir.0)
            .env("XDG_RUNTIME_DIR", &dir.0)
            .env("GSETTINGS_BACKEND", "keyfile")
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .env_remove("AT_SPI_BUS_ADDRESS");
        command
    };
    let gnome_switch = || {
        let output = fixture_command("gsettings".as_ref())
            .args([
                "get",
                "org.gnome.desktop.interface",
                "toolkit-accessibility",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let launcher = std::env::var_os("CK_TEST_AT_SPI_LAUNCHER").unwrap_or_else(|| {
        [
            "/usr/libexec/at-spi-bus-launcher",
            "/usr/lib/at-spi2-core/at-spi-bus-launcher",
        ]
        .into_iter()
        .find(|launcher| Path::new(launcher).is_file())
        .expect("install at-spi2-core")
        .into()
    });
    assert_eq!(gnome_switch(), "false");
    let _launcher = Bus(fixture_command(&launcher).spawn().unwrap());
    let before = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(reading) = read_accessibility_switch(&env).await {
                break reading;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the launcher owns org.a11y.Bus");
    assert!(!before);

    let start = Instant::now();
    let changed = enable_accessibility_switch(&env).await;
    let elapsed = start.elapsed();
    assert_eq!(changed, Some((false, true)));
    assert_eq!(read_accessibility_switch(&env).await, Some(true));
    let persisted = gnome_switch();
    assert_eq!(persisted, "true");
    if let Some(path) = std::env::var_os("CK_TEST_AT_SPI_MEASUREMENT") {
        std::fs::write(
            path,
            format!("AT-SPI IsEnabled: {before} -> true in {elapsed:?}; GNOME toolkit-accessibility: {persisted}\n"),
        ).unwrap();
    }
}
