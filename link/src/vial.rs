//! Messages of Vial, the program that changes the keymap.
//!
//! Vial sends a question and waits for the answer for 500 ms. If there is none, it repeats the
//! question after another 500 ms. It never checks that an answer belongs to its question. An
//! answer that comes twice or too late would make it take every following answer for the wrong
//! one, show a wrong keymap and maybe even save it. So [`Questions`] makes sure that Vial gets
//! each answer once and only while it waits for it.
//!
//! The dongle can't start talking to the keyboard. The keyboard has to come for the questions
//! and [`Polling`] decides when.

use crate::keyboard::read_u32;

/// A question or its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message {
    /// An answer has the same number as its question.
    pub id: u32,
    pub data: [u8; 32],
}

impl Message {
    pub(crate) const LEN: usize = 36;

    pub(crate) fn to_bytes(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        bytes[..4].copy_from_slice(&self.id.to_le_bytes());
        bytes[4..].copy_from_slice(&self.data);
        bytes
    }

    /// Panics if there are less than [`Self::LEN`] bytes.
    pub(crate) fn from_bytes(bytes: &[u8]) -> Self {
        let mut data = [0; 32];
        data.copy_from_slice(&bytes[4..Self::LEN]);
        Self {
            id: read_u32(bytes),
            data,
        }
    }
}

/// How long Vial surely waits for an answer.
const PATIENCE_US: u64 = 400_000;

/// Vial repeats its question every second. If it doesn't, it has given up.
const LIFETIME_US: u64 = 1_500_000;

/// The last question of Vial. The dongle keeps it until the keyboard answers.
pub struct Questions {
    last: Message,
    /// When Vial asked it the last time.
    asked_us: u64,
    state: State,
}

enum State {
    Waiting,
    /// The answer came when Vial wasn't waiting for it any more. Vial gets it as soon as it
    /// repeats the question.
    Late([u8; 32]),
    Answered,
}

impl Questions {
    /// The numbers of the questions should start with a random one. Otherwise the keyboard could
    /// confuse them with questions from before a restart or from another dongle.
    pub const fn new(first_id: u32) -> Self {
        Self {
            last: Message {
                id: first_id,
                data: [0; 32],
            },
            asked_us: 0,
            state: State::Answered,
        }
    }

    /// Vial asks. Returns the answer if it is already here.
    pub fn ask(&mut self, data: [u8; 32], now_us: u64) -> Option<[u8; 32]> {
        let is_repeated = data == self.last.data && !self.is_abandoned(now_us);
        self.asked_us = now_us;
        match self.state {
            State::Waiting if is_repeated => None,
            State::Late(answer) if is_repeated => {
                self.state = State::Answered;
                Some(answer)
            }
            _ => {
                // High bit is reserved for internal matrix configuration messages.
                let id = self.last.id.wrapping_add(1) & 0x7fff_ffff;
                self.last = Message { id, data };
                self.state = State::Waiting;
                None
            }
        }
    }

    /// The question that the keyboard should answer.
    pub fn waiting(&self, now_us: u64) -> Option<Message> {
        (matches!(self.state, State::Waiting) && !self.is_abandoned(now_us)).then_some(self.last)
    }

    /// The keyboard answers. Returns the answer if Vial is just waiting for it.
    pub fn answer(&mut self, answer: &Message, now_us: u64) -> Option<[u8; 32]> {
        if answer.id != self.last.id || !matches!(self.state, State::Waiting) {
            return None;
        }
        if now_us.saturating_sub(self.asked_us) < PATIENCE_US {
            self.state = State::Answered;
            Some(answer.data)
        } else {
            self.state = State::Late(answer.data);
            None
        }
    }

    fn is_abandoned(&self, now_us: u64) -> bool {
        now_us.saturating_sub(self.asked_us) >= LIFETIME_US
    }
}

/// More questions usually follow within this time.
const BUSY_US: u64 = 2_000_000;
/// Vial needs a moment before it asks the next one.
const BUSY_PAUSE_US: u64 = 3_000;

/// How long to come for questions after the last one. Later on, the keyboard only learns about
/// a question when it delivers a report.
const IDLE_US: u64 = 600_000_000;
/// Vial still gets the answer in time, but this takes hardly any power.
const IDLE_PAUSE_US: u64 = 200_000;

/// Decides when the keyboard talks to the dongle about questions.
#[derive(Default)]
pub(crate) struct Polling {
    /// An answer that the dongle hasn't got yet.
    pub answer: Option<Message>,
    /// The last time when the dongle had a question.
    pub asked_us: Option<u64>,
    /// The last time when the keyboard came for a question.
    pub polled_us: u64,
}

impl Polling {
    /// When to come the next time, unless Vial seems to be closed.
    pub fn next_us(&self) -> Option<u64> {
        let silence_us = self.polled_us.saturating_sub(self.asked_us?);
        let pause_us = if self.answer.is_some() {
            0
        } else if silence_us < BUSY_US {
            BUSY_PAUSE_US
        } else if silence_us < IDLE_US {
            IDLE_PAUSE_US
        } else {
            return None;
        };
        Some(self.polled_us + pause_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000_000;

    fn answer_to(question: Message) -> Message {
        Message {
            data: question.data.map(|byte| byte + 1),
            ..question
        }
    }

    #[test]
    fn vial_gets_every_answer_once() {
        let mut questions = Questions::new(0);
        assert_eq!(questions.waiting(0), None);

        assert_eq!(questions.ask([1; 32], SECOND), None);
        let question = questions.waiting(SECOND).unwrap();
        let answer = answer_to(question);
        assert_eq!(question.data, [1; 32]);
        assert_eq!(questions.answer(&answer, SECOND + 1), Some([2; 32]));
        assert_eq!(questions.answer(&answer, SECOND + 2), None);
        assert_eq!(questions.waiting(SECOND + 2), None);

        // The same question can come again.
        assert_eq!(questions.ask([1; 32], SECOND + 3), None);
        assert_eq!(questions.answer(&answer, SECOND + 4), None);
        assert_ne!(questions.waiting(SECOND + 4).unwrap().id, question.id);
    }

    #[test]
    fn late_answers_wait_until_vial_repeats_the_question() {
        let mut questions = Questions::new(0);
        questions.ask([1; 32], 0);
        questions.ask([1; 32], SECOND);
        let answer = answer_to(questions.waiting(SECOND).unwrap());
        assert_eq!(questions.answer(&answer, SECOND + PATIENCE_US), None);
        assert_eq!(questions.waiting(SECOND + PATIENCE_US), None);
        assert_eq!(questions.ask([1; 32], 2 * SECOND), Some([2; 32]));

        // It isn't interested in this one any more.
        questions.ask([3; 32], 3 * SECOND);
        let answer = answer_to(questions.waiting(3 * SECOND).unwrap());
        assert_eq!(questions.answer(&answer, 3 * SECOND + PATIENCE_US), None);
        assert_eq!(questions.ask([5; 32], 4 * SECOND), None);
        assert_eq!(questions.waiting(4 * SECOND).unwrap().data, [5; 32]);
    }

    #[test]
    fn questions_expire() {
        let mut questions = Questions::new(0);
        questions.ask([1; 32], 0);
        questions.ask([1; 32], SECOND);
        let question = questions.waiting(SECOND + LIFETIME_US - 1).unwrap();
        assert_eq!(questions.waiting(SECOND + LIFETIME_US), None);

        // The keymap may have changed since then.
        questions.answer(&answer_to(question), SECOND + LIFETIME_US);
        assert_eq!(questions.ask([1; 32], 60 * SECOND), None);
        assert_ne!(questions.waiting(60 * SECOND).unwrap().id, question.id);
    }
}
