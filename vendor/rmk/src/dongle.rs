//! Connection to the host over a radio link to a dongle.
//!
//! RMK doesn't implement the link. The firmware has to run a task which takes the
//! commands from [`DONGLE_CHANNEL`]. The lock LEDs of the host can be passed back
//! over [`LED_SIGNAL`](crate::channel::LED_SIGNAL).

#[cfg(feature = "vial")]
pub mod vial;

pub mod power;
pub mod wake;

use embassy_sync::channel::Channel;

use crate::RawMutex;
use crate::channel::KEYBOARD_REPORT_CHANNEL;
use crate::hid::{HidError, HidWriterTrait, Report, RunnableHidWriter};
use crate::{event::KeyboardEvent, keymap::KeyMap, mirror};
use core::{
    cell::RefCell,
    sync::atomic::{AtomicBool, Ordering},
};
use embassy_sync::signal::Signal;

pub static DIRECT: AtomicBool = AtomicBool::new(false);
pub static READY: Signal<RawMutex, bool> = Signal::new();
pub static MODE: Signal<RawMutex, bool> = Signal::new();
pub static SNAPSHOT: Signal<RawMutex, Snapshot> = Signal::new();

pub struct Snapshot {
    pub bytes: [u8; mirror::CAPACITY],
    pub len: usize,
}

pub fn direct(enabled: bool) {
    if DIRECT.swap(enabled, Ordering::AcqRel) != enabled {
        MODE.signal(enabled);
        #[cfg(feature = "split")]
        if enabled || !power::selected() {
            crate::split::ble::central::update_activity_time();
        }
    }
    wake::route_ready();
}

pub(crate) async fn configuration<'a, const R: usize, const C: usize, const L: usize, const E: usize>(
    keymap: &'a RefCell<KeyMap<'a, R, C, L, E>>,
) {
    use crate::{ble::profile::BleProfileAction, channel::BLE_PROFILE_CHANNEL};
    use embassy_futures::select::{Either3, select3};
    loop {
        let mut snapshot = Snapshot {
            bytes: [0; mirror::CAPACITY],
            len: 0,
        };
        if let Ok(len) = keymap.borrow().snapshot(&mut snapshot.bytes) {
            snapshot.len = len;
            SNAPSHOT.signal(snapshot);
        } else {
            error!("Cannot encode keyboard configuration");
            direct(false);
        }
        loop {
            match select3(mirror::CHANGED.wait(), mirror::CONTROL.wait(), READY.wait()).await {
                Either3::Third(online) => {
                    // Finish the local layer chord that selected the dongle before
                    // redirecting subsequent key events to a fresh keyboard engine.
                    #[cfg(feature = "vial_lock")]
                    while online
                        && !DIRECT.load(Ordering::Acquire)
                        && !READY.signaled()
                        && (0..R).any(|r| (0..C).any(|c| keymap.borrow().matrix_state.read(r as u8, c as u8)))
                    {
                        embassy_time::Timer::after_millis(10).await;
                    }
                    if !READY.signaled() {
                        direct(online);
                    }
                }
                Either3::First(()) => {
                    // Coalesce consecutive pages written by Vial.
                    embassy_time::Timer::after_millis(80).await;
                    mirror::CHANGED.reset();
                    break;
                }
                Either3::Second(id) if id & 0x80 != 0 => {
                    if ((id & 127) as usize) < L {
                        keymap.borrow_mut().set_default_layer(id & 127);
                        break;
                    }
                }
                Either3::Second(id) => {
                    let profiles = crate::NUM_BLE_PROFILE as u8;
                    let action = match id {
                        n if n < profiles => BleProfileAction::SwitchProfile(n),
                        n if n == profiles => BleProfileAction::NextProfile,
                        n if n == profiles + 1 => BleProfileAction::PreviousProfile,
                        n if n == profiles + 2 => BleProfileAction::ClearProfile,
                        n if n == profiles + 3 => BleProfileAction::ToggleConnection,
                        _ => continue,
                    };
                    BLE_PROFILE_CHANNEL.send(action).await;
                }
            }
        }
    }
}

pub enum DongleCommand {
    /// Ask the active receiver for its routing address while both halves are online.
    LearnReceiver,
    /// Resume the previous receiver while BLE is reconnecting.
    Resume([u8; 6]),
    Key(KeyboardEvent),
    Sleep(bool),
    Battery(u16),
    Probe,
    /// Another connection was selected. Release everything that is still pressed.
    Stop,
}

/// Commands for the task that runs the radio link. The keyboard stops when the
/// channel is full, so they have to be processed even if the dongle is out of range.
pub static DONGLE_CHANNEL: Channel<RawMutex, DongleCommand, 4> = Channel::new();

pub(crate) struct DongleWriter {}

impl HidWriterTrait for DongleWriter {
    type ReportType = Report;

    async fn write_report(&mut self, _report: Self::ReportType) -> Result<usize, HidError> {
        // While offline local RMK still handles profile keys. Retry discovery
        // on input rather than continuously scanning for an absent dongle.
        if !DIRECT.load(Ordering::Acquire) {
            let _ = DONGLE_CHANNEL.try_send(DongleCommand::Probe);
        }
        Ok(0)
    }
}

impl RunnableHidWriter for DongleWriter {
    async fn get_report(&mut self) -> Self::ReportType {
        KEYBOARD_REPORT_CHANNEL.receive().await
    }
}
