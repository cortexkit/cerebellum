//! Isolated planes with the real worker of Mail to one address and a fake Mail.

use std::{path::PathBuf, sync::Arc};

use cerebellum_ability::{items::Address, tokens::Platform};
use subc_protocol::{
    call_mode::CallMode,
    peer::OperatorApp,
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};

use crate::{
    ability::AbilityPlane,
    ability_grants::AbilityGrants,
    cingulate_client::{desk::ConsentDesk, features::CingulateFeatures, ScriptedCingulate},
    email_rules::{self, ComputerId},
    journal::call_records::{CallRecords, InMemoryCallRecordStorage},
    mail_address::{
        fake::{FakeMail, Message},
        tool, MailWorker, State,
    },
    AcceptedBindFacts, HealthState, Planes,
};

pub use cerebellum_ability::package::MAIL_ADDRESS;

pub const AGENT: &str = "fixture-mail-reader";
/// The Fonso's head session, as its scope is named on the route.
pub const HEAD_SCOPE: &str = "fixture-reader-head";
/// The automation that acts for the Fonso.
pub const FLOW_SCOPE: &str = "fixture-reader-flow";
pub const ADDRESS: &str = "saved-address-marker@example.org";
pub const OTHER_ADDRESS: &str = "next-address-marker@example.org";

/// The routes: the desktop's settings, Agent Coordination, the Fonso and its
/// automation.
pub const SETTINGS: u16 = 61;
pub const COORDINATION: u16 = 62;
pub const HEAD: u16 = 63;
pub const FLOW: u16 = 64;

/// What no journal, call record or diagnostic may contain, apart from the ids
/// and cursors a run is given.
pub const MARKERS: &[&str] = &[
    ADDRESS,
    OTHER_ADDRESS,
    ACCOUNT,
    "private-message-id",
    "Private Sender Name",
    "private-sender@example.net",
    "private-subject-marker",
    "private-text-marker",
    "private-reply-marker",
];
const SENDER: &str = "private-sender@example.net";
const ACCOUNT: &str = "private-inbox-account";

pub struct Fixture {
    pub planes: Planes,
    pub call_file: InMemoryCallRecordStorage,
    /// Approvals, which shows the cards for replies.
    pub service: Arc<ScriptedCingulate>,
    mail: FakeMail,
}

impl Fixture {
    /// None if this build was compiled without the ability's release key: then
    /// it serves neither the ability nor the tool. The files about email lie
    /// beside `rules`.
    pub fn new(rules: PathBuf) -> Option<Self> {
        if !tool::served(Platform::MacOs) {
            return None;
        }
        let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
        let call_file = InMemoryCallRecordStorage::new();
        planes.calls = Arc::new(CallRecords::open(
            Box::new(call_file.clone()),
            crate::wall_clock_ms(),
        ));
        let management = Arc::get_mut(&mut planes.management).unwrap();
        management.abilities.abilities = AbilityPlane::for_mail_privacy_test();
        management.abilities.ability_grants = Some(Arc::new(AbilityGrants::in_memory()));
        management
            .abilities
            .set_mail_computer_fixture(ComputerId::from_connected_devices_self(
                super::MACHINE.into(),
            ));
        management.abilities.email_rules = Arc::new(email_rules::Store::isolated_disk(rules));
        #[cfg(mail_address_reviewed)]
        {
            let mut fake = super::Fake::default();
            fake.correspondents = Some((ADDRESS, SENDER));
            management.abilities.ability_access_fixture.reply_to_mail = Some(fake.reply_driver());
        }
        let service = ScriptedCingulate::new().accept_execution_reports();
        service.report_features(Some(CingulateFeatures {
            transient_preview_once: true,
            ..Default::default()
        }));
        planes.consent = Arc::new(ConsentDesk::new(Arc::new(service.clone())));
        let mail = FakeMail::new(vec![]);
        planes.mail_address = Some(Arc::new(MailWorker::start(mail.clone()).unwrap()));

        let mut desktop = management_route(Principal::Direct);
        desktop.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
        planes.routes.insert(SETTINGS, 1, desktop);
        let coordination = management_route(module("prefrontal"));
        planes.routes.insert(COORDINATION, 1, coordination);

        let head = ScopeStamp::new(module("prefrontal"), HEAD_SCOPE, 1, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(acts_for_the_fonso());
        let mut head = tool_route("prefrontal", head);
        head.effective_capability_scope =
            Some(vec![crate::flat_tools::ABILITY_USE_CAPABILITY.into()]);
        planes.routes.insert(HEAD, 1, head);

        let flow = ScopeStamp::new(module("basal"), FLOW_SCOPE, 1, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(acts_for_the_fonso().with_flow_id(Some("fixture-flow".into())));
        let mut flow = tool_route("basal", flow);
        flow.call_mode = CallMode::Flow;
        planes.routes.insert(FLOW, 1, flow);

        Some(Self {
            planes,
            call_file,
            service,
            mail,
        })
    }

    /// The inbox now holds `count` mails for the address that came a minute ago.
    pub fn receive(&self, count: u64) {
        let second = (crate::wall_clock_ms() / 1_000) as i64 - 60;
        let mail = |number| {
            let mut mail = Message::new(ACCOUNT, number, second, ADDRESS);
            let full = &mut mail.full;
            full.details.mail.key.message_id =
                Some(format!("<private-message-id-{number}@example.net>"));
            full.details.from = Some(Address {
                name: Some("Private Sender Name".into()),
                address: SENDER.into(),
            });
            full.details.subject = Some("private-subject-marker".into());
            full.body = Some("private-text-marker".into());
            mail.headers = Some(format!("From: Private Sender Name <{SENDER}>\n"));
            mail
        };
        self.mail.replace((1..=count).map(mail).collect());
    }

    pub fn close_mail(&self) {
        self.mail.set_state(State::NotRunning);
    }

    /// The person confirms the request with this correlation id.
    pub fn confirm(&self, corr: u64) {
        let confirmed = Frame::build(
            FrameType::Response,
            crate::control_flags(),
            0,
            0,
            corr,
            br#"{"op":"operator.confirm","outcome":"confirmed"}"#.to_vec(),
        )
        .unwrap();
        assert!(crate::deliver_control_reply(&confirmed, &self.planes));
    }
}

fn module(id: &str) -> Principal {
    Principal::Reserved {
        module_id: id.into(),
    }
}

fn acts_for_the_fonso() -> ScopeAttributes {
    ScopeAttributes::new()
        .with_delegates(true)
        .with_agent_id(Some(AGENT.into()))
}

fn management_route(principal: Principal) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("mail-reader-fixture", "settings"),
        Some(principal),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

fn tool_route(caller: &str, stamp: ScopeStamp) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("mail-reader-fixture", "session"),
        Some(module(caller)),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(stamp))
}
