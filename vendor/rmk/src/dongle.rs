//! Connection to the host over a radio link to a dongle.
//!
//! RMK doesn't implement the link. The firmware has to run a task which takes the
//! commands from [`DONGLE_CHANNEL`]. The lock LEDs of the host can be passed back
//! over [`LED_SIGNAL`](crate::channel::LED_SIGNAL).

#[cfg(feature = "vial")]
pub mod vial;

use embassy_sync::channel::Channel;

use crate::RawMutex;
use crate::channel::KEYBOARD_REPORT_CHANNEL;
use crate::hid::{HidError, HidWriterTrait, Report, RunnableHidWriter};

pub enum DongleCommand {
    /// Deliver the report to the host.
    Report(Report),
    /// Another connection was selected. Release everything that is still pressed.
    Stop,
}

/// Commands for the task that runs the radio link. The keyboard stops when the
/// channel is full, so they have to be processed even if the dongle is out of range.
pub static DONGLE_CHANNEL: Channel<RawMutex, DongleCommand, 4> = Channel::new();

pub(crate) struct DongleWriter {}

impl HidWriterTrait for DongleWriter {
    type ReportType = Report;

    async fn write_report(&mut self, report: Self::ReportType) -> Result<usize, HidError> {
        DONGLE_CHANNEL.send(DongleCommand::Report(report)).await;
        Ok(0)
    }
}

impl RunnableHidWriter for DongleWriter {
    async fn get_report(&mut self) -> Self::ReportType {
        KEYBOARD_REPORT_CHANNEL.receive().await
    }
}
