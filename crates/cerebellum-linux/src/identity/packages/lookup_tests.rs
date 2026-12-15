use super::*;

thread_local! {
    pub(super) static RPM_DATABASE_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn dpkg_only_lookup_never_probes_an_rpm_database() {
    // Use a root-owned tree with no package inventories, without requiring
    // privileged fixture setup or reading the host's package database.
    let root = open_path(Path::new("/proc")).unwrap();
    let mut image = File::open("/proc/self/status").unwrap();
    let mut packages = Database::default();
    let mut read = |source| {
        packages.launch_package_reading_with(
            &root,
            Path::new("/example"),
            &mut image,
            |_, _, _| panic!("the path has no package checksum"),
            source,
            None,
        )
    };
    let before = RPM_DATABASE_PROBES.get();
    assert!(read(PackageSource::DpkgOnly).unwrap().is_none());
    assert_eq!(RPM_DATABASE_PROBES.get(), before);

    assert!(read(PackageSource::DpkgOrRpm).unwrap().is_none());
    assert_eq!(RPM_DATABASE_PROBES.get(), before + 1);
}

#[test]
fn rpm_status_query_keeps_missing_database_distinct_from_package_absence() {
    let root = open_path(Path::new("/proc")).unwrap();
    let status = Database::default().rpm_chrome_stable_status(
        &root,
        |_, _, _| panic!("a missing inventory cannot supply a checksum"),
        Instant::now() + RPM_QUERY_LIMIT,
    );
    assert_eq!(status, Ok(RpmChromeStableStatus::NoDatabase));
}
