//! The abstracted driver layer of the split keyboard.
//!
use core::sync::atomic::Ordering;

use embassy_futures::select::{Either3, select3};
use embassy_time::{Instant, Timer};
#[cfg(all(feature = "storage", feature = "_ble"))]
use {crate::channel::FLASH_CHANNEL, crate::split::ble::PeerAddress, crate::storage::FlashOperationMessage};

use super::SplitMessage;
use crate::CONNECTION_STATE;
use crate::channel::{CONTROLLER_CHANNEL, EVENT_CHANNEL, KEY_EVENT_CHANNEL};
use crate::event::{ControllerEvent, Event, KeyboardEvent, KeyboardEventPos};
use crate::input_device::InputDevice;
#[cfg(feature = "_ble")]
use crate::input_device::battery::{clear_peripheral_battery_level, update_peripheral_battery_from_adc};

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub(crate) enum SplitDriverError {
    SerialError,
    EmptyMessage,
    DeserializeError,
    SerializeError,
    BleError(u8),
    Disconnected,
}

/// Split message reader from other split devices
pub(crate) trait SplitReader {
    async fn read(&mut self) -> Result<SplitMessage, SplitDriverError>;
}

/// Split message writer to other split devices
pub(crate) trait SplitWriter {
    async fn write(&mut self, message: &SplitMessage) -> Result<usize, SplitDriverError>;
}

/// PeripheralManager runs in central.
/// It reads split message from peripheral and updates key matrix cache of the peripheral.
///
/// When the central scans the matrix, the scanning thread sends sync signal and gets key state cache back.
///
/// The `ROW` and `COL` are the number of rows and columns of the corresponding peripheral's keyboard matrix.
/// The `ROW_OFFSET` and `COL_OFFSET` are the offset of the peripheral's matrix in the keyboard's matrix.
pub(crate) struct PeripheralManager<
    const ROW: usize,
    const COL: usize,
    const ROW_OFFSET: usize,
    const COL_OFFSET: usize,
    T: SplitReader + SplitWriter,
> {
    /// Receiver
    transceiver: T,
    /// Peripheral id
    id: usize,
}

impl<const ROW: usize, const COL: usize, const ROW_OFFSET: usize, const COL_OFFSET: usize, T: SplitReader + SplitWriter>
    PeripheralManager<ROW, COL, ROW_OFFSET, COL_OFFSET, T>
{
    pub(crate) fn new(transceiver: T, id: usize) -> Self {
        Self { transceiver, id }
    }

    /// Run the manager.
    ///
    /// The manager receives from the peripheral and forward the message to `KEY_EVENT_CHANNEL`.
    /// Send initial state and changes to the peripheral.
    pub(crate) async fn run(mut self) {
        #[cfg(feature = "_ble")]
        clear_peripheral_battery_level();
        #[cfg(feature = "_ble")]
        let mut battery = crate::input_device::battery::Estimate::default();

        let mut conn_state = None;
        #[cfg(feature = "dongle")]
        let mut direct = None;
        #[cfg(feature = "dongle")]
        let mut repeat_mode = None;
        #[cfg(feature = "dongle")]
        let mut sent_deadline = None;
        let mut last_sync_time = None;
        let mut subscriber = CONTROLLER_CHANNEL
            .subscriber()
            .expect("Failed to create split message subscriber: MaximumSubscribersReached");

        loop {
            // Calculate the time until the next 3000ms sync
            let elapsed = last_sync_time.map_or(3000, |time: Instant| time.elapsed().as_millis());
            let wait_time = 3000u64.saturating_sub(elapsed).max(1);

            // Check locally every three seconds and react to mode changes immediately.
            let sync = async {
                #[cfg(feature = "dongle")]
                embassy_futures::select::select(Timer::after_millis(wait_time), crate::dongle::MODE.wait()).await;
                #[cfg(not(feature = "dongle"))]
                Timer::after_millis(wait_time).await;
            };
            match select3(self.read_event(), subscriber.next_message_pure(), sync).await {
                Either3::First(event) => match event {
                    Event::Key(key_event) => KEY_EVENT_CHANNEL.send(key_event).await,
                    #[cfg(feature = "_ble")]
                    Event::Battery(val) => {
                        update_peripheral_battery_from_adc(&mut battery, val);
                    }
                    _ => {
                        if EVENT_CHANNEL.is_full() {
                            let _ = EVENT_CHANNEL.receive().await;
                        }
                        EVENT_CHANNEL.send(event).await;
                    }
                },
                Either3::Second(controller_msg) => {
                    match controller_msg {
                        #[cfg(feature = "_ble")]
                        ControllerEvent::ClearPeer => {
                            #[cfg(feature = "storage")]
                            // Clear the peer address in storage
                            FLASH_CHANNEL
                                .send(FlashOperationMessage::PeerAddress(PeerAddress::new(
                                    self.id as u8,
                                    false,
                                    [0; 6],
                                )))
                                .await;

                            // Write `ClearPeer` message to peripheral
                            debug!("Write ClearPeer message to peripheral {}", self.id);
                            if let Err(e) = self.transceiver.write(&SplitMessage::ClearPeer).await {
                                match e {
                                    SplitDriverError::Disconnected => return,
                                    _ => error!("SplitDriver write error: {:?}", e),
                                }
                            }
                        }
                        ControllerEvent::KeyboardIndicator(led_indicator) => {
                            // Send KeyboardIndicator state to peripheral
                            debug!(
                                "Sending KeyboardIndicator to peripheral {}: {:?}",
                                self.id, led_indicator
                            );
                            if let Err(e) = self
                                .transceiver
                                .write(&SplitMessage::KeyboardIndicator(led_indicator.into_bits()))
                                .await
                            {
                                match e {
                                    SplitDriverError::Disconnected => return,
                                    _ => error!("SplitDriver write error: {:?}", e),
                                }
                            }
                        }
                        ControllerEvent::Sleep(sleeping) => {
                            if let Err(SplitDriverError::Disconnected) =
                                self.transceiver.write(&SplitMessage::BatterySleep(sleeping)).await
                            {
                                return;
                            }
                        }
                        ControllerEvent::Layer(layer) => {
                            // Send layer number to peripheral
                            debug!("Sending layer number to peripheral {}: {}", self.id, layer);
                            if let Err(e) = self.transceiver.write(&SplitMessage::Layer(layer)).await {
                                match e {
                                    SplitDriverError::Disconnected => return,
                                    _ => error!("SplitDriver write error: {:?}", e),
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Either3::Third(_) => {
                    #[cfg(feature = "dongle")]
                    {
                        use crate::dongle::{DIRECT, power};
                        let mode = DIRECT.load(Ordering::Acquire);
                        // During a dongle boot the snapshot may still be in
                        // flight when fast BLE discovery completes. Don't stop
                        // a standalone right half on a provisional false.
                        let starting = direct.is_none()
                            && !mode
                            && !power::selected()
                            && matches!(
                                crate::state::get_connection_type(),
                                crate::state::ConnectionType::Dongle
                            );
                        // A write without response only confirms local queueing.
                        // Repeat the initial mode and each change once on a later
                        // connection event, then leave the idle link quiet.
                        let changed = direct != Some(mode);
                        let retry = repeat_mode.is_some_and(|at: Instant| at.elapsed().as_secs() >= 3);
                        if !starting && (changed || retry) {
                            match self.transceiver.write(&SplitMessage::Direct(mode)).await {
                                Ok(_) => {
                                    direct = Some(mode);
                                    repeat_mode = changed.then(Instant::now);
                                }
                                Err(SplitDriverError::Disconnected) => return,
                                Err(e) => error!("SplitDriver write error: {:?}", e),
                            }
                        }
                        let deadline = power::deadline();
                        if power::needs_sync(sent_deadline, deadline) {
                            let message = SplitMessage::SleepAfter(power::remaining(deadline));
                            if self.transceiver.write(&message).await.is_ok() {
                                sent_deadline = Some(deadline);
                            }
                        }
                    }
                    let current = CONNECTION_STATE.load(Ordering::Acquire);
                    if conn_state != Some(current) {
                        match self.transceiver.write(&SplitMessage::ConnectionState(current)).await {
                            Ok(_) => conn_state = Some(current),
                            Err(SplitDriverError::Disconnected) => return,
                            Err(e) => error!("SplitDriver write error: {:?}", e),
                        }
                    }
                    last_sync_time = Some(Instant::now());
                }
            }
        }
    }
}

impl<const ROW: usize, const COL: usize, const ROW_OFFSET: usize, const COL_OFFSET: usize, R: SplitReader + SplitWriter>
    InputDevice for PeripheralManager<ROW, COL, ROW_OFFSET, COL_OFFSET, R>
{
    async fn read_event(&mut self) -> Event {
        loop {
            match self.transceiver.read().await {
                Ok(SplitMessage::Key(e)) => {
                    match e.pos {
                        KeyboardEventPos::Key(key_pos) => {
                            // Verify the row/col
                            if key_pos.row as usize > ROW || key_pos.col as usize > COL {
                                error!("Invalid peripheral row/col: {} {}", key_pos.row, key_pos.col);
                                continue;
                            }

                            if CONNECTION_STATE.load(core::sync::atomic::Ordering::Acquire) {
                                // Only when the connection is established, send the key event.
                                let adjusted_key_event = KeyboardEvent::key(
                                    key_pos.row + ROW_OFFSET as u8,
                                    key_pos.col + COL_OFFSET as u8,
                                    e.pressed,
                                );
                                return Event::Key(adjusted_key_event);
                            } else {
                                warn!(
                                    "Key event from peripheral is ignored because the connection is not established."
                                );
                            }
                        }
                        _ => {
                            if CONNECTION_STATE.load(core::sync::atomic::Ordering::Acquire) {
                                // Only when the connection is established, send the key event.
                                return Event::Key(e);
                            }
                        }
                    }
                }
                Ok(SplitMessage::Event(event)) => {
                    if CONNECTION_STATE.load(core::sync::atomic::Ordering::Acquire) {
                        return event;
                    } else {
                        warn!("Event from peripheral is ignored because the connection is not established.");
                    }
                }
                Ok(_) => {
                    // Ignore other types of messages
                    debug!("Ignored non-event split message");
                }
                Err(e) => {
                    error!("Peripheral message read error: {:?}", e);
                }
            }
        }
    }
}
