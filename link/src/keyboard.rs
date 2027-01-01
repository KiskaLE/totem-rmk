//! Keyboard side of the link.

use core::future::Future;

use crate::crypto::{Aes128, Key, Session, NONCE_LEN};
use crate::frame::{
    Battery, Frame, Status, ACK_HEADER, ANSWER, ANSWER_LEN, DATA, DATA_HEADER, DATA_LEN,
    GREETING_HEADER, HELLO, HELLO_LEN, POLL, POLL_LEN, QUESTION,
};
use crate::hop::{Anchor, Sweep};
use crate::slot::{Exchange, Request};
use crate::vial::{Message, Polling};
use crate::Report;

/// How long to try to reach a connected dongle. Reports wait in a queue in the
/// meantime, so a short disturbance doesn't lose any keys.
const CONNECTED_PATIENCE_US: u64 = 1_000_000;

/// The same without a dongle. Short, so that typing out of range doesn't pile up.
const DISCONNECTED_PATIENCE_US: u64 = 100_000;

/// After this many slots without a reply, the dongle has probably restarted or
/// it is a different one. Both need a new session.
const SILENT_SLOTS: u32 = 2;

/// The hardware needed by the link.
pub trait Radio {
    /// Time since the start of the keyboard.
    fn now_us(&self) -> u64;

    /// Waits for a slot and lets the exchange use it. Returns it afterwards or
    /// nothing if there was no slot.
    fn run(&mut self, exchange: Exchange) -> impl Future<Output = Option<Exchange>>;

    fn random(&mut self) -> [u8; NONCE_LEN];
}

/// What the keyboard has for the dongle.
enum Content<'a> {
    Report(&'a Report),
    Poll,
    Answer(&'a Message),
}

/// A genuine reply of the dongle.
struct Reply {
    question: Option<Message>,
}

struct Peer {
    session: Session,
    receiver_verified: bool,
    /// Counter of the last frame.
    counter: u32,
}

pub struct Keyboard<A> {
    right: bool,
    receiver: Option<[u8; 6]>,
    aes: A,
    key: Key,
    peer: Option<Peer>,
    anchor: Option<Anchor>,
    leds: u8,
    battery: Battery,
    polling: Polling,
}

impl<A: Aes128> Keyboard<A> {
    pub fn matrix(aes: A, master: Key, right: bool) -> Self {
        let key = master.matrix(&aes, right);
        Self {
            right,
            ..Self::new(aes, key)
        }
    }

    pub async fn send_chunk(&mut self, radio: &mut impl Radio, chunk: &Message) -> bool {
        self.exchange(radio, Content::Answer(chunk)).await.is_some()
    }

    pub fn new(aes: A, key: Key) -> Self {
        Self {
            right: false,
            receiver: None,
            aes,
            key,
            peer: None,
            anchor: None,
            leds: 0,
            battery: Battery::default(),
            polling: Polling::default(),
        }
    }

    /// Only a right half waking without the BLE control link needs a target.
    pub fn target_receiver(&mut self, receiver: Option<[u8; 6]>) {
        if self.right && self.receiver != receiver {
            self.receiver = receiver;
            self.peer = None;
            self.stop_polling();
        }
    }

    /// Whether the dongle answered the last time.
    pub fn is_connected(&self) -> bool {
        self.peer.is_some()
    }

    /// Lock LEDs of the computer as of the last reply.
    pub fn leds(&self) -> u8 {
        self.leds
    }

    /// The dongle gets it together with the next report.
    pub fn set_battery(&mut self, battery: Battery) {
        self.battery = battery;
    }

    /// Delivers one report. Returns false if the dongle didn't answer in time.
    ///
    /// The report may have been delivered even then, only the replies got lost.
    pub async fn deliver(&mut self, radio: &mut impl Radio, report: &Report) -> bool {
        self.exchange(radio, Content::Report(report))
            .await
            .is_some()
    }

    /// When to call [`Self::poll`] the next time, unless Vial seems to be closed.
    pub fn next_poll_us(&self) -> Option<u64> {
        self.polling.next_us().filter(|_| self.is_connected())
    }

    /// Delivers the answer for Vial or comes for a question. The question may be the same as
    /// the last time as long as its answer hasn't been delivered.
    ///
    /// It can be cancelled at any time and called again.
    pub async fn poll(&mut self, radio: &mut impl Radio) -> Option<Message> {
        let answer = self.polling.answer;
        let content = answer.as_ref().map_or(Content::Poll, Content::Answer);
        let reply = self.exchange(radio, content).await?;
        self.polling.answer = None;
        self.polling.polled_us = radio.now_us();
        reply.question
    }

    /// Gives the answer to a question from [`Self::poll`].
    pub fn answer(&mut self, answer: Message) {
        self.polling.answer = Some(answer);
    }

    /// Doesn't care about Vial until there is another question.
    pub fn stop_polling(&mut self) {
        self.polling = Polling::default();
    }

    /// Repeats the content until the dongle replies. Returns nothing if it takes too long.
    async fn exchange(&mut self, radio: &mut impl Radio, content: Content<'_>) -> Option<Reply> {
        let started_us = radio.now_us();
        // A cancelled identity check must never leave a usable session.
        if self
            .peer
            .as_ref()
            .is_some_and(|peer| !peer.receiver_verified)
        {
            self.peer = None;
        }
        let mut data = self.seal(&content);
        let mut sweep = match data {
            Some(_) => Sweep::follow(self.anchor, started_us),
            None => Sweep::search(self.anchor),
        };
        let mut patience_us = if data.is_some() {
            CONNECTED_PATIENCE_US
        } else {
            DISCONNECTED_PATIENCE_US
        };
        let mut silent_slots = 0;
        let mut verifying_target = false;

        while radio.now_us() - started_us < patience_us {
            let nonce = radio.random();
            let mut request = data.unwrap_or_else(|| self.hello(&nonce));
            if self.right {
                request.mark_right();
            }
            let Some(exchange) = radio.run(Exchange::new(request, sweep.clone())).await else {
                continue;
            };
            let reply;
            (reply, sweep) = exchange.into_reply();
            let Some((mut reply, sent_us)) = reply else {
                silent_slots += 1;
                if silent_slots == SILENT_SLOTS {
                    data = None;
                    sweep = Sweep::search(self.anchor);
                }
                continue;
            };

            if data.is_some() {
                if let Some(reply) = self.acknowledged(&mut reply, sent_us) {
                    if verifying_target {
                        // Verify the identity inside the authenticated session
                        // before sending a single key, including after retries.
                        let matches = reply.question.is_some_and(|q| {
                            q.id == crate::matrix::RECEIVER_ID
                                && Some(&q.data[..6]) == self.receiver.as_ref().map(|id| &id[..])
                        });
                        self.stop_polling();
                        if !matches {
                            self.peer = None;
                            return None;
                        }
                        if let Some(peer) = self.peer.as_mut() {
                            peer.receiver_verified = true;
                        }
                        verifying_target = false;
                        data = self.seal(&content);
                        sweep = Sweep::follow(self.anchor, radio.now_us());
                        silent_slots = 0;
                        continue;
                    }
                    return Some(reply);
                }
            } else if self.welcomed(&nonce, &mut reply, sent_us) {
                sweep = Sweep::follow(self.anchor, radio.now_us());
                verifying_target = self.receiver.is_some();
                data = if verifying_target {
                    self.seal(&Content::Poll)
                } else {
                    self.seal(&content)
                };
                patience_us = CONNECTED_PATIENCE_US;
                silent_slots = 0;
            }
        }

        self.peer = None;
        None
    }

    fn hello(&self, nonce: &[u8; NONCE_LEN]) -> Request {
        let mut frame = Frame::with_len(HELLO_LEN);
        let payload = frame.payload_mut();
        payload[0] = HELLO;
        payload[1..GREETING_HEADER].copy_from_slice(nonce);
        payload[GREETING_HEADER..].copy_from_slice(&self.key.sign_hello(&self.aes, nonce));
        if let Some(receiver) = self.receiver {
            frame.target_hello(receiver);
        }
        Request::new(frame)
    }

    /// Starts a session if the reply to our Hello is genuine.
    fn welcomed(&mut self, nonce: &[u8; NONCE_LEN], reply: &mut Frame, sent_us: u64) -> bool {
        let payload = reply.payload_mut();
        let mut dongle_nonce = [0; NONCE_LEN];
        dongle_nonce.copy_from_slice(&payload[1..GREETING_HEADER]);
        let session = Session::new(&self.aes, &self.key, nonce, &dongle_nonce);
        if !session.open(&self.aes, 0, payload, GREETING_HEADER) {
            return false;
        }
        self.update_status(&payload[GREETING_HEADER..], sent_us);
        self.peer = Some(Peer {
            session,
            receiver_verified: self.receiver.is_none(),
            counter: 0,
        });
        true
    }

    /// Prepares a frame of the session, unless there is none.
    fn seal(&mut self, content: &Content) -> Option<Request> {
        let peer = self.peer.as_mut()?;
        peer.counter += 1;
        let (kind, len) = match content {
            Content::Report(_) => (DATA, DATA_LEN),
            Content::Poll => (POLL, POLL_LEN),
            Content::Answer(_) => (ANSWER, ANSWER_LEN),
        };
        let mut frame = Frame::with_len(len);
        let payload = frame.payload_mut();
        payload[0] = kind;
        payload[1] = peer.session.id;
        payload[2..DATA_HEADER].copy_from_slice(&peer.counter.to_le_bytes());
        let body = &mut payload[DATA_HEADER..];
        match content {
            Content::Report(report) => {
                body[..Report::LEN].copy_from_slice(&report.to_bytes());
                body[Report::LEN..][..Battery::LEN].copy_from_slice(&self.battery.to_bytes());
            }
            Content::Poll => {}
            Content::Answer(answer) => body[..Message::LEN].copy_from_slice(&answer.to_bytes()),
        }
        peer.session
            .seal(&self.aes, peer.counter, payload, DATA_HEADER);
        Some(Request::new(frame))
    }

    /// Checks a reply. The exchange already made sure it belongs to our last frame.
    fn acknowledged(&mut self, reply: &mut Frame, sent_us: u64) -> Option<Reply> {
        let peer = self.peer.as_ref()?;
        let payload = reply.payload_mut();
        let counter = read_u32(&payload[DATA_HEADER..]);
        if !peer.session.open(&self.aes, counter, payload, ACK_HEADER) {
            return None;
        }
        let (status, content) = payload[ACK_HEADER..].split_at(Status::LEN);
        let question = (payload[0] == QUESTION).then(|| Message::from_bytes(content));
        if question.is_some() || content[0] != 0 {
            self.polling.asked_us = Some(sent_us);
        }
        self.update_status(status, sent_us);
        Some(Reply { question })
    }

    fn update_status(&mut self, bytes: &[u8], sent_us: u64) {
        let mut status = [0; Status::LEN];
        status.copy_from_slice(&bytes[..Status::LEN]);
        let status = Status::from_bytes(status);
        self.leds = status.leds;
        self.anchor = Some(Anchor::new(status.position, sent_us));
    }
}

pub(crate) fn read_u32(bytes: &[u8]) -> u32 {
    let mut value = [0; 4];
    value.copy_from_slice(&bytes[..4]);
    u32::from_le_bytes(value)
}
