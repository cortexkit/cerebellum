//! Private test services for the concrete protocol. All app identity comes
//! from the bus daemon, just as it does with toolkit peers.

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use zbus::fdo;

use super::*;

static CREDENTIAL_FAILURES: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());

pub struct CredentialFailure(u32, String);

impl Drop for CredentialFailure {
    fn drop(&mut self) {
        CREDENTIAL_FAILURES
            .lock()
            .unwrap()
            .retain(|(pid, peer)| *pid != self.0 || peer != &self.1);
    }
}

pub(super) fn credentials_fail(daemon: u32, peer: &str) -> bool {
    CREDENTIAL_FAILURES
        .lock()
        .unwrap()
        .iter()
        .any(|(pid, name)| *pid == daemon && name == peer)
}

/// Close a cached client without stopping its daemon or other clients.
pub async fn disconnect_client(bus: Bus) {
    bus.0.close().await.unwrap();
}

/// How the stand-in answers whether the desktop's accessibility support is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchReading {
    On,
    Off,
    Unreadable,
    /// The question is never answered.
    Slow,
}

struct Status {
    reading: SwitchReading,
    reads: Arc<AtomicUsize>,
}

#[zbus::interface(name = "org.a11y.Status")]
impl Status {
    #[zbus(property)]
    async fn is_enabled(&self) -> fdo::Result<bool> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        match self.reading {
            SwitchReading::On => Ok(true),
            SwitchReading::Off => Ok(false),
            SwitchReading::Unreadable => Err(fdo::Error::Failed("unreadable".into())),
            SwitchReading::Slow => std::future::pending().await,
        }
    }
}

/// The desktop's service that names the accessibility switch.
pub struct TestAccessibilitySwitch {
    reads: Arc<AtomicUsize>,
    _connection: Connection,
}

impl TestAccessibilitySwitch {
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

pub struct TestAtspiBus {
    daemon: Child,
    pub selected: AccessibilityBus,
    registry: Arc<Mutex<Vec<WireObject>>>,
    registry_reads: Arc<AtomicUsize>,
    focus_events: Arc<FocusEvents>,
    _connection: Connection,
}

impl Drop for TestAtspiBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

struct Registry {
    children: Arc<Mutex<Vec<WireObject>>>,
    reads: Arc<AtomicUsize>,
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Registry {
    fn get_children(&self) -> Vec<WireObject> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.children.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct FocusEvents {
    enabled: AtomicBool,
    attempts: AtomicUsize,
    registered_apps: Mutex<HashSet<String>>,
    registered_events: Mutex<HashSet<(String, String)>>,
}

struct EventRegistry(Arc<FocusEvents>);

#[zbus::interface(name = "org.a11y.atspi.Registry")]
impl EventRegistry {
    fn register_event(&self, event: &str, properties: Vec<&str>, app: &str) -> fdo::Result<()> {
        if event == "object:state-changed" {
            self.0.attempts.fetch_add(1, Ordering::SeqCst);
        }
        if !self.0.enabled.load(Ordering::SeqCst) {
            return Err(fdo::Error::Failed("fixture listener not confirmed".into()));
        }
        if !matches!(
            event,
            "object:state-changed"
                | "object:property-change"
                | "object:children-changed"
                | "object:attributes-changed"
                | "focus:"
                | "window:activate"
        ) || !properties.is_empty()
            || !is_unique_name(app)
        {
            return Err(fdo::Error::InvalidArgs(
                "expected a targeted focus listener".into(),
            ));
        }
        self.0.registered_apps.lock().unwrap().insert(app.into());
        self.0
            .registered_events
            .lock()
            .unwrap()
            .insert((app.into(), event.into()));
        Ok(())
    }
}

impl TestAtspiBus {
    pub fn fail_credentials_for(&self, app: &TestAtspiApp) -> CredentialFailure {
        let key = (self.selected.daemon.pid, app.peer().to_owned());
        CREDENTIAL_FAILURES.lock().unwrap().push(key.clone());
        CredentialFailure(key.0, key.1)
    }
    pub fn daemon_pid(&self) -> u32 {
        self.daemon.id()
    }

    pub async fn start() -> Self {
        Self::start_at(None).await
    }

    pub async fn start_at(socket: Option<&str>) -> Self {
        Self::start_private(socket, None).await
    }

    pub async fn start_with_library(library: &std::path::Path) -> Self {
        Self::start_private(None, Some(library)).await
    }

    async fn start_private(socket: Option<&str>, library: Option<&std::path::Path>) -> Self {
        let mut command = Command::new("dbus-daemon");
        command.args(["--session", "--nofork", "--print-address=1"]);
        if let Some(library) = library {
            command.env("LD_PRELOAD", library);
        }
        if let Some(socket) = socket {
            command.arg(format!("--address={socket}"));
        }
        let mut daemon = command
            .stdout(Stdio::piped())
            .spawn()
            .expect("start a private dbus-daemon");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = socket.unwrap_or_else(|| address.trim());
        let registry = Arc::default();
        let registry_reads = Arc::default();
        let focus_events = Arc::default();
        let connection = Builder::address(address)
            .name(REGISTRY)
            .serve_at(
                ROOT,
                Registry {
                    children: Arc::clone(&registry),
                    reads: Arc::clone(&registry_reads),
                },
            )
            .serve_at(
                "/org/a11y/atspi/registry",
                EventRegistry(Arc::clone(&focus_events)),
            )
            .build()
            .await
            .unwrap();
        let selected = Bus::identify(address).await.unwrap();
        Self {
            daemon,
            selected,
            registry,
            registry_reads,
            focus_events,
            _connection: connection,
        }
    }

    pub fn registry_reads(&self) -> usize {
        self.registry_reads.load(Ordering::SeqCst)
    }

    pub fn enable_keyboard_focus_events(&self) {
        self.focus_events.enabled.store(true, Ordering::SeqCst);
    }

    pub fn disable_keyboard_focus_events(&self) {
        self.focus_events.enabled.store(false, Ordering::SeqCst);
    }

    pub fn focus_registration_attempts(&self) -> usize {
        self.focus_events.attempts.load(Ordering::SeqCst)
    }

    /// Whether the registry accepted a targeted listener for `event` on `app`.
    pub fn has_listener(&self, app: &str, event: &str) -> bool {
        self.focus_events
            .registered_events
            .lock()
            .unwrap()
            .contains(&(app.to_owned(), event.to_owned()))
    }

    /// Serve the switch on this bus, as a session bus does.
    pub async fn serve_accessibility_switch(
        &self,
        reading: SwitchReading,
    ) -> TestAccessibilitySwitch {
        let reads = Arc::default();
        let connection = Builder::address(self.selected.address.as_str())
            .name("org.a11y.Bus")
            .serve_at(
                "/org/a11y/bus",
                Status {
                    reading,
                    reads: Arc::clone(&reads),
                },
            )
            .build()
            .await
            .unwrap();
        TestAccessibilitySwitch {
            reads,
            _connection: connection,
        }
    }

    pub async fn app(&self, name: &str) -> TestAtspiApp {
        self.app_with_focus_collection(name, false).await
    }

    pub async fn app_with_focus_collection(&self, name: &str, collection: bool) -> TestAtspiApp {
        let (connection, effects) = connect_with_collection(
            &self.selected.address,
            name,
            collection,
            Arc::clone(&self.focus_events),
        )
        .await;
        let own = connection.unique_name().unwrap().as_str().to_owned();
        self.register_peer(&own);
        TestAtspiApp {
            connection,
            own,
            registry: Arc::clone(&self.registry),
            effects,
        }
    }

    pub fn register_peer(&self, peer: &str) {
        self.registry
            .lock()
            .unwrap()
            .push((peer.to_owned(), path(ROOT)));
    }
}

/// Builds the same application tree in a second fixture process; its real
/// D-Bus UID/PID still comes from the private bus daemon.
pub async fn connect_application(address: &str, name: &str) -> (Connection, Arc<Effects>) {
    connect_with_collection(address, name, false, Arc::default()).await
}

async fn connect_with_collection(
    address: &str,
    name: &str,
    collection: bool,
    focus_events: Arc<FocusEvents>,
) -> (Connection, Arc<Effects>) {
    let effects = Arc::new(Effects {
        focus_events,
        ..Effects::default()
    });
    let mut builder = Builder::address(address).serve_at(ROOT, Application(effects.clone()));
    for node in [
        Node::new(ROOT, "", name, 75, "application", &[WINDOW]),
        Node::new(
            WINDOW,
            ROOT,
            "Editor window",
            23,
            "frame",
            &[
                ENTRY,
                BUTTON,
                PASSWORD,
                PAYMENT,
                UNREADABLE,
                UNREADABLE_ROLE,
                LABEL,
            ],
        ),
        Node::new(SECOND_WINDOW, ROOT, "Second editor", 23, "frame", &[]),
        Node::new(
            EDITOR_VIEW,
            WINDOW,
            "Editor view",
            39,
            "panel",
            &[ENTRY, BUTTON],
        ),
        Node::new(ENTRY, WINDOW, "Message", 79, "entry", &[]),
        Node::new(BUTTON, WINDOW, "Apply", 43, "push button", &[]),
        Node::new(PASSWORD, WINDOW, "Password", 40, "password text", &[]),
        Node::new(PAYMENT, WINDOW, "Payment", 79, "entry", &[PAYMENT_CHILD]),
        Node::new(PAYMENT_CHILD, PAYMENT, "Card child", 79, "entry", &[]),
        Node::new(UNREADABLE, WINDOW, "Unknown field", 79, "entry", &[]),
        Node::new(UNREADABLE_ROLE, WINDOW, "Unknown role", 79, "entry", &[]),
        Node::new(LABEL, WINDOW, "Awaiting", 29, "label", &[]),
    ]
    .into_iter()
    .chain(
        KATE_CHROME
            .into_iter()
            .map(|(path, role, name)| Node::new(path, WINDOW, name, role, name, &[])),
    ) {
        let path = node.path;
        let object = Accessible {
            node,
            effects: effects.clone(),
        };
        builder = builder
            .serve_at(path, object)
            .serve_at(path, Component(path, effects.clone()));
        if matches!(
            path,
            ENTRY | PASSWORD | PAYMENT | PAYMENT_CHILD | UNREADABLE | UNREADABLE_ROLE
        ) {
            builder = builder
                .serve_at(path, Editable(effects.clone()))
                .serve_at(path, Text(effects.clone()));
        }
        if matches!(
            path,
            BUTTON | PASSWORD | PAYMENT | PAYMENT_CHILD | UNREADABLE | UNREADABLE_ROLE
        ) {
            builder = builder.serve_at(path, Action(effects.clone()));
        }
    }
    if collection {
        builder = builder.serve_at(ROOT, Collection(effects.clone()));
    }
    let connection = builder.build().await.unwrap();
    (connection, effects)
}

const WINDOW: &str = "/fixture/window";
const SECOND_WINDOW: &str = "/fixture/second_window";
const ENTRY: &str = "/fixture/entry";
const EDITOR_VIEW: &str = "/fixture/editor_view";
const BUTTON: &str = "/fixture/button";
const PASSWORD: &str = "/fixture/password";
const PAYMENT: &str = "/fixture/payment";
const PAYMENT_CHILD: &str = "/fixture/card_child";
const UNREADABLE: &str = "/fixture/unreadable";
const UNREADABLE_ROLE: &str = "/fixture/unreadable_role";
const LABEL: &str = "/fixture/label";
const TREE_ITEM: &str = "/fixture/tree_item";

const KATE_CHROME: [(&str, u32, &str); 12] = [
    ("/fixture/file_menu", 34, "menu"),
    ("/fixture/edit_menu", 34, "menu"),
    ("/fixture/view_menu", 34, "menu"),
    ("/fixture/tab_1", 37, "page tab"),
    ("/fixture/tab_2", 37, "page tab"),
    ("/fixture/tab_3", 37, "page tab"),
    (TREE_ITEM, 91, "tree item"),
    ("/fixture/tree_item_2", 91, "tree item"),
    ("/fixture/tree_item_3", 91, "tree item"),
    ("/fixture/filler_1", 20, "filler"),
    ("/fixture/filler_2", 20, "filler"),
    ("/fixture/filler_3", 20, "filler"),
];

fn path(path: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyboardFocus {
    None,
    Entry,
    Both,
    Password,
    EditorAndContainer,
    Kate,
    KateWithEditableSibling,
    KateWithPasswordSibling,
    Unreadable,
    Slow,
}

type FocusReading = Box<dyn Fn() -> KeyboardFocus + Send + Sync>;

pub struct KeyboardEditorView {
    pub toolkit: &'static str,
    pub container: EditorContainer,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EditorContainer {
    Panel,
    Password,
    Payment,
}

#[derive(Clone, Copy)]
pub enum KeyboardEvent {
    EditorFocused,
    LegacyFocus,
    EditorUnfocused,
    TreeFocused,
    WindowActivated,
    SecondWindowActivated,
    EditorDefunct,
    WindowChildRemoved,
    EditorNameChanged,
    EditorAttributesChanged,
    /// A children change on a branch outside the entry's ancestry.
    PaymentChildAdded,
}

pub enum KeyboardWalkChange {
    Announce(KeyboardEvent),
    AddPaymentAttribute,
}

impl KeyboardEvent {
    async fn emit(self, connection: &Connection) -> Result<(), zbus::Error> {
        let (object, interface, member, kind, detail) = match self {
            Self::EditorFocused => (ENTRY, "Object", "StateChanged", "focused", 1_i32),
            Self::LegacyFocus => (ENTRY, "Focus", "Focus", "", 1),
            Self::EditorUnfocused => (ENTRY, "Object", "StateChanged", "focused", 0),
            Self::TreeFocused => (TREE_ITEM, "Object", "StateChanged", "focused", 1),
            Self::WindowActivated => (WINDOW, "Window", "Activate", "", 0),
            Self::SecondWindowActivated => (SECOND_WINDOW, "Window", "Activate", "", 0),
            Self::EditorDefunct => (ENTRY, "Object", "StateChanged", "defunct", 1),
            Self::WindowChildRemoved => (WINDOW, "Object", "ChildrenChanged", "remove", 0),
            Self::EditorNameChanged => (ENTRY, "Object", "PropertyChange", "accessible-name", 0),
            Self::EditorAttributesChanged => (ENTRY, "Object", "AttributesChanged", "", 0),
            Self::PaymentChildAdded => (PAYMENT, "Object", "ChildrenChanged", "add", 0),
        };
        connection
            .emit_signal(
                None::<&str>,
                object,
                format!("org.a11y.atspi.Event.{interface}"),
                member,
                &(
                    kind,
                    detail,
                    0_i32,
                    zbus::Variant::from(0_i32),
                    (String::new(), path("/org/a11y/atspi/null")),
                ),
            )
            .await
    }
}

#[derive(Default)]
pub struct Effects {
    pub posts: AtomicUsize,
    /// Do what an action asks for, but answer that it failed.
    pub answers_failure: AtomicBool,
    pub polls: AtomicUsize,
    pub polled: tokio::sync::Notify,
    pub root_name_reads: AtomicUsize,
    pub ready: AtomicBool,
    pub text: Mutex<String>,
    /// The selected characters of every text field. Without them, only a caret
    /// stands at the end.
    pub selection: Mutex<Option<(i32, i32)>>,
    pub selection_reads: AtomicUsize,
    /// Append this text as the person would, at the first check of the entry
    /// after so many reads of its selection.
    pub typed_after_selection_reads: Mutex<Option<(usize, String)>>,
    pub text_read_gate_after_post: std::sync::OnceLock<tokio::sync::Semaphore>,
    pub text_read_held: tokio::sync::Notify,
    pub entry_payment: AtomicBool,
    pub window_payment: AtomicBool,
    pub window_inactive: AtomicBool,
    pub window_parent_reads: AtomicUsize,
    pub unreadable_role: AtomicBool,
    pub pointer_window: Mutex<Option<(i32, i32, i32, i32)>>,
    pub ambiguous_pointer_window: AtomicBool,
    pub empty_root: AtomicBool,
    pub unreadable_toolkit: AtomicBool,
    pub file_chooser: AtomicBool,
    pub keyboard_focus: Mutex<Option<FocusReading>>,
    next_label_state: Mutex<Option<LabelStateHold>>,
    pub label_state_gate: std::sync::OnceLock<tokio::sync::Semaphore>,
    /// What the label was asked, apart from its state and its parent.
    pub label_questions: AtomicUsize,
    pub label_state_held: tokio::sync::Notify,
    pub keyboard_pending_work: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    keyboard_main_loop: tokio::sync::Mutex<()>,
    pub keyboard_entry_in_second_window: AtomicBool,
    pub keyboard_entry_defunct: AtomicBool,
    pub keyboard_entry_extents: Mutex<Option<(i32, i32, i32, i32)>>,
    pub keyboard_entry_before_extents_reply: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub keyboard_entry_password_role: AtomicBool,
    pub keyboard_entry_stall_role: Mutex<Option<Box<dyn FnMut() -> bool + Send>>>,
    pub keyboard_editor_view: std::sync::OnceLock<KeyboardEditorView>,
    pub keyboard_events_before_classification: Mutex<Vec<KeyboardEvent>>,
    pub keyboard_qt_walk: std::sync::OnceLock<tokio::sync::Notify>,
    pub keyboard_entry_during_walk: Mutex<Option<KeyboardWalkChange>>,
    pub keyboard_focus_events_on_next_state: AtomicBool,
    pub keyboard_focus_events_sent: AtomicUsize,
    focus_events: Arc<FocusEvents>,
    pub collection_calls: AtomicUsize,
    pub collection_fails: AtomicBool,
    pub collection_stalls: AtomicBool,
}

struct LabelStateHold {
    requested: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl Effects {
    /// Signal when the next label state is requested, then wait to reply.
    pub fn hold_next_label_state(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (requested, request) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let previous = self
            .next_label_state
            .lock()
            .unwrap()
            .replace(LabelStateHold {
                requested,
                release: released,
            });
        assert!(previous.is_none(), "label state is already held");
        (request, release)
    }

    async fn finish_keyboard_pending_work(&self) {
        let pending = self.keyboard_pending_work.lock().unwrap().take();
        if let Some(work) = pending {
            tokio::task::spawn_blocking(work).await.unwrap();
        }
    }

    fn type_when_due(&self) {
        let mut typed = self.typed_after_selection_reads.lock().unwrap();
        let reads = self.selection_reads.load(Ordering::SeqCst);
        if let Some((_, text)) = typed.take_if(|(due, _)| *due <= reads) {
            self.text.lock().unwrap().push_str(&text);
        }
    }

    fn focus(&self) -> KeyboardFocus {
        self.keyboard_focus
            .lock()
            .unwrap()
            .as_ref()
            .map_or(KeyboardFocus::Entry, |read| read())
    }
}

struct Application(Arc<Effects>);

#[zbus::interface(name = "org.a11y.atspi.Application")]
impl Application {
    #[zbus(property)]
    fn toolkit_name(&self) -> fdo::Result<&str> {
        if self.0.unreadable_toolkit.load(Ordering::SeqCst) {
            return Err(fdo::Error::Failed("ToolkitName unavailable".into()));
        }
        Ok(self
            .0
            .keyboard_editor_view
            .get()
            .map_or("gtk", |view| view.toolkit))
    }
}

struct Collection(Arc<Effects>);

#[zbus::interface(name = "org.a11y.atspi.Collection")]
impl Collection {
    async fn get_matches(
        &self,
        rule: CollectionRule,
        sortby: u32,
        count: i32,
        traverse: bool,
    ) -> fdo::Result<Vec<WireObject>> {
        self.0.collection_calls.fetch_add(1, Ordering::SeqCst);
        let expected = (
            vec![4096, 0],
            1,
            Attributes::new(),
            1,
            vec![0; 4],
            1,
            Vec::new(),
            1,
            false,
        );
        if (rule, sortby, count, traverse) != (expected, 1, 2, true) {
            return Err(fdo::Error::InvalidArgs(
                "expected a bounded recursive FOCUSED match".into(),
            ));
        }
        if self.0.collection_fails.load(Ordering::SeqCst) {
            return Err(fdo::Error::Failed("fixture Collection failure".into()));
        }
        if self.0.collection_stalls.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        let matching = match self.0.focus() {
            KeyboardFocus::None => &[][..],
            KeyboardFocus::Entry | KeyboardFocus::Slow => &[ENTRY],
            KeyboardFocus::Password => &[PASSWORD],
            KeyboardFocus::Both => &[ENTRY, PASSWORD],
            KeyboardFocus::EditorAndContainer
            | KeyboardFocus::Kate
            | KeyboardFocus::KateWithEditableSibling
            | KeyboardFocus::KateWithPasswordSibling => &[EDITOR_VIEW, ENTRY],
            KeyboardFocus::Unreadable => {
                return Err(fdo::Error::Failed("fixture focus is unreadable".into()))
            }
        };
        Ok(matching
            .iter()
            .map(|matched| (String::new(), path(matched)))
            .collect())
    }
}

struct Component(&'static str, Arc<Effects>);

#[zbus::interface(name = "org.a11y.atspi.Component")]
impl Component {
    async fn get_extents(&self, coordinates: u32) -> fdo::Result<(i32, i32, i32, i32)> {
        if self.0 == ENTRY && coordinates == 0 {
            self.1.finish_keyboard_pending_work().await;
            let before_reply = self
                .1
                .keyboard_entry_before_extents_reply
                .lock()
                .unwrap()
                .take();
            if let Some(work) = before_reply {
                tokio::task::spawn_blocking(work).await.unwrap();
            }
            return self
                .1
                .keyboard_entry_extents
                .lock()
                .unwrap()
                .ok_or_else(|| fdo::Error::Failed("fixture entry has no screen extents".into()));
        }
        if self.0 != WINDOW || coordinates != 0 {
            return Err(fdo::Error::Failed("no fixture screen extents".into()));
        }
        self.1
            .pointer_window
            .lock()
            .unwrap()
            .ok_or_else(|| fdo::Error::Failed("fixture window has no pointer geometry".into()))
    }

    async fn get_accessible_at_point(
        &self,
        x: i32,
        _y: i32,
        coordinates: u32,
    ) -> fdo::Result<WireObject> {
        if coordinates != 0 {
            return Err(fdo::Error::Failed(
                "fixture requires screen coordinates".into(),
            ));
        }
        let child = match self.0 {
            WINDOW => match x - self.get_extents(coordinates).await?.0 {
                80..=94 => PASSWORD,
                95..=110 => PAYMENT,
                _ => BUTTON,
            },
            PAYMENT => PAYMENT_CHILD,
            _ => "/org/a11y/atspi/null",
        };
        Ok((String::new(), path(child)))
    }
}

pub struct TestAtspiApp {
    connection: Connection,
    own: String,
    registry: Arc<Mutex<Vec<WireObject>>>,
    pub effects: Arc<Effects>,
}

impl TestAtspiApp {
    pub fn peer(&self) -> &str {
        &self.own
    }

    pub async fn emit_keyboard_event(&self, event: KeyboardEvent) {
        event.emit(&self.connection).await.unwrap();
        // Confirm that the daemon routed the signal before a test proceeds.
        fdo::DBusProxy::new(&self.connection)
            .await
            .unwrap()
            .get_id()
            .await
            .unwrap();
    }

    pub fn register(&self) {
        self.registry
            .lock()
            .unwrap()
            .push((self.own.clone(), path(ROOT)));
    }

    pub fn unregister(&self) {
        self.registry
            .lock()
            .unwrap()
            .retain(|(peer, _)| peer != &self.own);
    }

    pub async fn close(self) {
        self.unregister();
        self.connection.close().await.unwrap();
    }
}

struct Node {
    path: &'static str,
    parent: &'static str,
    name: String,
    role: u32,
    role_name: &'static str,
    children: Vec<&'static str>,
}

impl Node {
    fn new(
        path: &'static str,
        parent: &'static str,
        name: &str,
        role: u32,
        role_name: &'static str,
        children: &[&'static str],
    ) -> Self {
        Self {
            path,
            parent,
            name: name.to_owned(),
            role,
            role_name,
            children: children.to_vec(),
        }
    }
}

struct Accessible {
    node: Node,
    effects: Arc<Effects>,
}

impl Accessible {
    fn count_label_question(&self) {
        if self.node.path == LABEL {
            self.effects.label_questions.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Accessible {
    #[zbus(property)]
    fn name(&self) -> String {
        self.count_label_question();
        if self.node.path == ROOT {
            self.effects.root_name_reads.fetch_add(1, Ordering::SeqCst);
        }
        if self.node.path == LABEL {
            self.effects.polls.fetch_add(1, Ordering::SeqCst);
            self.effects.polled.notify_one();
            if self.effects.ready.load(Ordering::SeqCst) {
                return "Ready".into();
            }
        }
        self.node.name.clone()
    }

    #[zbus(property)]
    fn parent(&self) -> WireObject {
        if self.node.path == WINDOW {
            self.effects
                .window_parent_reads
                .fetch_add(1, Ordering::SeqCst);
        }
        let parent = if self.node.path == ENTRY
            && self
                .effects
                .keyboard_entry_in_second_window
                .load(Ordering::SeqCst)
        {
            SECOND_WINDOW
        } else if self.node.parent.is_empty() {
            "/org/a11y/atspi/null"
        } else if matches!(self.node.path, ENTRY | BUTTON)
            && self.effects.keyboard_editor_view.get().is_some()
        {
            EDITOR_VIEW
        } else {
            self.node.parent
        };
        (String::new(), path(parent))
    }

    async fn get_children(&self, #[zbus(connection)] connection: &Connection) -> Vec<WireObject> {
        self.count_label_question();
        if self.node.path == ROOT && self.effects.empty_root.load(Ordering::SeqCst) {
            return Vec::new();
        }
        if self.node.path == ENTRY {
            let change = self
                .effects
                .keyboard_entry_during_walk
                .lock()
                .unwrap()
                .take();
            match change {
                Some(KeyboardWalkChange::Announce(event)) => event.emit(connection).await.unwrap(),
                Some(KeyboardWalkChange::AddPaymentAttribute) => {
                    self.effects.entry_payment.store(true, Ordering::SeqCst);
                }
                None => {}
            }
            if let Some(read_started) = self.effects.keyboard_qt_walk.get() {
                read_started.notify_one();
            }
        }
        let mut children: Vec<_> = self
            .node
            .children
            .iter()
            .map(|child| (String::new(), path(child)))
            .collect();
        if self
            .effects
            .keyboard_entry_in_second_window
            .load(Ordering::SeqCst)
        {
            match self.node.path {
                ROOT => children.push((String::new(), path(SECOND_WINDOW))),
                WINDOW => children.retain(|(_, child)| child.as_str() != ENTRY),
                SECOND_WINDOW => children.push((String::new(), path(ENTRY))),
                _ => {}
            }
        }
        if self.node.path == ROOT && self.effects.ambiguous_pointer_window.load(Ordering::SeqCst) {
            children.push((String::new(), path(WINDOW)));
        }
        if self.node.path == WINDOW && self.effects.keyboard_editor_view.get().is_some() {
            children.retain(|(_, child)| !matches!(child.as_str(), ENTRY | BUTTON));
            children.push((String::new(), path(EDITOR_VIEW)));
            children.extend(
                KATE_CHROME
                    .iter()
                    .map(|(child, _, _)| (String::new(), path(child))),
            );
        }
        children
    }

    async fn get_role(&self) -> u32 {
        self.count_label_question();
        if self.node.path == ENTRY {
            self.effects.type_when_due();
        }
        let stall = self.node.path == ENTRY
            && self
                .effects
                .keyboard_entry_stall_role
                .lock()
                .unwrap()
                .as_mut()
                .is_some_and(|stall| stall());
        if stall {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        if self.node.path == WINDOW && self.effects.file_chooser.load(Ordering::SeqCst) {
            return 19;
        }
        if self.node.path == UNREADABLE_ROLE && self.effects.unreadable_role.load(Ordering::SeqCst)
        {
            0
        } else if (self.node.path == ENTRY
            && self
                .effects
                .keyboard_entry_password_role
                .load(Ordering::SeqCst))
            || (self.node.path == BUTTON
                && self.effects.keyboard_editor_view.get().is_some()
                && self.effects.focus() == KeyboardFocus::KateWithPasswordSibling)
        {
            40
        } else if self.node.path == EDITOR_VIEW {
            match self
                .effects
                .keyboard_editor_view
                .get()
                .map(|view| view.container)
            {
                Some(EditorContainer::Password) => 40,
                _ => self.node.role,
            }
        } else if self.node.path == ENTRY
            && (self.effects.keyboard_qt_walk.get().is_some()
                || self.effects.keyboard_editor_view.get().is_some())
        {
            61
        } else {
            self.node.role
        }
    }
    fn get_role_name(&self) -> &str {
        self.count_label_question();
        if self.node.path == WINDOW && self.effects.file_chooser.load(Ordering::SeqCst) {
            return "file chooser";
        }
        if self.node.path == ENTRY
            && (self.effects.keyboard_qt_walk.get().is_some()
                || self.effects.keyboard_editor_view.get().is_some())
        {
            "text"
        } else {
            self.node.role_name
        }
    }

    fn get_attributes(&self) -> fdo::Result<Attributes> {
        self.count_label_question();
        match self.node.path {
            UNREADABLE => Err(fdo::Error::Failed("attribute fixture refusal".into())),
            PAYMENT => Ok(Attributes::from([(
                "autocomplete".into(),
                "shipping CC-number".into(),
            )])),
            ENTRY if self.effects.entry_payment.load(Ordering::SeqCst) => {
                Ok(Attributes::from([("autocomplete".into(), "cc-csc".into())]))
            }
            EDITOR_VIEW
                if self
                    .effects
                    .keyboard_editor_view
                    .get()
                    .is_some_and(|view| view.container == EditorContainer::Payment) =>
            {
                Ok(Attributes::from([(
                    "autocomplete".into(),
                    "cc-number".into(),
                )]))
            }
            WINDOW if self.effects.window_payment.load(Ordering::SeqCst) => {
                Ok(Attributes::from([(
                    "autocomplete".into(),
                    "cc-number".into(),
                )]))
            }
            _ => Ok(Attributes::new()),
        }
    }

    async fn get_state(
        &self,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<Vec<u32>> {
        let registered = self
            .effects
            .focus_events
            .registered_apps
            .lock()
            .unwrap()
            .contains(connection.unique_name().unwrap().as_str());
        if self.node.path == ROOT
            && registered
            && self.effects.keyboard_editor_view.get().is_some()
            && self.effects.focus() != KeyboardFocus::None
        {
            let events = std::mem::take(
                &mut *self
                    .effects
                    .keyboard_events_before_classification
                    .lock()
                    .unwrap(),
            );
            for event in events {
                event
                    .emit(connection)
                    .await
                    .map_err(|error| fdo::Error::Failed(error.to_string()))?;
            }
        }
        if self.node.path == LABEL {
            if let Some(gate) = self.effects.label_state_gate.get() {
                self.effects.label_state_held.notify_one();
                let _ = gate.acquire().await;
            }
            if let Some(read_started) = self.effects.keyboard_qt_walk.get() {
                read_started.notified().await;
            }
            let hold = self.effects.next_label_state.lock().unwrap().take();
            if let Some(hold) = hold {
                let _ = hold.requested.send(());
                let _ = hold.release.await;
            }
        }
        // A second state request to the entry cannot overtake the toolkit's
        // pending X work or the signals sent while handling the first request.
        let _entry = if self.node.path == ENTRY {
            Some(self.effects.keyboard_main_loop.lock().await)
        } else {
            None
        };
        if self.node.path == ENTRY {
            self.effects.finish_keyboard_pending_work().await;
        }
        if self.node.path == ENTRY
            && self
                .effects
                .keyboard_focus_events_on_next_state
                .swap(false, Ordering::SeqCst)
            && registered
        {
            // The state reply looks unchanged, but focus left and came back.
            for enabled in [0_i32, 1] {
                connection
                    .emit_signal(
                        None::<&str>,
                        ENTRY,
                        "org.a11y.atspi.Event.Object",
                        "StateChanged",
                        &(
                            "focused",
                            enabled,
                            0_i32,
                            zbus::Variant::from(0_i32),
                            Attributes::new(),
                        ),
                    )
                    .await
                    .map_err(|error| fdo::Error::Failed(error.to_string()))?;
                self.effects
                    .keyboard_focus_events_sent
                    .fetch_add(1, Ordering::SeqCst);
            }
        }
        let mut state = (1 << 8) | (1 << 24) | (1 << 25);
        if self.node.path == ENTRY && self.effects.keyboard_entry_defunct.load(Ordering::SeqCst) {
            state |= 1 << 6;
        }
        if matches!(
            self.node.path,
            ENTRY | PASSWORD | PAYMENT | PAYMENT_CHILD | UNREADABLE | UNREADABLE_ROLE
        ) {
            state |= 1 << 7;
        }
        let reading = self.effects.focus();
        let kate = matches!(
            reading,
            KeyboardFocus::Kate
                | KeyboardFocus::KateWithEditableSibling
                | KeyboardFocus::KateWithPasswordSibling
        );
        if self.node.path == BUTTON && reading == KeyboardFocus::KateWithEditableSibling {
            state |= 1 << 7;
        }
        if self.node.path == WINDOW
            && reading != KeyboardFocus::None
            && !self.effects.window_inactive.load(Ordering::SeqCst)
        {
            state |= 1 << 1;
        }
        if self.node.path == ENTRY && reading == KeyboardFocus::Unreadable {
            return Err(fdo::Error::Failed("fixture focus is unreadable".into()));
        }
        if self.node.path == ENTRY && reading == KeyboardFocus::Slow {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        if matches!(
            (self.node.path, reading),
            (
                ENTRY,
                KeyboardFocus::Entry
                    | KeyboardFocus::Slow
                    | KeyboardFocus::Both
                    | KeyboardFocus::EditorAndContainer
                    | KeyboardFocus::Kate
                    | KeyboardFocus::KateWithEditableSibling
                    | KeyboardFocus::KateWithPasswordSibling
            ) | (PASSWORD, KeyboardFocus::Password | KeyboardFocus::Both)
                | (EDITOR_VIEW, KeyboardFocus::EditorAndContainer)
        ) || (kate
            && (matches!(self.node.path, EDITOR_VIEW | BUTTON)
                || KATE_CHROME
                    .iter()
                    .any(|(path, _, _)| *path == self.node.path)))
        {
            state |= 1 << 12;
        }
        Ok(vec![state, 0])
    }

    fn get_interfaces(&self) -> Vec<&str> {
        self.count_label_question();
        match self.node.path {
            BUTTON => vec![ACTION],
            ENTRY if self.effects.keyboard_editor_view.get().is_some() => vec![TEXT],
            ENTRY => vec![TEXT, EDITABLE],
            PASSWORD | PAYMENT | PAYMENT_CHILD | UNREADABLE | UNREADABLE_ROLE => {
                vec![ACTION, TEXT, EDITABLE]
            }
            _ => vec![ACCESSIBLE],
        }
    }
}

struct Action(Arc<Effects>);
#[zbus::interface(name = "org.a11y.atspi.Action")]
impl Action {
    #[zbus(property)]
    fn n_actions(&self) -> i32 {
        2
    }

    fn get_name(&self, index: i32) -> fdo::Result<&str> {
        match index {
            0 => Ok("show help"),
            1 => Ok("click"),
            _ => Err(fdo::Error::InvalidArgs("no action at this index".into())),
        }
    }

    fn get_actions(&self) -> Vec<(&str, &str, &str)> {
        vec![("Aide", "", ""), ("Cliquer", "", "")]
    }
    fn do_action(&self, index: i32) -> bool {
        if index != 1 {
            return false;
        }
        self.0.posts.fetch_add(1, Ordering::SeqCst);
        self.0.ready.store(true, Ordering::SeqCst);
        !self.0.answers_failure.load(Ordering::SeqCst)
    }
}

struct Editable(Arc<Effects>);
#[zbus::interface(name = "org.a11y.atspi.EditableText")]
impl Editable {
    fn set_text_contents(&self, contents: &str) -> bool {
        self.0.posts.fetch_add(1, Ordering::SeqCst);
        *self.0.text.lock().unwrap() = contents.into();
        !self.0.answers_failure.load(Ordering::SeqCst)
    }

    /// As in GTK, the position counts characters and the length counts bytes.
    fn insert_text(&self, position: i32, text: &str, length: i32) -> bool {
        self.0.posts.fetch_add(1, Ordering::SeqCst);
        let inserted = &text[..usize::try_from(length).unwrap()];
        let mut contents = self.0.text.lock().unwrap();
        let at = contents
            .char_indices()
            .map(|(index, _)| index)
            .nth(usize::try_from(position).unwrap())
            .unwrap_or(contents.len());
        contents.insert_str(at, inserted);
        !self.0.answers_failure.load(Ordering::SeqCst)
    }
}

struct Text(Arc<Effects>);
#[zbus::interface(name = "org.a11y.atspi.Text")]
impl Text {
    #[zbus(property)]
    fn character_count(&self) -> i32 {
        i32::try_from(self.0.text.lock().unwrap().chars().count()).unwrap()
    }

    #[zbus(property)]
    fn caret_offset(&self) -> i32 {
        self.character_count()
    }
    fn get_n_selections(&self) -> i32 {
        self.0.selection_reads.fetch_add(1, Ordering::SeqCst);
        i32::from(self.0.selection.lock().unwrap().is_some())
    }
    fn get_selection(&self, number: i32) -> fdo::Result<(i32, i32)> {
        self.0
            .selection
            .lock()
            .unwrap()
            .filter(|_| number == 0)
            .ok_or_else(|| fdo::Error::InvalidArgs("no selection with this number".into()))
    }
    async fn get_text(&self, start: i32, end: i32) -> String {
        if self.0.posts.load(Ordering::SeqCst) != 0 {
            if let Some(gate) = self.0.text_read_gate_after_post.get() {
                self.0.text_read_held.notify_one();
                let _ = gate.acquire().await;
            }
        }
        // Match GtkEditable's treatment of negative offsets.
        let start = usize::try_from(start.max(0)).unwrap();
        let count = usize::try_from(end.max(0)).unwrap().saturating_sub(start);
        self.0
            .text
            .lock()
            .unwrap()
            .chars()
            .skip(start)
            .take(count)
            .collect()
    }
}
