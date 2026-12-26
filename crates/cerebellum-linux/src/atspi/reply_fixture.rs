//! In-process messages for testing zbus's pending-call path. No test message
//! from this transport is sent on a socket or delivered to a real D-Bus peer.

use std::io;
use std::os::fd::OwnedFd;
use std::time::Duration;

use tokio::sync::mpsc;
use zbus::connection::socket::{BoxedSplit, ReadHalf, WriteHalf};
use zbus::export::async_trait::async_trait;
use zbus::{connection::Builder, Connection, Message};

#[derive(Debug)]
struct Reads(mpsc::UnboundedReceiver<Message>);

#[async_trait]
impl ReadHalf for Reads {
    async fn receive_message(
        &mut self,
        _: u64,
        bytes: &mut Vec<u8>,
        fds: &mut Vec<OwnedFd>,
    ) -> zbus::Result<Message> {
        assert!(bytes.is_empty() && fds.is_empty());
        self.0.recv().await.ok_or_else(disconnected)
    }
}

#[derive(Debug)]
struct Writes(mpsc::UnboundedSender<Message>);

#[async_trait]
impl WriteHalf for Writes {
    async fn send_message(&mut self, message: &Message) -> zbus::Result<()> {
        self.0.send(message.clone()).map_err(|_| disconnected())
    }

    async fn close(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn disconnected() -> zbus::Error {
    io::Error::from(io::ErrorKind::BrokenPipe).into()
}

pub(crate) struct ReplyFixture {
    requests: mpsc::UnboundedReceiver<Message>,
    replies: mpsc::UnboundedSender<Message>,
}

impl ReplyFixture {
    pub(crate) async fn new() -> (Connection, Self) {
        let (replies, receive_reply) = mpsc::unbounded_channel();
        let (send_request, requests) = mpsc::unbounded_channel();
        let channel = BoxedSplit::new(
            Box::new(Reads(receive_reply)),
            Box::new(Writes(send_request)),
        );
        let connection = Builder::authenticated_socket(channel, "123456789abcdef0123456789abcdef0")
            .method_timeout(Duration::from_secs(2))
            .build()
            .await
            .unwrap();
        (connection, Self { requests, replies })
    }

    pub(crate) async fn next_request(&mut self) -> Message {
        tokio::time::timeout(Duration::from_secs(2), self.requests.recv())
            .await
            .expect("expected a method call")
            .unwrap()
    }

    pub(crate) async fn request(&mut self, destination: &str, member: &str) -> Message {
        let message = self.next_request().await;
        assert_eq!(
            message.header().destination().unwrap().as_str(),
            destination
        );
        assert_eq!(message.header().member().unwrap().as_str(), member);
        message
    }

    pub(crate) fn reply(&self, message: Message) {
        self.replies.send(message).unwrap();
    }

    pub(crate) fn assert_no_request(&mut self) {
        assert!(matches!(
            self.requests.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}
