//! Connects Vial with the keyboard over the dongle.
//!
//! The task that runs the radio link passes the questions of Vial to [`QUESTION`]. RMK puts the
//! answers into [`ANSWER`].

use embassy_sync::signal::Signal;

use crate::RawMutex;
use crate::descriptor::ViaReport;
use crate::hid::{HidError, HidReaderTrait, HidWriterTrait};

pub struct Message {
    /// An answer has the same ID as its question.
    pub id: u32,
    pub data: [u8; 32],
}

/// The last question of Vial. It may be put here repeatedly, it is answered only once.
pub static QUESTION: Signal<RawMutex, Message> = Signal::new();

/// The answer to the last question.
pub static ANSWER: Signal<RawMutex, Message> = Signal::new();

/// Never fails. The Vial service would stop for a while after an error.
pub(crate) struct DongleVialReaderWriter {
    /// ID of the last question.
    id: Option<u32>,
}

impl DongleVialReaderWriter {
    pub(crate) fn new() -> Self {
        // They are left over from the last time when the dongle was selected.
        QUESTION.reset();
        ANSWER.reset();
        Self { id: None }
    }
}

impl HidReaderTrait for DongleVialReaderWriter {
    type ReportType = ViaReport;

    async fn read_report(&mut self) -> Result<Self::ReportType, HidError> {
        loop {
            let question = QUESTION.wait().await;
            if self.id != Some(question.id) {
                self.id = Some(question.id);
                return Ok(ViaReport {
                    input_data: [0; 32],
                    output_data: question.data,
                });
            }
        }
    }
}

impl HidWriterTrait for DongleVialReaderWriter {
    type ReportType = ViaReport;

    async fn write_report(&mut self, report: Self::ReportType) -> Result<usize, HidError> {
        let data = report.input_data;
        if let Some(id) = self.id {
            ANSWER.signal(Message { id, data });
        }
        Ok(data.len())
    }
}

#[cfg(test)]
mod tests {
    use embassy_futures::{block_on, poll_once};

    use super::*;

    #[test]
    fn answers_a_question_once() {
        let mut vial = DongleVialReaderWriter::new();
        QUESTION.signal(Message { id: 7, data: [1; 32] });
        let mut report = block_on(vial.read_report()).unwrap();
        assert_eq!(report.output_data, [1; 32]);
        report.input_data = [2; 32];
        block_on(vial.write_report(report)).unwrap();
        let answer = ANSWER.try_take().unwrap();
        assert_eq!((answer.id, answer.data), (7, [2; 32]));

        QUESTION.signal(Message { id: 7, data: [1; 32] });
        assert!(poll_once(vial.read_report()).is_pending());
        QUESTION.signal(Message { id: 8, data: [1; 32] });
        assert!(poll_once(vial.read_report()).is_ready());
    }
}
