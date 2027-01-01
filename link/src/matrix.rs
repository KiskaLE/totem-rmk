//! Matrix state and configuration transfer inside authenticated link frames.
use crate::{
    dongle::Handled,
    frame::{Frame, Status},
    vial::Message,
    Aes128, Dongle, Kind, Report,
};

pub const REQUEST_CONFIG: u8 = 0x80;
/// Receiver status bit outside the five HID lock LEDs.
pub const HOST_SUSPENDED: u8 = 0x40;
pub const INTERNAL: u32 = 1 << 31;
pub const CONTROL: u32 = 1 << 30;
const END: u32 = 1 << 29;
pub const CAPACITY: usize = 8192;

pub const SLEEP_INTERVAL_SECS: u64 = 15;
const SLEEP: u8 = 0x80;
const PARK: u8 = 0x40;
pub const RECEIVER_ID: u32 = INTERNAL | 0x10000;

/// Only an authenticated idle report permits long gaps between heartbeats.
#[derive(Default)]
pub struct LeftContact {
    last: Option<u64>,
    sleeping: bool,
    parked: bool,
    standalone: bool,
    pending_standalone: bool,
}

impl LeftContact {
    /// A receiver with a live keymap may serve the right after an explicit
    /// left-side shutdown. Never answer an untargeted greeting while parked.
    pub fn handle_right(
        &mut self,
        link: &mut Dongle<impl Aes128>,
        frame: &mut Frame,
        status: Status,
        room: bool,
        now_us: u64,
        receiver: [u8; 6],
    ) -> Handled {
        use crate::frame::{HELLO, POLL};
        let target = frame.take_target();
        let recent = self.recent(now_us);
        let greeting = frame.payload().first() == Some(&HELLO);
        if target.is_some_and(|id| id != receiver)
            || (!recent
                && (!self.parked
                    || status.leds & REQUEST_CONFIG != 0
                    || (greeting && target.is_none())
                    || (!greeting
                        && !self.standalone
                        && !(self.pending_standalone && frame.payload().first() == Some(&POLL)))))
        {
            return Handled::default();
        }
        let question = (frame.payload().first() == Some(&POLL)).then(|| {
            let mut data = [0; 32];
            data[..6].copy_from_slice(&receiver);
            Message {
                id: RECEIVER_ID,
                data,
            }
        });
        let handled = link.handle(frame, status, room, question);
        if greeting && handled.reply.is_some() {
            self.pending_standalone = target.is_some();
        }
        if handled.started {
            self.standalone = self.pending_standalone;
            self.pending_standalone = false;
        }
        handled
    }

    pub fn recent(&self, now_us: u64) -> bool {
        let timeout = if self.sleeping {
            SLEEP_INTERVAL_SECS + 3
        } else {
            3
        };
        self.last
            .is_some_and(|last| now_us.saturating_sub(last) <= timeout * 1_000_000)
    }

    /// Return whether the input engine needs a cold start. Announce it in
    /// this reply, before the sender decides whether to send another frame.
    pub fn handle(
        &mut self,
        link: &mut Dongle<impl Aes128>,
        frame: &Frame,
        mut status: Status,
        room: bool,
        question: Option<Message>,
        now_us: u64,
    ) -> (Handled, bool) {
        // A planned wake reuses the installed keymap until the new snapshot
        // arrives. Resetting here would release held right-hand modifiers.
        let cold = !self.recent(now_us) && !self.parked;
        if cold {
            if !room {
                return (Handled::default(), false);
            }
            status.leds |= REQUEST_CONFIG;
        }
        let handled = link.handle(frame, status, room, if cold { None } else { question });
        let reset = cold && handled.authenticated;
        if handled.authenticated {
            self.last = Some(now_us);
            if handled.started || handled.answer.is_some() {
                self.parked = false;
            }
            if cold {
                self.sleeping = false;
            }
            if let Some(packet) = handled.received {
                self.sleeping = packet.report.data[2] & SLEEP != 0
                    && Matrix::read(packet.report) == Some(Matrix::default());
                self.parked = self.sleeping && packet.report.data[2] & PARK != 0;
            }
        }
        (handled, reset)
    }
}

pub fn starts_snapshot(message: &Message) -> bool {
    message.id & INTERNAL != 0 && (1..=32).contains(&(message.id & !(INTERNAL | END)))
}

/// A full bitmap on every transition and held-key repeat repairs missed releases.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Matrix(u32);
impl Matrix {
    pub fn park() -> Report {
        let mut report = Self::default().report();
        report.data[2] = SLEEP | PARK;
        report
    }

    pub fn set(&mut self, row: u8, col: u8, pressed: bool) {
        if row >= 4 || col >= 5 {
            return;
        }
        let bit = 1 << (row * 5 + col);
        if pressed {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
    pub fn report(self) -> Report {
        let mut data = [0; 8];
        data[..4].copy_from_slice(&self.0.to_le_bytes());
        Report {
            kind: Kind::Keyboard,
            data,
        }
    }
    /// Use the spare bytes of the matrix instead of lengthening every radio
    /// packet. Each side has 12 bits for mV above 1 V and 8 for sample age.
    pub fn telemetry(self, sleeping: bool, readings: [(u16, u16); 2]) -> Report {
        let mut report = self.report();
        if sleeping && self == Self::default() {
            report.data[2] |= SLEEP;
        }
        for (i, (mv, age)) in readings.into_iter().enumerate() {
            if (1001..=5095).contains(&mv) && age < 255 {
                let value = mv - 1000;
                report.data[3] |= ((value >> 8) as u8) << (4 * i);
                report.data[4 + i] = value as u8;
                report.data[6 + i] = age as u8;
            }
        }
        report
    }

    pub fn readings(report: Report) -> [(u16, u16); 2] {
        let d = report.data;
        [0, 1].map(|i| {
            let value = u16::from_le_bytes([d[4 + i], (d[3] >> (4 * i)) & 15]);
            if value == 0 {
                (0, 0)
            } else {
                (value + 1000, d[6 + i] as u16)
            }
        })
    }

    pub fn read(report: Report) -> Option<Self> {
        let [a, b, c, ..] = report.data;
        let bits = u32::from_le_bytes([a, b, c & !(SLEEP | PARK), 0]);
        (report.kind == Kind::Keyboard && bits < (1 << 20)).then_some(Self(bits))
    }
    pub fn changes(
        &mut self,
        next: Self,
        right: bool,
    ) -> impl Iterator<Item = (u8, u8, bool)> + use<> {
        let diff = self.0 ^ next.0;
        *self = next;
        (0..20u8)
            .filter(move |i| diff & (1 << i) != 0)
            .map(move |i| {
                (
                    i / 5,
                    i % 5 + if right { 5 } else { 0 },
                    next.0 & (1 << i) != 0,
                )
            })
    }
}

pub fn chunks(bytes: &[u8]) -> impl Iterator<Item = Message> + '_ {
    bytes.chunks(32).enumerate().map(move |(i, part)| {
        let mut data = [0; 32];
        data[..part.len()].copy_from_slice(part);
        let end = i * 32 + part.len();
        let id = INTERNAL | end as u32 | if end == bytes.len() { END } else { 0 };
        Message { id, data }
    })
}

pub struct Staging {
    bytes: [u8; CAPACITY],
    used: usize,
}
impl Staging {
    pub const fn new() -> Self {
        Self {
            bytes: [0; CAPACITY],
            used: 0,
        }
    }
    pub fn push(&mut self, chunk: Message) -> Option<&[u8]> {
        let end = (chunk.id & !(INTERNAL | END)) as usize;
        if chunk.id & INTERNAL == 0 || end == 0 || end > CAPACITY {
            self.used = 0;
            return None;
        }
        let start = (end - 1) / 32 * 32;
        // A lost ACK followed by a new session can redeliver the last
        // chunk with a fresh transport counter.
        if end == self.used && self.bytes[start..end] == chunk.data[..end - start] {
            return None;
        }
        if start == 0 {
            self.used = 0;
        }
        if start != self.used {
            self.used = 0;
            return None;
        }
        self.bytes[start..end].copy_from_slice(&chunk.data[..end - start]);
        self.used = end;
        if chunk.id & END == 0 {
            return None;
        }
        self.used = 0;
        Some(&self.bytes[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn telemetry_preserves_keys_and_drops_stale_readings() {
        let mut held = Matrix::default();
        held.set(3, 4, true);
        let readings = [(4187, 0), (3632, 254)];
        let report = held.telemetry(true, readings);
        assert_eq!(report.data[2] & SLEEP, 0);
        assert_eq!(Matrix::read(report), Some(held));
        assert_eq!(Matrix::readings(report), readings);
        let idle = Matrix::default().telemetry(true, [(3800, 255), (0, 0)]);
        assert_eq!(Matrix::readings(idle), [(0, 0); 2]);
        assert_eq!(Matrix::read(idle), Some(Matrix::default()));
    }
    #[test]
    fn both_sides_and_release() {
        let mut left = Matrix::default();
        let mut right = Matrix::default();
        let mut next = Matrix::default();
        next.set(3, 4, true);
        assert_eq!(Matrix::read(next.report()), Some(next));
        assert_eq!(left.changes(next, false).next(), Some((3, 4, true)));
        assert_eq!(right.changes(next, true).next(), Some((3, 9, true)));
        assert_eq!(right.changes(next, true).next(), None);
        assert_eq!(
            left.changes(Matrix::default(), false).next(),
            Some((3, 4, false))
        );
        assert_eq!(right, next);
    }
    #[test]
    fn duplicate_chunk_after_reconnect_keeps_progress() {
        let mut stage = Staging::new();
        let data = [0x25; 95];
        let mut parts = chunks(&data);
        assert!(stage.push(parts.next().unwrap()).is_none());
        let second = parts.next().unwrap();
        assert!(stage.push(second).is_none());
        assert!(stage.push(second).is_none());
        assert_eq!(stage.push(parts.next().unwrap()), Some(data.as_slice()));
    }

    #[test]
    fn incomplete_snapshot_is_never_installed() {
        let mut stage = Staging::new();
        let data = [42; 97];
        let mut tx = chunks(&data);
        assert!(stage.push(tx.next().unwrap()).is_none());
        assert!(stage.push(tx.nth(1).unwrap()).is_none());
        assert!(stage.push(tx.next().unwrap()).is_none());
        for len in [1, 32, 33, 96, 97] {
            for part in chunks(&data[..len]) {
                let ready = stage.push(part);
                if part.id & END != 0 {
                    assert_eq!(ready, Some(&data[..len]));
                } else {
                    assert!(ready.is_none());
                }
            }
        }
    }
}
