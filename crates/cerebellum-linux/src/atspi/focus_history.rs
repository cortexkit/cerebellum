//! Use method replies on the same D-Bus receive queue to order focus events.

use std::future::poll_fn;
use std::pin::Pin;

use zbus::export::futures_core::Stream;
use zbus::message::{Flags, Type};
use zbus::{MatchRule, Message, MessageStream, OwnedMatchRule};

use super::*;

const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const REGISTRY_PATH: &str = "/org/a11y/atspi/registry";
const OBJECT_EVENT: &str = "org.a11y.atspi.Event.Object";
const FOCUS_EVENT: &str = "org.a11y.atspi.Event.Focus";
const FLOOR_EVENTS: [(&str, &str, &str); 5] = [
    (OBJECT_EVENT, "StateChanged", "object:state-changed"),
    (OBJECT_EVENT, "PropertyChange", "object:property-change"),
    (OBJECT_EVENT, "ChildrenChanged", "object:children-changed"),
    // Attributes carry the payment and secure-field hints the floor reads.
    (
        OBJECT_EVENT,
        "AttributesChanged",
        "object:attributes-changed",
    ),
    (FOCUS_EVENT, "Focus", "focus:"),
];
const ACTIVATE_EVENT: &str = "window:activate";
const MAX_MESSAGES_PER_REPLY: usize = 64;

pub struct FocusHistory {
    // Nothing else shares the connection or can remove its bus matches. A
    // disconnect removes both the matches and the registry registration.
    connection: Connection,
    stream: MessageStream,
    peers: Vec<String>,
    activation_rule: Option<OwnedMatchRule>,
    registry_rule: OwnedMatchRule,
    registry_owner: String,
    root: Object,
    events: bool,
    sequence: u64,
    last_focus_change: u64,
    latest_focus_gain: Option<(Object, u64)>,
    activations: HashMap<String, u64>,
    floor_changes: Option<FloorChanges>,
    #[cfg(feature = "desk-probe")]
    last_owner_reply: Option<Instant>,
}

#[derive(Default)]
pub struct FloorChanges {
    pub state_changed: bool,
    pub focus_or_activation_changed: bool,
    pub properties: Vec<String>,
    pub children: Vec<Object>,
    pub attributes: Vec<Object>,
}

impl FloorChanges {
    /// No watched signal arrived from any subscribed peer.
    pub fn is_empty(&self) -> bool {
        !self.state_changed
            && !self.focus_or_activation_changed
            && self.properties.is_empty()
            && self.children.is_empty()
            && self.attributes.is_empty()
    }
}

pub struct FocusReading {
    pub event_seen: bool,
    pub state: Vec<u32>,
    pub role: u32,
    pub role_name: Option<String>,
}

impl FocusHistory {
    pub async fn subscribe(
        selected: &AccessibilityBus,
        root: &Object,
        watch_activation: bool,
    ) -> Result<Self, Error> {
        Self::subscribe_process(selected, root, std::slice::from_ref(root), watch_activation).await
    }

    pub async fn subscribe_process(
        selected: &AccessibilityBus,
        root: &Object,
        roots: &[Object],
        watch_activation: bool,
    ) -> Result<Self, Error> {
        if !roots.contains(root) || roots.iter().any(|root| !root.is_unique()) {
            return Err(Error::Unreadable);
        }
        let Bus(connection, _, _) = Bus::connect(selected).await?;
        let mut rules = Vec::new();
        for peer in roots {
            for (interface, member, _) in FLOOR_EVENTS {
                rules.push(
                    MatchRule::builder()
                        .msg_type(Type::Signal)
                        .sender(peer.peer.as_str())
                        .interface(interface)
                        .member(member)
                        .build()?
                        .to_string(),
                );
            }
        }
        let activation_rule = if watch_activation {
            Some(OwnedMatchRule::from(
                MatchRule::builder()
                    .msg_type(Type::Signal)
                    .sender(root.peer.as_str())
                    .interface("org.a11y.atspi.Event.Window")
                    .member("Activate")
                    .build()?,
            ))
        } else {
            None
        };
        let registry_rule = OwnedMatchRule::from(
            MatchRule::builder()
                .msg_type(Type::Signal)
                .interface(DBUS)
                .path(DAEMON_PATH)
                .member("NameOwnerChanged")
                .add_arg(REGISTRY)
                .build()?,
        );
        let mut history = Self {
            stream: MessageStream::from(&connection),
            connection,
            peers: roots.iter().map(|root| root.peer.clone()).collect(),
            activation_rule,
            registry_rule,
            registry_owner: String::new(),
            root: root.clone(),
            events: false,
            sequence: 0,
            last_focus_change: 0,
            latest_focus_gain: None,
            activations: HashMap::new(),
            floor_changes: None,
            #[cfg(feature = "desk-probe")]
            last_owner_reply: None,
        };
        // Subscribe the receive queue before installing the bus matches.
        rules.push(history.registry_rule.to_string());
        rules.extend(history.activation_rule.iter().map(|rule| rule.to_string()));
        for rule in rules {
            history
                .call::<_, ()>(DBUS, DAEMON_PATH, DBUS, "AddMatch", &(rule,), None)
                .await?;
        }
        let owner: String = history
            .call(DBUS, DAEMON_PATH, DBUS, "GetNameOwner", &(REGISTRY,), None)
            .await?;
        if !is_unique_name(&owner) {
            return Err(Error::Unreadable);
        }
        // The registry appends the listener and sends EventListenerRegistered
        // before replying. GetRegisteredEvents is not a readback for targeted
        // registrations: the registry only lists those to the target app.
        for (event, peer) in roots
            .iter()
            .flat_map(|peer| FLOOR_EVENTS.map(|(_, _, event)| (event, peer)))
            .chain(watch_activation.then_some((ACTIVATE_EVENT, root)))
        {
            history
                .call::<_, ()>(
                    &owner,
                    REGISTRY_PATH,
                    REGISTRY,
                    "RegisterEvent",
                    &(event, Vec::<String>::new(), peer.peer.as_str()),
                    None,
                )
                .await?;
        }
        history.registry_owner = owner;
        // Other listeners can cause the app to emit signals before our
        // registration is confirmed. Those signals cannot supply an anchor.
        history.clear_anchors();
        Ok(history)
    }

    async fn fence_daemon(&mut self) -> Result<(), Error> {
        // The bus daemon can answer while X is frozen. Its reply is ordered
        // after signals already routed to this connection, unlike an empty
        // poll of the stream, which can miss messages still on the wire.
        let owner: String = self
            .call(DBUS, DAEMON_PATH, DBUS, "GetNameOwner", &(REGISTRY,), None)
            .await?;
        (owner == self.registry_owner)
            .then_some(())
            .ok_or(Error::Unreadable)
    }

    pub async fn begin_keyboard_floor(&mut self) -> Result<(), Error> {
        self.floor_changes = None;
        self.fence_daemon().await?;
        self.floor_changes = Some(FloorChanges::default());
        Ok(())
    }

    /// Return the signals routed since the floor began, and keep watching:
    /// [`Self::fence_keyboard_send`] reports what arrives after this reply.
    pub async fn drain_keyboard_floor(&mut self) -> Result<FloorChanges, Error> {
        self.fence_daemon().await?;
        let changes = self.floor_changes.take().ok_or(Error::Unreadable)?;
        self.floor_changes = Some(FloorChanges::default());
        Ok(changes)
    }

    /// Fence the bus again just before a key is sent and return every
    /// watched signal routed since the previous drain, so the caller can
    /// withhold the key on any of them. An accessibility change the app
    /// announces after this reply and before the XTEST write is not seen,
    /// so the key still goes in. This is an accepted limit; the gap measured
    /// well under a millisecond on test desks.
    pub async fn fence_keyboard_send(&mut self) -> Result<FloorChanges, Error> {
        self.fence_daemon().await?;
        #[cfg(feature = "desk-probe")]
        if let Some(at) = self.last_owner_reply.take() {
            crate::desk_trace::point_at("keyboard", "send fence GetNameOwner reply", at);
        }
        self.floor_changes.take().ok_or(Error::Unreadable)
    }

    /// Drain events ordered before a reply from the target app.
    pub async fn fence(&mut self) -> Result<(), Error> {
        let root = self.root.clone();
        let _: Vec<u32> = self.object(&root, "GetState", None).await?;
        Ok(())
    }

    /// Discard events ordered before the app's reply.
    pub async fn begin_classification(&mut self) -> Result<(), Error> {
        self.fence().await?;
        self.events = false;
        Ok(())
    }

    /// Record the start of a new front attempt after draining the old events.
    pub async fn begin_fronting(&mut self) -> Result<(), Error> {
        self.fence().await?;
        self.clear_anchors();
        Ok(())
    }

    fn clear_anchors(&mut self) {
        self.latest_focus_gain = None;
        self.activations.clear();
    }

    pub fn latest_focus_gain(&self) -> Option<(&Object, u64)> {
        self.latest_focus_gain
            .as_ref()
            .map(|(object, sequence)| (object, *sequence))
    }

    pub fn last_focus_change(&self) -> u64 {
        self.last_focus_change
    }

    pub fn last_window_activation(&self, window: &Object) -> Option<u64> {
        self.activations.get(&window.path).copied()
    }

    /// Read on the ordered queue. A reply deadline abandons only the wait,
    /// not a partially sent request; the caller must bound the entire read.
    pub async fn read(
        &mut self,
        field: &Object,
        reply_deadline: Option<Instant>,
    ) -> Result<FocusReading, Error> {
        if field.peer != self.root.peer {
            return Err(Error::Unreadable);
        }
        let role = desk_step!(
            "keyboard",
            "pre-grab Accessible.GetRole (ordered focus history)",
            self.object(field, "GetRole", reply_deadline).await
        )?;
        let role_name = if self.activation_rule.is_some() {
            Some(self.object(field, "GetRoleName", reply_deadline).await?)
        } else {
            None
        };
        let state = desk_step!(
            "keyboard",
            "pre-grab Accessible.GetState (ordered focus history)",
            self.object(field, "GetState", reply_deadline).await
        )?;
        Ok(FocusReading {
            event_seen: self.events,
            state,
            role,
            role_name,
        })
    }

    async fn object<R>(
        &mut self,
        object: &Object,
        method: &str,
        reply_deadline: Option<Instant>,
    ) -> Result<R, Error>
    where
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        let reply_deadline = if let Ok(budget) = super::REPLY_BUDGET.try_with(|budget| *budget) {
            let end = Instant::now() + budget;
            Some(reply_deadline.map_or(end, |limit| end.min(limit)))
        } else {
            reply_deadline
        };
        self.call(
            &object.peer,
            &object.path,
            ACCESSIBLE,
            method,
            &(),
            reply_deadline,
        )
        .await
    }

    async fn call<B, R>(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: &B,
        reply_deadline: Option<Instant>,
    ) -> Result<R, Error>
    where
        B: Serialize + DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        call_destination(destination)?;
        if reply_deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(Error::Timeout);
        }
        let request = Message::method_call(path, member)
            .destination(destination)
            .interface(interface)
            .with_flags(Flags::NO_AUTO_START)
            .build(body)?;
        let serial = request.primary_header().serial_num();
        self.connection.send(&request).await?;

        // zbus backpressures this unfiltered queue rather than dropping its
        // messages. Refuse a flooded queue instead of deciding from a prefix.
        for _ in 0..MAX_MESSAGES_PER_REPLY {
            let next = poll_fn(|cx| Pin::new(&mut self.stream).poll_next(cx));
            let message = match reply_deadline {
                Some(end) => tokio::time::timeout_at(end.into(), next)
                    .await
                    .map_err(|_| Error::Timeout)?,
                None => next.await,
            }
            .ok_or(Error::Unreadable)??;
            let header = message.header();
            let sender = header.sender().map(|name| name.as_str());
            if sender == Some(DBUS) && self.registry_rule.matches(&message)? {
                // A new registry has not inherited this connection's listener.
                self.registry_owner.clear();
                return Err(Error::Unreadable);
            }
            if message.message_type() == Type::Signal {
                self.observe_signal(&message)?;
            }
            // An abandoned request may still reply on this queue. Only the
            // current serial and its original destination can answer it.
            if header.reply_serial() == Some(serial) {
                #[cfg(feature = "desk-probe")]
                if destination == DBUS && member == "GetNameOwner" {
                    self.last_owner_reply = Some(Instant::now());
                }
                reply_sender(destination, sender)?;
                if message.message_type() != Type::MethodReturn || self.connection.is_closed() {
                    return Err(Error::Unreadable);
                }
                if reply_deadline.is_some_and(|end| Instant::now() >= end) {
                    return Err(Error::Timeout);
                }
                return Ok(message.body().deserialize()?);
            }
        }
        Err(Error::Unreadable)
    }

    fn observe_signal(&mut self, message: &Message) -> Result<(), Error> {
        let header = message.header();
        let sender = header.sender().map(|sender| sender.as_str());
        let mut focus_event = false;
        if let Some(peer) = sender.filter(|sender| self.peers.iter().any(|peer| peer == sender)) {
            let member = header.member().map(|name| name.as_str());
            let interface = header.interface().map(|name| name.as_str());
            if interface == Some(OBJECT_EVENT) {
                match member {
                    Some("StateChanged") => {
                        focus_event = signal_kind(message)?.eq_ignore_ascii_case("focused");
                        if let Some(changes) = &mut self.floor_changes {
                            changes.state_changed = true;
                        }
                    }
                    Some("PropertyChange") => {
                        if let Some(changes) = &mut self.floor_changes {
                            if changes.properties.len() == MAX_MESSAGES_PER_REPLY {
                                return Err(Error::Unreadable);
                            }
                            changes.properties.push(signal_kind(message)?);
                        }
                    }
                    Some(member @ ("ChildrenChanged" | "AttributesChanged")) => {
                        if let Some(changes) = &mut self.floor_changes {
                            let objects = if member == "ChildrenChanged" {
                                &mut changes.children
                            } else {
                                &mut changes.attributes
                            };
                            if objects.len() == MAX_MESSAGES_PER_REPLY {
                                return Err(Error::Unreadable);
                            }
                            objects.push(Object {
                                peer: peer.to_owned(),
                                path: signal_path(message)?,
                            });
                        }
                    }
                    _ => {}
                }
            } else if interface == Some(FOCUS_EVENT) && member == Some("Focus") {
                // Legacy Focus can invalidate the pending key's field proof,
                // but a Qt editor still needs a focused state-change signal.
                if let Some(changes) = &mut self.floor_changes {
                    changes.focus_or_activation_changed = true;
                }
            }
        }
        if focus_event {
            self.events = true;
            if self.activation_rule.is_some() {
                self.sequence += 1;
                self.last_focus_change = self.sequence;
                if sender == Some(self.root.peer.as_str()) && focus_detail(message)? == 1 {
                    self.latest_focus_gain = Some((
                        Object {
                            peer: self.root.peer.clone(),
                            path: signal_path(message)?,
                        },
                        self.sequence,
                    ));
                }
            }
        } else if let Some(rule) = &self.activation_rule {
            if sender == Some(self.root.peer.as_str()) && rule.matches(message)? {
                self.sequence += 1;
                self.activations
                    .insert(signal_path(message)?, self.sequence);
                // Even a different window's activation can invalidate the pending key.
                if let Some(changes) = &mut self.floor_changes {
                    changes.focus_or_activation_changed = true;
                }
            }
        }
        Ok(())
    }
}

fn signal_kind(message: &Message) -> Result<String, Error> {
    Ok(message.body().deserialize_ignore_signature()?)
}

fn signal_path(message: &Message) -> Result<String, Error> {
    message
        .header()
        .path()
        .map(ToString::to_string)
        .ok_or(Error::Unreadable)
}

fn focus_detail(message: &Message) -> Result<i32, Error> {
    // The details follow the event kind in both the Qt and modern AT-SPI
    // signal layouts, which differ in the body fields after the details.
    let (_kind, detail): (String, i32) = message.body().deserialize_ignore_signature()?;
    Ok(detail)
}

impl From<zbus::Error> for Error {
    fn from(_: zbus::Error) -> Self {
        Self::Unreadable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ordered_focus_history_discards_an_abandoned_reply_during_retry() {
        let (connection, mut fixture) = reply_fixture::ReplyFixture::new().await;
        let field = Object {
            peer: ":1.42".into(),
            path: "/fixture/entry".into(),
        };
        let mut history = FocusHistory {
            stream: MessageStream::from(&connection),
            connection,
            peers: vec![field.peer.clone()],
            activation_rule: None,
            registry_rule: OwnedMatchRule::from(
                MatchRule::builder()
                    .member("NameOwnerChanged")
                    .build()
                    .unwrap(),
            ),
            registry_owner: String::new(),
            root: field.clone(),
            events: false,
            sequence: 0,
            last_focus_change: 0,
            latest_focus_gain: None,
            activations: HashMap::new(),
            floor_changes: None,
            #[cfg(feature = "desk-probe")]
            last_owner_reply: None,
        };
        // Abandon the first read only after its request is on the queue. A
        // short reply deadline would race the check before the send: on a
        // slow runner the read timed out before sending anything.
        let abandoned = tokio::select! {
            biased;
            request = fixture.request(&field.peer, "GetRole") => request,
            reading = history.read(&field, None) => {
                panic!("the unanswered read finished: {:?}", reading.map(|r| r.role))
            }
        };

        for sender in [":1.42", ":1.43"] {
            let answer = async {
                let retry = fixture.request(&field.peer, "GetRole").await;
                // The old reply is from the right app but has the wrong
                // serial. It also has a different role from the fresh reply.
                fixture.reply(
                    Message::method_return(&abandoned.header())
                        .sender(field.peer.as_str())
                        .build(&40_u32)
                        .unwrap(),
                );
                fixture.reply(
                    Message::method_return(&retry.header())
                        .sender(sender)
                        .build(&61_u32)
                        .unwrap(),
                );
                if sender == field.peer {
                    let state = fixture.request(&field.peer, "GetState").await;
                    fixture.reply(
                        Message::method_return(&state.header())
                            .sender(sender)
                            .build(&vec![1_u32 << STATE_FOCUSED, 0])
                            .unwrap(),
                    );
                }
            };
            let (reading, ()) = tokio::join!(history.read(&field, None), answer);
            if sender == field.peer {
                let reading = reading.unwrap();
                assert_eq!(reading.state, [1 << STATE_FOCUSED, 0]);
                assert_eq!(reading.role, 61);
            } else {
                assert!(matches!(reading, Err(Error::Unreadable)));
                fixture.assert_no_request();
            }
        }
    }

    #[cfg(feature = "atspi-test-support")]
    #[tokio::test]
    async fn sibling_focus_change_is_newer_but_cannot_supply_a_qt_anchor() {
        use fixture::KeyboardEvent::EditorFocused;

        let bus = fixture::TestAtspiBus::start().await;
        bus.enable_keyboard_focus_events();
        let qt = bus.app("Qt editor").await;
        let gtk = bus.app("GTK chooser").await;
        let roots = [&qt, &gtk].map(|app| Object {
            peer: app.peer().to_owned(),
            path: ROOT.to_owned(),
        });
        let mut history = FocusHistory::subscribe_process(&bus.selected, &roots[0], &roots, true)
            .await
            .unwrap();

        qt.emit_keyboard_event(EditorFocused).await;
        history.fence().await.unwrap();
        let (field, sequence) = history.latest_focus_gain().unwrap();
        let field = field.clone();
        assert_eq!(field.peer, roots[0].peer);

        gtk.emit_keyboard_event(EditorFocused).await;
        assert!(history.read(&field, None).await.unwrap().event_seen);
        assert_eq!(history.last_focus_change(), sequence + 1);
        assert_eq!(history.latest_focus_gain(), Some((&field, sequence)));
    }

    #[cfg(feature = "atspi-test-support")]
    #[tokio::test]
    async fn qt_focus_history_ignores_foreign_focus_gains() {
        use fixture::KeyboardEvent::{
            EditorFocused, EditorUnfocused, TreeFocused, WindowActivated,
        };

        let bus = fixture::TestAtspiBus::start().await;
        bus.enable_keyboard_focus_events();
        let app = bus.app("Focused app").await;
        let foreign = bus.app("Other app").await;
        let root = Object {
            peer: app.peer().into(),
            path: ROOT.into(),
        };
        let mut history = FocusHistory::subscribe(&bus.selected, &root, true)
            .await
            .unwrap();

        foreign.emit_keyboard_event(EditorFocused).await;
        history.fence().await.unwrap();
        assert!(history.latest_focus_gain().is_none());

        app.emit_keyboard_event(EditorUnfocused).await;
        history.fence().await.unwrap();
        assert!(history.latest_focus_gain().is_none());
        assert_eq!(history.last_focus_change(), 1);

        app.emit_keyboard_event(WindowActivated).await;
        app.emit_keyboard_event(EditorFocused).await;
        foreign.emit_keyboard_event(TreeFocused).await;
        history.fence().await.unwrap();
        let (field, sequence) = history.latest_focus_gain().unwrap();
        assert_eq!(field.peer, root.peer);
        assert_eq!(field.path, "/fixture/entry");
        assert_eq!(sequence, 3);
        assert_eq!(history.last_focus_change(), sequence);
    }

    #[cfg(feature = "atspi-test-support")]
    #[tokio::test]
    async fn keyboard_floor_listens_for_attribute_changes_and_late_signals() {
        use fixture::KeyboardEvent::{EditorAttributesChanged, EditorNameChanged};

        let bus = fixture::TestAtspiBus::start().await;
        bus.enable_keyboard_focus_events();
        let app = bus.app("Floor listener").await;
        let root = Object {
            peer: app.peer().into(),
            path: ROOT.into(),
        };
        let mut history = FocusHistory::subscribe(&bus.selected, &root, false)
            .await
            .unwrap();
        // Each floor event is registered with the registry for this app,
        // so a bridge that only emits listened-for events still sends it.
        for (_, _, event) in FLOOR_EVENTS {
            assert!(bus.has_listener(app.peer(), event), "{event}");
        }
        assert!(bus.has_listener(app.peer(), "object:attributes-changed"));

        history.begin_keyboard_floor().await.unwrap();
        app.emit_keyboard_event(EditorAttributesChanged).await;
        let changes = history.drain_keyboard_floor().await.unwrap();
        let entry = Object {
            peer: root.peer.clone(),
            path: "/fixture/entry".into(),
        };
        assert_eq!(changes.attributes, [entry]);
        assert!(!changes.is_empty());

        // A signal routed after the drain is reported by the send fence.
        assert!(history.fence_keyboard_send().await.unwrap().is_empty());
        history.begin_keyboard_floor().await.unwrap();
        history.drain_keyboard_floor().await.unwrap();
        app.emit_keyboard_event(EditorNameChanged).await;
        let late = history.fence_keyboard_send().await.unwrap();
        assert_eq!(late.properties, ["accessible-name"]);
        assert!(matches!(
            history.fence_keyboard_send().await,
            Err(Error::Unreadable)
        ));
    }

    #[cfg(feature = "atspi-test-support")]
    #[tokio::test]
    async fn keyboard_floor_fences_legacy_focus_and_qt_window_activation() {
        use fixture::KeyboardEvent::{LegacyFocus, SecondWindowActivated};

        let bus = fixture::TestAtspiBus::start().await;
        bus.enable_keyboard_focus_events();
        let qt = bus.app("Qt editor").await;
        let sibling = bus.app("Sibling peer").await;
        let roots = [&qt, &sibling].map(|app| Object {
            peer: app.peer().to_owned(),
            path: ROOT.to_owned(),
        });
        let mut history = FocusHistory::subscribe_process(&bus.selected, &roots[0], &roots, true)
            .await
            .unwrap();
        assert!(bus.has_listener(qt.peer(), "focus:"));
        assert!(bus.has_listener(sibling.peer(), "focus:"));
        assert!(bus.has_listener(qt.peer(), "window:activate"));

        for (app, event) in [(&sibling, LegacyFocus), (&qt, SecondWindowActivated)] {
            history.begin_keyboard_floor().await.unwrap();
            app.emit_keyboard_event(event).await;
            assert!(
                history
                    .drain_keyboard_floor()
                    .await
                    .unwrap()
                    .focus_or_activation_changed
            );
            assert!(history.fence_keyboard_send().await.unwrap().is_empty());

            history.begin_keyboard_floor().await.unwrap();
            assert!(history.drain_keyboard_floor().await.unwrap().is_empty());
            app.emit_keyboard_event(event).await;
            assert!(
                history
                    .fence_keyboard_send()
                    .await
                    .unwrap()
                    .focus_or_activation_changed
            );
            assert!(history.latest_focus_gain().is_none());
        }
    }

    #[cfg(feature = "atspi-test-support")]
    #[tokio::test]
    async fn a_disconnected_focus_history_cannot_report_unchanged_focus() {
        let bus = fixture::TestAtspiBus::start().await;
        bus.enable_keyboard_focus_events();
        let app = bus.app("Focus history").await;
        let root = Object {
            peer: app.peer().into(),
            path: ROOT.into(),
        };
        let field = Object {
            peer: root.peer.clone(),
            path: "/fixture/entry".into(),
        };
        let mut history = FocusHistory::subscribe(&bus.selected, &root, false)
            .await
            .unwrap();
        history.begin_classification().await.unwrap();
        assert!(!history.read(&field, None).await.unwrap().event_seen);
        history.connection.clone().close().await.unwrap();
        assert!(matches!(
            history.read(&field, None).await,
            Err(Error::Unreadable)
        ));
        let bus = Bus::connect(&bus.selected).await.unwrap();
        assert_eq!(
            bus.state(&field).await.unwrap()[0] & (1 << STATE_FOCUSED),
            1 << STATE_FOCUSED
        );
    }
}
