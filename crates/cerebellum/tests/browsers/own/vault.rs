use std::{path::PathBuf, sync::Arc};

use crate::browser::fill::{admitted, FILL_LOGIN, FILL_LOGIN_ENABLED};
use crate::browser::BrowserPlane;
use crate::vault_transport::production_login_material_source;

/// The switch is on, and it admits `browser.fill_login` only together
/// with a source: the real one a running module's plane is given. A
/// plane built for tests has none, so it still does not serve the fill.
#[test]
fn production_switch_admits_only_with_the_real_source_installed() {
    const { assert!(FILL_LOGIN_ENABLED) };
    let source = production_login_material_source(
        PathBuf::from("unread-connection-file"),
        "cerebellum".into(),
    );
    assert!(source.enabled());
    let plane = BrowserPlane::new().with_login_material_source(Some(source));
    assert!(plane.login_material_source().is_some());
    assert_eq!(admitted(FILL_LOGIN, &plane, true), Some(FILL_LOGIN));
    // Without a configured browser there is nothing to fill into.
    assert_eq!(admitted(FILL_LOGIN, &plane, false), None);

    let test_plane = BrowserPlane::new();
    assert!(test_plane.login_material_source().is_none());
    assert_eq!(admitted(FILL_LOGIN, &test_plane, true), None);
    let planes =
        crate::isolated_test_planes(&Arc::new(cerebellum_core::health::HealthState::new()));
    assert!(planes.browser.login_material_source().is_none());
    assert_eq!(admitted(FILL_LOGIN, &planes.browser, true), None);
}
