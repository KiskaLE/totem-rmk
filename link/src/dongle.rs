//! Dongle side of the link.

use crate::crypto::{Aes128, Key, Session, NONCE_LEN};
use crate::frame::{
    Battery, Frame, Status, ACK, ACK_HEADER, ACK_LEN, ANSWER, ANSWER_LEN, DATA, DATA_HEADER,
    DATA_LEN, GREETING_HEADER, HELLO, HELLO_LEN, POLL, POLL_LEN, QUESTION, QUESTION_LEN, WELCOME,
    WELCOME_LEN,
};
use crate::keyboard::read_u32;
use crate::vial::Message;
use crate::Report;

struct Peer {
    session: Session,
    /// Counter of the last frame from the keyboard.
    received: u32,
    /// Counter of our last reply.
    sent: u32,
    /// Whether a report has come.
    has_reported: bool,
}

/// A new report from the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Received {
    pub report: Report,
    pub battery: Battery,
    /// The first one of a session. Whatever was held before may have been released since.
    pub first: bool,
}

#[derive(Default)]
pub struct Handled {
    /// A valid session packet (including a retry or poll), never a greeting.
    pub authenticated: bool,
    /// First authenticated message of a new keyboard session.
    pub started: bool,
    /// Has to be sent right away on the channel the frame came from.
    pub reply: Option<Frame>,
    pub received: Option<Received>,
    /// An answer for Vial.
    pub answer: Option<Message>,
}

pub struct Dongle<A> {
    aes: A,
    key: Key,
    seed: [u8; 16],
    nonces: u64,
    active: Option<Peer>,
    /// Session that waits for its first frame. Anybody can replay an old Hello,
    /// so only this frame proves that the keyboard is really there.
    pending: Option<Peer>,
}

impl<A: Aes128> Dongle<A> {
    /// The seed has to be random, it's the source of all nonces.
    pub fn new(aes: A, key: Key, seed: [u8; 16]) -> Self {
        Self {
            aes,
            key,
            seed,
            nonces: 0,
            active: None,
            pending: None,
        }
    }

    /// Handles a frame that passed the CRC check. The keyboard learns about the `question`
    /// that Vial has for it.
    ///
    /// Without `room` for another report, new reports aren't acknowledged. The
    /// keyboard will send them again.
    pub fn handle(
        &mut self,
        frame: &Frame,
        status: Status,
        room: bool,
        question: Option<Message>,
    ) -> Handled {
        let mut frame = *frame;
        let payload = frame.payload_mut();
        match (payload.first(), payload.len()) {
            (Some(&HELLO), HELLO_LEN) => Handled {
                reply: self.greet(payload, status),
                ..Handled::default()
            },
            (Some(&DATA), DATA_LEN) | (Some(&POLL), POLL_LEN) | (Some(&ANSWER), ANSWER_LEN) => self
                .receive(payload, status, room, question)
                .unwrap_or_default(),
            _ => Handled::default(),
        }
    }

    fn greet(&mut self, payload: &[u8], status: Status) -> Option<Frame> {
        let mut keyboard_nonce = [0; NONCE_LEN];
        keyboard_nonce.copy_from_slice(&payload[1..GREETING_HEADER]);
        if !self
            .key
            .verify_hello(&self.aes, &keyboard_nonce, &payload[GREETING_HEADER..])
        {
            return None;
        }

        let nonce = self.new_nonce();
        let session = Session::new(&self.aes, &self.key, &keyboard_nonce, &nonce);
        let mut reply = Frame::with_len(WELCOME_LEN);
        let payload = reply.payload_mut();
        payload[0] = WELCOME;
        payload[1..GREETING_HEADER].copy_from_slice(&nonce);
        payload[GREETING_HEADER..][..Status::LEN].copy_from_slice(&status.to_bytes());
        session.seal(&self.aes, 0, payload, GREETING_HEADER);
        self.pending = Some(Peer {
            session,
            received: 0,
            sent: 0,
            has_reported: false,
        });
        Some(reply)
    }

    fn receive(
        &mut self,
        payload: &mut [u8],
        status: Status,
        room: bool,
        question: Option<Message>,
    ) -> Option<Handled> {
        let (kind, id) = (payload[0], payload[1]);
        let counter = read_u32(&payload[2..]);
        let is_pending = self
            .pending
            .as_ref()
            .is_some_and(|peer| peer.session.id == id);
        let peer = if is_pending {
            &self.pending
        } else {
            &self.active
        }
        .as_ref()?;
        if peer.session.id != id
            || counter < peer.received
            || !peer.session.open(&self.aes, counter, payload, DATA_HEADER)
        {
            return None;
        }

        let mut handled = Handled {
            authenticated: true,
            ..Handled::default()
        };
        if is_pending && !room {
            return None;
        }
        // The same counter means that the keyboard didn't get our reply.
        if counter > peer.received {
            let content = &payload[DATA_HEADER..];
            match kind {
                DATA | ANSWER if !room => return None,
                DATA => {
                    let mut report = [0; Report::LEN];
                    report.copy_from_slice(&content[..Report::LEN]);
                    let mut battery = [0; Battery::LEN];
                    battery.copy_from_slice(&content[Report::LEN..][..Battery::LEN]);
                    handled.received = Report::from_bytes(report).map(|report| Received {
                        report,
                        battery: Battery::from_bytes(battery),
                        first: !peer.has_reported,
                    });
                }
                ANSWER => handled.answer = Some(Message::from_bytes(content)),
                _ => {}
            }
        }
        if is_pending {
            handled.started = true;
            self.active = self.pending.take();
        }

        let peer = self.active.as_mut()?;
        peer.received = counter;
        peer.sent += 1;
        peer.has_reported |= kind == DATA;
        // The question may have just been answered.
        let question = question
            .filter(|question| handled.answer.is_none_or(|answer| answer.id != question.id));
        let (kind, len) = match question {
            Some(_) if kind == POLL => (QUESTION, QUESTION_LEN),
            _ => (ACK, ACK_LEN),
        };
        let mut reply = Frame::with_len(len);
        let payload = reply.payload_mut();
        payload[0] = kind;
        payload[1] = id;
        payload[2..DATA_HEADER].copy_from_slice(&counter.to_le_bytes());
        payload[DATA_HEADER..ACK_HEADER].copy_from_slice(&peer.sent.to_le_bytes());
        payload[ACK_HEADER..][..Status::LEN].copy_from_slice(&status.to_bytes());
        let content = &mut payload[ACK_HEADER + Status::LEN..];
        match question {
            Some(question) if kind == QUESTION => {
                content[..Message::LEN].copy_from_slice(&question.to_bytes());
            }
            _ => content[0] = u8::from(question.is_some()),
        }
        peer.session.seal(&self.aes, peer.sent, payload, ACK_HEADER);
        handled.reply = Some(reply);
        Some(handled)
    }

    /// A nonce that was never used before and can't be predicted.
    fn new_nonce(&mut self) -> [u8; NONCE_LEN] {
        loop {
            self.nonces += 1;
            let mut block = [0; 16];
            block[..8].copy_from_slice(&self.nonces.to_le_bytes());
            self.aes.encrypt(&self.seed, &mut block);
            let [nonce @ .., _, _, _, _, _, _, _, _] = block;
            // The first byte is the ID of the session.
            if self
                .active
                .as_ref()
                .is_none_or(|peer| peer.session.id != nonce[0])
            {
                return nonce;
            }
        }
    }
}
