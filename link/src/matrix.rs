//! Matrix state and configuration transfer inside authenticated link frames.
use crate::{vial::Message, Kind, Report};

pub const REQUEST_CONFIG: u8 = 0x80;
pub const INTERNAL: u32 = 1 << 31;
pub const CONTROL: u32 = 1 << 30;
const END: u32 = 1 << 29;
pub const CAPACITY: usize = 8192;

pub fn starts_snapshot(message: &Message) -> bool {
    message.id & INTERNAL != 0 && (1..=32).contains(&(message.id & !(INTERNAL | END)))
}

/// A full bitmap on every transition and held-key repeat repairs missed releases.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Matrix(u32);
impl Matrix {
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
    pub fn read(report: Report) -> Option<Self> {
        let bits = u32::from_le_bytes(report.data[..4].try_into().ok()?);
        (report.kind == Kind::Keyboard && bits < (1 << 20) && report.data[4..] == [0; 4])
            .then_some(Self(bits))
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
