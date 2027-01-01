//! Frame format.

use crate::crypto::{NONCE_LEN, TAG_LEN};
use crate::hop::Position;
use crate::vial::Message;
use crate::Report;

pub const MAX_PAYLOAD: usize = QUESTION_LEN;

pub(crate) const HELLO: u8 = 1;
pub(crate) const WELCOME: u8 = 2;
pub(crate) const DATA: u8 = 3;
pub(crate) const ACK: u8 = 4;
pub(crate) const POLL: u8 = 5;
pub(crate) const QUESTION: u8 = 6;
pub(crate) const ANSWER: u8 = 7;

/// type, nonce
pub(crate) const GREETING_HEADER: usize = 1 + NONCE_LEN;
/// type, session, counter
pub(crate) const DATA_HEADER: usize = 1 + 1 + 4;
/// type, session, counter of the acknowledged frame, counter of this frame
pub(crate) const ACK_HEADER: usize = 1 + 1 + 4 + 4;

pub(crate) const HELLO_LEN: usize = GREETING_HEADER + TAG_LEN;
pub(crate) const WELCOME_LEN: usize = GREETING_HEADER + Status::LEN + TAG_LEN;
pub(crate) const DATA_LEN: usize = DATA_HEADER + Report::LEN + Battery::LEN + TAG_LEN;
pub(crate) const POLL_LEN: usize = DATA_HEADER + TAG_LEN;
pub(crate) const ANSWER_LEN: usize = DATA_HEADER + Message::LEN + TAG_LEN;
pub(crate) const ACK_LEN: usize = ACK_HEADER + Status::LEN + 1 + TAG_LEN;
pub(crate) const QUESTION_LEN: usize = ACK_HEADER + Status::LEN + Message::LEN + TAG_LEN;

/// A frame in the layout used by the RADIO: the length followed by the payload.
#[derive(Clone, Copy, Debug)]
pub struct Frame([u8; 1 + MAX_PAYLOAD]);

impl Frame {
    // A standalone right half addresses its greeting to the last receiver.
    // This is only a routing hint. The normal authenticated handshake follows.
    pub(crate) fn target_hello(&mut self, receiver: [u8; 6]) {
        debug_assert_eq!(self.payload().len(), HELLO_LEN);
        self.0[0] += 6;
        self.payload_mut()[HELLO_LEN..].copy_from_slice(&receiver);
    }

    pub(crate) fn take_target(&mut self) -> Option<[u8; 6]> {
        let payload = self.payload();
        if payload.len() != HELLO_LEN + 6 || payload[0] != HELLO {
            return None;
        }
        let mut target = [0; 6];
        target.copy_from_slice(&payload[HELLO_LEN..]);
        self.0[0] = HELLO_LEN as u8;
        Some(target)
    }

    /// Routing hint only. The selected receiver still authenticates with its own key.
    pub fn take_right(&mut self) -> bool {
        let right = self.0[1] & 0x80 != 0;
        self.0[1] &= 0x7f;
        right
    }

    pub(crate) fn mark_right(&mut self) {
        self.0[1] |= 0x80;
    }

    pub const EMPTY: Self = Self([0; 1 + MAX_PAYLOAD]);

    pub(crate) fn with_len(len: usize) -> Self {
        let mut frame = Self::EMPTY;
        frame.0[0] = len as u8;
        frame
    }

    /// Empty if the length is out of range, it may come from a stranger.
    pub fn payload(&self) -> &[u8] {
        let [len, payload @ ..] = &self.0;
        payload.get(..usize::from(*len)).unwrap_or(&[])
    }

    pub(crate) fn payload_mut(&mut self) -> &mut [u8] {
        let [len, payload @ ..] = &mut self.0;
        payload.get_mut(..usize::from(*len)).unwrap_or(&mut [])
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

/// Time on air: preamble, address, length, payload and CRC at 2 Mbit/s.
pub const fn airtime_us(payload_len: usize) -> u32 {
    (1 + 5 + 1 + payload_len as u32 + 3) * 4
}

/// Battery percentages with bit 7 set while charging (0xff means unknown). The keyboard sends them
/// to the dongle with every report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Battery {
    pub left: Option<u8>,
    pub right: Option<u8>,
}

impl Battery {
    pub const LEN: usize = 2;
    const UNKNOWN: u8 = u8::MAX;

    pub fn to_bytes(self) -> [u8; Self::LEN] {
        [self.left, self.right].map(|level| level.unwrap_or(Self::UNKNOWN))
    }

    pub(crate) fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        let [left, right] = bytes.map(|level| (level != Self::UNKNOWN).then_some(level));
        Self { left, right }
    }
}

/// What the dongle tells the keyboard in every reply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Lock LEDs of the computer in the format of the HID LED report.
    pub leds: u8,
    /// Where the dongle was at the end of the frame it replies to.
    pub position: Position,
}

impl Status {
    pub(crate) const LEN: usize = 4;

    pub(crate) fn to_bytes(self) -> [u8; Self::LEN] {
        let [low, high] = self.position.phase_us.to_le_bytes();
        [self.leds, self.position.channel, low, high]
    }

    pub(crate) fn from_bytes([leds, channel, low, high]: [u8; Self::LEN]) -> Self {
        Self {
            leds,
            position: Position {
                channel,
                phase_us: u16::from_le_bytes([low, high]),
            },
        }
    }
}
