//! What the keyboard does with the radio once it gets it.
//!
//! The radio belongs to Bluetooth most of the time and the link only gets it for
//! short slots. [`Exchange`] decides what to do during one slot: it repeats the
//! request on the channels picked by [`Sweep`] until there is a reply.
//! All times passed to and from it count from the start of the slot.

use crate::frame::{
    airtime_us, Frame, ACK, ACK_LEN, ANSWER, DATA_HEADER, HELLO, POLL, QUESTION, QUESTION_LEN,
    WELCOME, WELCOME_LEN,
};
use crate::hop::Sweep;

/// The slot to ask for. Fits two attempts to deliver a report. It is kept short
/// because short slots are easier to place between Bluetooth events. If it isn't
/// enough, it gets extended as long as Bluetooth doesn't need the radio.
pub const SLOT_US: u32 = 1_400;

/// Kept free at the end of the slot, enough to extend it or to clean up.
const GUARD_US: u32 = 130;

/// An extension has to be requested this long before the slot ends.
const EXTENSION_MARGIN_US: u32 = 100;
const MIN_EXTENSION_US: u32 = 200;

/// Enough to outlast the longest gap between Bluetooth events.
const MAX_ATTEMPTS: u8 = 12;

/// Ramp-up of the radio before sending and the reaction time of the software.
const SEND_OVERHEAD_US: u32 = 60;
/// The same for listening.
const LISTEN_OVERHEAD_US: u32 = 50;

/// From the end of our frame until the address of the reply has been received.
/// The dongle checks our frame and encrypts the reply in the meantime.
const ACK_WINDOW_US: u32 = 330;
/// Messages of Vial are longer, so it takes more time.
const MESSAGE_WINDOW_US: u32 = 450;
/// The dongle also has to set up a session.
const WELCOME_WINDOW_US: u32 = 600;

/// A frame to send and the reply to expect.
#[derive(Clone, Copy)]
pub struct Request {
    frame: Frame,
    window_us: u32,
    /// Length of the longest reply.
    reply_len: usize,
}

impl Request {
    pub(crate) fn mark_right(&mut self) {
        self.frame.mark_right();
    }

    pub(crate) fn new(frame: Frame) -> Self {
        let (window_us, reply_len) = match frame.payload().first() {
            Some(&HELLO) => (WELCOME_WINDOW_US, WELCOME_LEN),
            Some(&POLL) => (MESSAGE_WINDOW_US, QUESTION_LEN),
            Some(&ANSWER) => (MESSAGE_WINDOW_US, ACK_LEN),
            _ => (ACK_WINDOW_US, ACK_LEN),
        };
        Self {
            frame,
            window_us,
            reply_len,
        }
    }

    fn is_answered_by(&self, reply: &Frame) -> bool {
        let (request, reply) = (self.frame.payload(), reply.payload());
        match (request.first().map(|kind| kind & 0x7f), reply.first()) {
            (Some(HELLO), Some(&WELCOME)) => return reply.len() == WELCOME_LEN,
            (Some(POLL), Some(&QUESTION)) if reply.len() == QUESTION_LEN => {}
            (_, Some(&ACK)) if reply.len() == ACK_LEN => {}
            _ => return false,
        }
        // The session and the counter are the same as in our frame.
        reply.get(1..DATA_HEADER) == request.get(1..DATA_HEADER)
    }

    fn attempt_us(&self) -> u32 {
        SEND_OVERHEAD_US
            + airtime_us(self.frame.payload().len())
            + self.window_us
            + airtime_us(self.reply_len)
    }
}

/// What to do with the radio next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send the request on this channel, then call [`Exchange::sent`].
    Send { channel: u8 },
    /// Listen on the same channel, then call [`Exchange::received`] or [`Exchange::timeout`].
    Listen { until_us: u32 },
    /// Like `Listen`, but leave the radio as it is.
    KeepListening { until_us: u32 },
    /// Ask for a longer slot, then call [`Exchange::extended`].
    Extend { by_us: u32 },
    /// Give the radio back.
    Finish,
}

/// One request and its reply.
pub struct Exchange {
    request: Request,
    sweep: Sweep,
    reply: Frame,
    answered: bool,
    /// A reply is on air.
    incoming: bool,
    attempts: u8,
    started_us: u64,
    end_us: u32,
    sent_us: u32,
}

impl Exchange {
    pub fn new(request: Request, sweep: Sweep) -> Self {
        Self {
            request,
            sweep,
            reply: Frame::EMPTY,
            answered: false,
            incoming: false,
            attempts: 0,
            started_us: 0,
            end_us: 0,
            sent_us: 0,
        }
    }

    /// The slot has started.
    pub fn start(&mut self, now_us: u64) -> Step {
        self.started_us = now_us;
        self.end_us = SLOT_US;
        self.sweep.start_slot(now_us);
        self.next_attempt(0)
    }

    /// The request has been sent.
    pub fn sent(&mut self, at_us: u32) -> Step {
        self.sent_us = at_us;
        self.incoming = false;
        Step::Listen {
            until_us: at_us + self.request.window_us,
        }
    }

    /// A frame has been received into [`Self::reply_mut`].
    pub fn received(&mut self, at_us: u32, valid: bool) -> Step {
        if valid && self.request.is_answered_by(&self.reply) {
            self.answered = true;
            return Step::Finish;
        }
        // The reply may still come. And if this was the reply, the dongle needs a moment
        // before it can hear us again.
        let until_us = self.sent_us + self.request.window_us;
        if at_us + LISTEN_OVERHEAD_US < until_us {
            return Step::Listen { until_us };
        }
        self.next_attempt(at_us)
    }

    /// The time to listen is over. `incoming` tells whether a frame is just being received.
    pub fn timeout(&mut self, at_us: u32, incoming: bool) -> Step {
        if incoming && !self.incoming {
            self.incoming = true;
            return Step::KeepListening {
                until_us: at_us + airtime_us(self.request.reply_len),
            };
        }
        self.next_attempt(at_us)
    }

    /// The slot has been extended or it can't be.
    pub fn extended(&mut self, at_us: u32, by_us: Option<u32>) -> Step {
        match by_us {
            Some(by_us) => {
                self.end_us += by_us;
                self.next_attempt(at_us)
            }
            None => Step::Finish,
        }
    }

    fn next_attempt(&mut self, now_us: u32) -> Step {
        if self.attempts == MAX_ATTEMPTS {
            return Step::Finish;
        }
        let end_us = now_us + self.request.attempt_us() + GUARD_US;
        if end_us > self.end_us {
            if now_us + EXTENSION_MARGIN_US > self.end_us {
                return Step::Finish;
            }
            return Step::Extend {
                by_us: (end_us - self.end_us).max(MIN_EXTENSION_US),
            };
        }
        self.attempts += 1;
        Step::Send {
            channel: self.sweep.next_channel(now_us),
        }
    }

    /// If the radio still isn't done by this time, something is wrong and it has to be stopped.
    pub fn cutoff_us(&self) -> u32 {
        self.end_us - GUARD_US / 2
    }

    pub fn request(&self) -> &Frame {
        &self.request.frame
    }

    /// Where to receive the reply.
    pub fn reply_mut(&mut self) -> &mut Frame {
        &mut self.reply
    }

    /// The reply and the time when the request it belongs to was sent.
    pub(crate) fn into_reply(self) -> (Option<(Frame, u64)>, Sweep) {
        let reply = self
            .answered
            .then_some((self.reply, self.started_us + u64::from(self.sent_us)));
        (reply, self.sweep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ANSWER_LEN, DATA, DATA_LEN, POLL_LEN};

    fn frame(kind: u8, len: usize, counter: u8) -> Frame {
        let mut frame = Frame::with_len(len);
        frame.payload_mut()[..3].copy_from_slice(&[kind, 7, counter]);
        frame
    }

    #[test]
    fn recognizes_the_reply() {
        for (kind, len) in [(DATA, DATA_LEN), (ANSWER, ANSWER_LEN), (POLL, POLL_LEN)] {
            let request = Request::new(frame(kind, len, 1));
            assert!(request.is_answered_by(&frame(ACK, ACK_LEN, 1)));
            assert!(!request.is_answered_by(&frame(ACK, ACK_LEN - 1, 1)));
            assert!(!request.is_answered_by(&frame(kind, len, 1)));
            // Only a poll asks for a question.
            assert_eq!(
                request.is_answered_by(&frame(QUESTION, QUESTION_LEN, 1)),
                kind == POLL
            );
            // These belong to an earlier frame.
            assert!(!request.is_answered_by(&frame(ACK, ACK_LEN, 0)));
            assert!(!request.is_answered_by(&frame(QUESTION, QUESTION_LEN, 0)));
        }
    }
}
