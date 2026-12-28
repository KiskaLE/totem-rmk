//! Keyboard side of the link.

use core::future::Future;

use crate::crypto::{Aes128, Key, Session, NONCE_LEN};
use crate::frame::{
    Battery, Frame, Status, ACK_HEADER, DATA, DATA_HEADER, DATA_LEN, GREETING_HEADER, HELLO,
    HELLO_LEN,
};
use crate::hop::{Anchor, Sweep};
use crate::slot::{Exchange, Request};
use crate::Report;

/// How long to try to deliver a report to a connected dongle. Reports wait in a
/// queue in the meantime, so a short disturbance doesn't lose any keys.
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

struct Peer {
    session: Session,
    /// Counter of the last report.
    counter: u32,
}

pub struct Keyboard<A> {
    aes: A,
    key: Key,
    peer: Option<Peer>,
    anchor: Option<Anchor>,
    leds: u8,
    battery: Battery,
}

impl<A: Aes128> Keyboard<A> {
    pub fn new(aes: A, key: Key) -> Self {
        Self {
            aes,
            key,
            peer: None,
            anchor: None,
            leds: 0,
            battery: Battery::default(),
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
        let started_us = radio.now_us();
        let mut data = self.seal(report);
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

        while radio.now_us() - started_us < patience_us {
            let nonce = radio.random();
            let request = data.unwrap_or_else(|| self.hello(&nonce));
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
                if self.acknowledged(&mut reply, sent_us) {
                    return true;
                }
            } else if self.welcomed(&nonce, &mut reply, sent_us) {
                sweep = Sweep::follow(self.anchor, radio.now_us());
                data = self.seal(report);
                patience_us = CONNECTED_PATIENCE_US;
                silent_slots = 0;
            }
        }

        self.peer = None;
        false
    }

    fn hello(&self, nonce: &[u8; NONCE_LEN]) -> Request {
        let mut frame = Frame::with_len(HELLO_LEN);
        let payload = frame.payload_mut();
        payload[0] = HELLO;
        payload[1..GREETING_HEADER].copy_from_slice(nonce);
        payload[GREETING_HEADER..].copy_from_slice(&self.key.sign_hello(&self.aes, nonce));
        Request::hello(frame)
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
            counter: 0,
        });
        true
    }

    /// Prepares a report for sending, unless there is no session.
    fn seal(&mut self, report: &Report) -> Option<Request> {
        let peer = self.peer.as_mut()?;
        peer.counter += 1;
        let mut frame = Frame::with_len(DATA_LEN);
        let payload = frame.payload_mut();
        payload[0] = DATA;
        payload[1] = peer.session.id;
        payload[2..DATA_HEADER].copy_from_slice(&peer.counter.to_le_bytes());
        let content = &mut payload[DATA_HEADER..];
        content[..Report::LEN].copy_from_slice(&report.to_bytes());
        content[Report::LEN..][..Battery::LEN].copy_from_slice(&self.battery.to_bytes());
        peer.session
            .seal(&self.aes, peer.counter, payload, DATA_HEADER);
        Some(Request::data(frame))
    }

    /// Checks an acknowledgement. The exchange already made sure it belongs to our last report.
    fn acknowledged(&mut self, reply: &mut Frame, sent_us: u64) -> bool {
        let Some(peer) = &self.peer else { return false };
        let payload = reply.payload_mut();
        let counter = read_u32(&payload[DATA_HEADER..]);
        if !peer.session.open(&self.aes, counter, payload, ACK_HEADER) {
            return false;
        }
        self.update_status(&payload[ACK_HEADER..], sent_us);
        true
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
