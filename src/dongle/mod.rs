//! Delivers the reports of the keyboard to a USB dongle over its own 2.4 GHz link.

mod radio;

use core::future::Future;

use embassy_time::{with_timeout, Duration};
use nrf_sdc::mpsl::MultiprotocolServiceLayer;
use rand_chacha::ChaCha12Rng;
use rand_core::SeedableRng;
use rmk::channel::LED_SIGNAL;
use rmk::dongle::{DongleCommand, DONGLE_CHANNEL};
use rmk::hid::Report as HidReport;
use rmk::input_device::battery::battery_levels;
use rmk::types::led_indicator::LedIndicator;
use totem_link::{Address, Aes128, Battery, Held, Key, Keyboard, Kind, Report};

use self::radio::Slots;

const KEY: Key = Key::from_hex(include_str!("../../dongle.key"));

/// How often to repeat what is held down. The dongle releases everything if it doesn't
/// hear from the keyboard for a while.
const REPEAT_INTERVAL: Duration = Duration::from_millis(100);
/// The same if there is no dongle.
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// How long to stay ready for the next report.
const REST_DELAY: Duration = Duration::from_secs(2);

pub struct DongleLink<F> {
    setup: Option<F>,
    keyboard: Keyboard<HardwareAes>,
    slots: Slots,
    held: Held,
}

impl<F, T, E> DongleLink<F>
where
    F: Future<Output = Result<T, E>>,
{
    /// The `setup` runs before anything else. It has to make sure that Bluetooth doesn't
    /// keep the radio for itself all the time.
    pub fn new(
        mpsl: &'static MultiprotocolServiceLayer<'static>,
        random: &mut ChaCha12Rng,
        setup: F,
    ) -> Self {
        let aes = HardwareAes(mpsl);
        let address = Address::new(&aes, &KEY);
        let random = defmt::unwrap!(ChaCha12Rng::from_rng(random).ok());
        Self {
            setup: Some(setup),
            keyboard: Keyboard::new(aes, KEY),
            slots: Slots::new(mpsl, address, random),
            held: Held::default(),
        }
    }

    pub async fn polling_loop(&mut self) {
        if let Some(setup) = self.setup.take() {
            if setup.await.is_err() {
                defmt::error!("Bluetooth didn't accept its new limits, the dongle may be slow");
            }
        }
        loop {
            match self.next_command().await {
                Some(DongleCommand::Report(report)) => {
                    let report = convert(report);
                    self.held.update(&report);
                    // Without the dongle, only the last report is worth trying.
                    if self.keyboard.is_connected() || DONGLE_CHANNEL.is_empty() {
                        self.deliver(&report).await;
                    }
                }
                Some(DongleCommand::Stop) => {
                    for release in core::mem::take(&mut self.held).releases() {
                        self.deliver(&release).await;
                    }
                }
                None => {
                    for report in self.held.reports() {
                        self.deliver(&report).await;
                    }
                }
            }
        }
    }

    /// Returns nothing if it is time to repeat what is held down.
    async fn next_command(&mut self) -> Option<DongleCommand> {
        if self.held.is_empty() {
            if let Ok(command) = with_timeout(REST_DELAY, DONGLE_CHANNEL.receive()).await {
                return Some(command);
            }
            self.slots.rest().await;
            return Some(DONGLE_CHANNEL.receive().await);
        }
        let interval = if self.keyboard.is_connected() {
            REPEAT_INTERVAL
        } else {
            RETRY_INTERVAL
        };
        with_timeout(interval, DONGLE_CHANNEL.receive()).await.ok()
    }

    async fn deliver(&mut self, report: &Report) {
        let (was_connected, leds) = (self.keyboard.is_connected(), self.keyboard.leds());
        let [left, right] = battery_levels();
        self.keyboard.set_battery(Battery { left, right });
        self.keyboard.deliver(&mut self.slots, report).await;
        if self.keyboard.is_connected() != was_connected {
            defmt::info!("Dongle connected: {}", !was_connected);
        }
        if self.keyboard.leds() != leds {
            LED_SIGNAL.signal(LedIndicator::from_bits(self.keyboard.leds()));
        }
    }
}

fn convert(report: HidReport) -> Report {
    let mut data = [0; 8];
    let kind = match report {
        HidReport::KeyboardReport(report) => {
            data[0] = report.modifier;
            data[2..].copy_from_slice(&report.keycodes);
            Kind::Keyboard
        }
        HidReport::MouseReport(report) => {
            data[0] = report.buttons;
            let movement = [report.x, report.y, report.wheel, report.pan];
            data[1..5].copy_from_slice(&movement.map(|distance| distance as u8));
            Kind::Mouse
        }
        HidReport::MediaKeyboardReport(report) => {
            data[..2].copy_from_slice(&report.usage_id.to_le_bytes());
            Kind::Media
        }
        HidReport::SystemControlReport(report) => {
            data[0] = report.usage_id;
            Kind::System
        }
    };
    Report { kind, data }
}

struct HardwareAes(&'static MultiprotocolServiceLayer<'static>);

impl Aes128 for HardwareAes {
    fn encrypt(&self, key: &[u8; 16], block: &mut [u8; 16]) {
        let input = *block;
        defmt::unwrap!(self.0.ecb_block_encrypt(key, &input, block).ok());
    }
}
