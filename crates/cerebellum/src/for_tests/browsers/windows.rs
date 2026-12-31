use crate::browser_choice::{
    BrowserChoice, BrowserProduct, BrowserSettings, BrowserTiming, PlaneInputs,
};
use crate::browser_launch_service::ProductionLaunchService;
use crate::windows_launch::discovery::{DiscoveryRoots, CHROME_PUBLISHER};
use crate::*;
use cerebellum_browser::for_tests::windows::{
    install_trace, open_test_root, publish_recovery, set_session_active, AutomaticHooks,
    LaunchTrace,
};
use cerebellum_browser::for_tests::{set_hooks, ConstructionHooks};
use std::path::Path;

pub fn planes_with_test_root(
    health: Arc<HealthState>,
    config: BrowserConfig,
    home: &Path,
    roots: DiscoveryRoots,
    environment: Vec<(OsString, OsString)>,
    hosted: bool,
) -> Result<(Planes, Arc<ProductionLaunchService>), browser_launch::BrowserLaunchRecoveryFailure> {
    Planes::with_windows_browser_test_root(health, config, home, roots, environment, hosted)
}

pub fn enforce_windows_browser_refusals(planes: &Planes) -> bool {
    super::require_browser_planes(planes);
    planes.enforce_windows_browser_refusals()
}

pub fn use_call_record_storage(
    planes: &mut Planes,
    storage: journal::call_records::InMemoryCallRecordStorage,
) {
    super::require_browser_planes(planes);
    planes.calls = Arc::new(journal::call_records::CallRecords::open(
        Box::new(storage),
        0,
    ));
    assert!(planes
        .calls
        .display
        .set(Arc::downgrade(&planes.routes.display))
        .is_ok());
}

pub fn recorded_display(
    planes: &Planes,
) -> std::sync::MutexGuard<'_, Vec<cortexkit_role_tool_display::DisplayWrite>> {
    super::require_browser_planes(planes);
    planes.routes.display.recorded()
}

pub async fn exchange_browser_frame(planes: &Planes, frame: Frame) -> Vec<u8> {
    super::require_browser_planes(planes);
    // A previous connection's writer has closed its delivery state; keep
    // the browser session and routes but use a fresh connection for this call.
    let mut planes = planes.clone();
    planes.egress_deadlines = Arc::default();
    planes
        .egress_deadlines
        .install_display(planes.routes.display.clone());
    let (tx, rx) = mpsc::channel(8);
    let mut bytes = Vec::new();
    let write = crate::egress::drain_writer(&mut bytes, rx, planes.egress_deadlines.clone());
    assert!(Box::pin(crate::handle_frame(frame, &tx, &planes))
        .await
        .unwrap());
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(45), write)
        .await
        .expect("fixture call and reply flush finish")
        .unwrap();
    bytes
}

pub mod detection {
    pub use crate::management_dispatch::browser_detect::fixture::{body, query_reply, status};
    use crate::{browser_choice::BrowserProduct, Planes};
    use cerebellum_browser::for_tests::resolution::{ResolutionBudget, ResolutionFailure};

    pub fn inject(
        planes: &mut Planes,
        supported: bool,
        resolve: impl Fn(BrowserProduct, ResolutionBudget) -> Result<(), ResolutionFailure>
            + Send
            + Sync
            + 'static,
    ) {
        super::super::require_browser_planes(planes);
        use crate::management_dispatch::browser_detect::fixture;
        planes
            .routes
            .insert(fixture::CHANNEL, 1, fixture::desktop());
        fixture::inject(planes, supported, resolve);
    }
}

pub fn automatic_choice() -> BrowserChoice {
    BrowserChoice::Automatic {
        product: BrowserProduct::ChromeStable,
    }
}

pub fn service_fixture(
    home: &Path,
    roots: DiscoveryRoots,
    choice: BrowserChoice,
    hooks: AutomaticHooks,
    active_override: Option<bool>,
    hosted: bool,
) -> (Planes, Arc<ProductionLaunchService>, Arc<LaunchTrace>) {
    let config = match &choice {
        BrowserChoice::Explicit(crate::BrowserSurface::Available(config)) => config.clone(),
        BrowserChoice::Automatic { .. } => BrowserTiming::default().into_pathless_config(),
        _ => panic!("choose a launchable fixture mode"),
    };
    let mut environment: Vec<_> = std::env::vars_os().collect();
    environment.push((
        "LOCALAPPDATA".into(),
        cerebellum_windows::current_local_app_data_path()
            .unwrap()
            .into_os_string(),
    ));
    let service = Arc::new(open_test_root(config, home, roots, environment).unwrap());
    set_session_active(&service, active_override);
    let trace = Arc::new(LaunchTrace::default());
    install_trace(&service, trace.clone());
    let fixture = service.clone();
    let mut input = PlaneInputs::new(
        BrowserSettings {
            choice,
            timing: BrowserTiming::default(),
        },
        true,
    );
    set_hooks(
        &mut input,
        ConstructionHooks {
            windows_automatic: Some(hooks),
            open_launch: Some(Box::new(move |_, _, registry| {
                publish_recovery(&fixture, registry);
                fixture
            })),
        },
    );
    let open = if hosted {
        super::hosted_browser_planes
    } else {
        super::construct_browser_planes
    };
    let planes = open(Arc::new(HealthState::new()), input);
    (planes, service, trace)
}
