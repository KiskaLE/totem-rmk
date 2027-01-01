#[cfg(feature = "_ble")]
use bt_hci::{cmd::le::LeSetPhy, controller::ControllerCmdAsync};
use embassy_futures::select::select3;
#[cfg(not(feature = "_ble"))]
use embedded_io_async::{Read, Write};
#[cfg(all(feature = "_ble", feature = "storage"))]
use {super::ble::PeerAddress, crate::channel::FLASH_CHANNEL};
#[cfg(feature = "controller")]
use {
    crate::channel::{CONTROLLER_CHANNEL, send_controller_event},
    crate::event::ControllerEvent,
};
#[cfg(feature = "_ble")]
use {crate::storage::Storage, embedded_storage_async::nor_flash::NorFlash, trouble_host::prelude::*};

use super::SplitMessage;
use super::driver::{SplitReader, SplitWriter};
use crate::CONNECTION_STATE;
use crate::channel::{EVENT_CHANNEL, KEY_EVENT_CHANNEL};
#[cfg(not(feature = "_ble"))]
use crate::split::serial::SerialSplitDriver;
use crate::state::ConnectionState;

/// Run the split peripheral service.
///
/// # Arguments
///
/// * `id` - (optional) The id of the peripheral
/// * `stack` - (optional) The TrouBLE stack
/// * `serial` - (optional) serial port used to send peripheral split message. This argument is enabled only for serial split now
/// * `storage` - (optional) The storage to save the central address
pub async fn run_rmk_split_peripheral<
    'a,
    #[cfg(feature = "_ble")] C: Controller + ControllerCmdAsync<LeSetPhy>,
    #[cfg(not(feature = "_ble"))] S: Write + Read,
    #[cfg(feature = "_ble")] F: NorFlash,
    #[cfg(feature = "_ble")] const ROW: usize,
    #[cfg(feature = "_ble")] const COL: usize,
    #[cfg(feature = "_ble")] const NUM_LAYER: usize,
    #[cfg(feature = "_ble")] const NUM_ENCODER: usize,
>(
    #[cfg(feature = "_ble")] id: usize,
    #[cfg(feature = "_ble")] stack: &'a Stack<'a, C, DefaultPacketPool>,
    #[cfg(feature = "_ble")] storage: &mut Storage<F, ROW, COL, NUM_LAYER, NUM_ENCODER>,
    #[cfg(not(feature = "_ble"))] serial: S,
) {
    #[cfg(not(feature = "_ble"))]
    {
        let mut peripheral = SplitPeripheral::new(SerialSplitDriver::new(serial));
        loop {
            peripheral.run().await;
        }
    }

    #[cfg(feature = "_ble")]
    crate::split::ble::peripheral::initialize_nrf_ble_split_peripheral_and_run(id, stack, storage).await;
}

/// The split peripheral instance.
pub(crate) struct SplitPeripheral<S: SplitWriter + SplitReader> {
    split_driver: S,
}

impl<S: SplitWriter + SplitReader> SplitPeripheral<S> {
    pub(crate) fn new(split_driver: S) -> Self {
        Self { split_driver }
    }

    /// Run the peripheral keyboard service.
    ///
    /// The peripheral uses the general matrix, does scanning and send the key events through `SplitWriter`.
    /// If also receives split messages from the central through `SplitReader`.
    pub(crate) async fn run(&mut self) {
        CONNECTION_STATE.store(ConnectionState::Connected.into(), core::sync::atomic::Ordering::Release);
        crate::input_device::battery::BATTERY_SLEEP.signal(false);
        #[cfg(feature = "dongle")]
        let mut direct = crate::dongle::power::can_resume();
        #[cfg(feature = "dongle")]
        let mut confirmed = false;
        #[cfg(feature = "dongle")]
        let mut sleeping = false;
        #[cfg(feature = "dongle")]
        let mut last_activity = embassy_time::Instant::MIN;

        #[cfg(feature = "controller")]
        let mut controller_pub = unwrap!(CONTROLLER_CHANNEL.publisher());

        loop {
            match select3(
                self.split_driver.read(),
                KEY_EVENT_CHANNEL.receive(),
                EVENT_CHANNEL.receive(),
            )
            .await
            {
                embassy_futures::select::Either3::First(m) => match m {
                    // Currently only handle the central state message
                    Ok(split_message) => match split_message {
                        #[cfg(feature = "dongle")]
                        SplitMessage::SleepAfter(seconds) => crate::dongle::power::receive(seconds),
                        SplitMessage::BatterySleep(state) => {
                            #[cfg(feature = "dongle")]
                            {
                                sleeping = state;
                            }
                            crate::input_device::battery::BATTERY_SLEEP.signal(state);
                        }
                        #[cfg(feature = "dongle")]
                        SplitMessage::Direct(enabled) => {
                            use crate::dongle::{DONGLE_CHANNEL, DongleCommand, power};
                            if enabled && (!confirmed || !direct) {
                                DONGLE_CHANNEL.send(DongleCommand::LearnReceiver).await;
                            }
                            confirmed = true;
                            power::RIGHT_DIRECT.store(enabled, core::sync::atomic::Ordering::Release);
                            power::set_resuming(false);
                            if direct && !enabled {
                                crate::dongle::DONGLE_CHANNEL
                                    .send(crate::dongle::DongleCommand::Stop)
                                    .await;
                            }
                            direct = enabled;
                        }
                        SplitMessage::ConnectionState(state) => {
                            trace!("Received connection state update: {}", state);
                            CONNECTION_STATE.store(state, core::sync::atomic::Ordering::Release);
                        }
                        #[cfg(all(feature = "_ble", feature = "storage"))]
                        SplitMessage::ClearPeer => {
                            // Clear the peer address
                            FLASH_CHANNEL
                                .send(crate::storage::FlashOperationMessage::PeerAddress(PeerAddress::new(
                                    0, false, [0; 6],
                                )))
                                .await;
                        }
                        SplitMessage::KeyboardIndicator(indicator) => {
                            // Publish KeyboardIndicator to CONTROLLER_CHANNEL
                            #[cfg(feature = "controller")]
                            send_controller_event(
                                &mut controller_pub,
                                ControllerEvent::KeyboardIndicator(rmk_types::led_indicator::LedIndicator::from_bits(
                                    indicator,
                                )),
                            );
                        }
                        SplitMessage::Layer(layer) => {
                            // Publish Layer to CONTROLLER_CHANNEL
                            #[cfg(feature = "controller")]
                            send_controller_event(&mut controller_pub, ControllerEvent::Layer(layer));
                        }
                        _ => (),
                    },
                    Err(e) => {
                        error!("Split message read error: {:?}", e);
                        if let crate::split::driver::SplitDriverError::Disconnected = e {
                            break;
                        }
                    }
                },
                embassy_futures::select::Either3::Second(e) => {
                    #[cfg(feature = "dongle")]
                    if direct {
                        crate::dongle::DONGLE_CHANNEL
                            .send(crate::dongle::DongleCommand::Key(e))
                            .await;
                        // Direct key frames bypass the left. Keep its idle timer
                        // current without mirroring every press over Bluetooth.
                        if sleeping || last_activity.elapsed().as_secs() >= 30 {
                            sleeping = false;
                            last_activity = embassy_time::Instant::now();
                            self.split_driver.write(&SplitMessage::RadioWake).await.ok();
                        }
                        continue;
                    }
                    // Only send the key event if the connection is established
                    if CONNECTION_STATE.load(core::sync::atomic::Ordering::Acquire) {
                        debug!("Writing split key event to central");
                        self.split_driver.write(&SplitMessage::Key(e)).await.ok();
                    } else {
                        debug!("Connection not established, skipping key event");
                    }
                }
                embassy_futures::select::Either3::Third(e) => {
                    #[cfg(feature = "dongle")]
                    if let crate::event::Event::Battery(sample) = e {
                        let _ = crate::dongle::DONGLE_CHANNEL.try_send(crate::dongle::DongleCommand::Battery(sample));
                    }
                    if CONNECTION_STATE.load(core::sync::atomic::Ordering::Acquire) {
                        debug!("Writing split event to central: {:?}", e);
                        self.split_driver.write(&SplitMessage::Event(e)).await.ok();
                    } else {
                        debug!("Connection not established, skipping event");
                    }
                }
            }
        }
        #[cfg(feature = "dongle")]
        if direct {
            if crate::dongle::power::continue_standalone().await {
                return;
            }
            crate::dongle::power::RIGHT_DIRECT.store(false, core::sync::atomic::Ordering::Release);
            crate::dongle::DONGLE_CHANNEL
                .send(crate::dongle::DongleCommand::Stop)
                .await;
        }
    }
}
