//! Use method replies on the same D-Bus receive queue to order focus events.

use std::future::poll_fn;
use std::pin::Pin;

use zbus::export::futures_core::Stream;
use zbus::message::{Flags, Type};
use zbus::{MatchRule, Message, MessageStream, OwnedMatchRule};

use super::*;

const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const REGISTRY_PATH: &str = "/org/a11y/atspi/registry";
const FOCUS_EVENT: &str = "object:state-changed:focused";
const MAX_MESSAGES_PER_REPLY: usize = 64;

pub struct FocusHistory {
    // Nothing else shares the connection or can remove its bus matches. A
    // disconnect removes both the matches and the registry registration.
    connection: Connection,
    stream: MessageStream,
    focus_rule: OwnedMatchRule,
    registry_rule: OwnedMatchRule,
    root: Object,
    events: bool,
}

pub struct FocusReading {
    pub event_seen: bool,
    pub state: Vec<u32>,
    pub role: u32,
}

impl FocusHistory {
    pub async fn subscribe(selected: &AccessibilityBus, root: &Object) -> Result<Self, Error> {
        if !root.is_unique() {
            return Err(Error::Unreadable);
        }
        let Bus(connection, _, _) = Bus::connect(selected).await?;
        let focus_rule = OwnedMatchRule::from(
            MatchRule::builder()
                .msg_type(Type::Signal)
                .sender(root.peer.as_str())
                .interface("org.a11y.atspi.Event.Object")
                .member("StateChanged")
                .add_arg("focused")
                .build()?,
        );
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
            focus_rule,
            registry_rule,
            root: root.clone(),
            events: false,
        };
        // Subscribe the receive queue before installing either bus match.
        for rule in [
            history.registry_rule.to_string(),
            history.focus_rule.to_string(),
        ] {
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
        history
            .call::<_, ()>(
                &owner,
                REGISTRY_PATH,
                REGISTRY,
                "RegisterEvent",
                &(FOCUS_EVENT, Vec::<String>::new(), root.peer.as_str()),
                None,
            )
            .await?;
        Ok(history)
    }

    /// Discard events ordered before the app's reply, before classifying it.
    pub async fn begin_classification(&mut self) -> Result<(), Error> {
        let root = self.root.clone();
        let _: Vec<u32> = self.object(&root, "GetState", None).await?;
        self.events = false;
        Ok(())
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
        let state = desk_step!(
            "keyboard",
            "under-grab Accessible.GetState (ordered focus history)",
            self.object(field, "GetState", reply_deadline).await
        )?;
        let role = desk_step!(
            "keyboard",
            "under-grab Accessible.GetRole (ordered focus history)",
            self.object(field, "GetRole", reply_deadline).await
        )?;
        Ok(FocusReading {
            event_seen: self.events,
            state,
            role,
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
                return Err(Error::Unreadable);
            }
            if self.focus_rule.matches(&message)? {
                self.events = true;
            }
            // An abandoned request may still reply on this queue. Only the
            // current serial and its original destination can answer it.
            if header.reply_serial() == Some(serial) {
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
            focus_rule: OwnedMatchRule::from(
                MatchRule::builder().member("StateChanged").build().unwrap(),
            ),
            registry_rule: OwnedMatchRule::from(
                MatchRule::builder()
                    .member("NameOwnerChanged")
                    .build()
                    .unwrap(),
            ),
            root: field.clone(),
            events: false,
        };
        let (timed_out, abandoned) = tokio::join!(
            history.read(
                &field,
                Some(Instant::now() + std::time::Duration::from_millis(8))
            ),
            fixture.request(&field.peer, "GetState"),
        );
        assert!(matches!(timed_out, Err(Error::Timeout)));

        for sender in [":1.42", ":1.43"] {
            let answer = async {
                let retry = fixture.request(&field.peer, "GetState").await;
                // The old reply is from the right app but has the wrong
                // serial. It also has a different state from the fresh reply.
                fixture.reply(
                    Message::method_return(&abandoned.header())
                        .sender(field.peer.as_str())
                        .build(&vec![0_u32, 0])
                        .unwrap(),
                );
                fixture.reply(
                    Message::method_return(&retry.header())
                        .sender(sender)
                        .build(&vec![1_u32 << STATE_FOCUSED, 0])
                        .unwrap(),
                );
                if sender == field.peer {
                    let role = fixture.request(&field.peer, "GetRole").await;
                    fixture.reply(
                        Message::method_return(&role.header())
                            .sender(sender)
                            .build(&61_u32)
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
        let mut history = FocusHistory::subscribe(&bus.selected, &root).await.unwrap();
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
