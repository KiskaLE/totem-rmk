use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use embassy_sync::signal::Signal;
use embedded_hal::digital::InputPin;
#[cfg(all(feature = "_ble", feature = "controller"))]
use {crate::channel::send_controller_event, crate::event::ControllerEvent};

use super::{InputDevice, InputProcessor};
use crate::KeyMap;
#[cfg(feature = "controller")]
use crate::channel::{CONTROLLER_CHANNEL, ControllerPub};
use crate::event::Event;
use crate::input_device::ProcessResult;

pub(crate) static BATTERY_UPDATE: Signal<crate::RawMutex, BatteryState> = Signal::new();

const BATTERY_UNKNOWN: u8 = u8::MAX;
const CHARGING: u8 = 0x80;
// Carry the pin reading with every ADC sample, including after a split reconnect.
const ADC_CHARGING: u16 = 0x8000;

pub(crate) fn battery_sample(sample: u16, charging: bool) -> u16 {
    if charging { sample | ADC_CHARGING } else { sample }
}

fn battery_report(sample: u16, measured: u32, total: u32) -> u8 {
    let percent = battery_percent_from_adc_with_divider(sample & !ADC_CHARGING, measured, total);
    if sample & ADC_CHARGING != 0 { percent | CHARGING } else { percent }
}

static CENTRAL_BATTERY_LEVEL: AtomicU8 = AtomicU8::new(BATTERY_UNKNOWN);
static PERIPHERAL_BATTERY_LEVEL: AtomicU8 = AtomicU8::new(BATTERY_UNKNOWN);
static LAST_REPORTED_BATTERY_LEVEL: AtomicU8 = AtomicU8::new(BATTERY_UNKNOWN);
static BATTERY_DIVIDER_MEASURED: AtomicU32 = AtomicU32::new(1);
static BATTERY_DIVIDER_TOTAL: AtomicU32 = AtomicU32::new(1);

fn battery_percent_from_adc_with_divider(val: u16, adc_divider_measured: u32, adc_divider_total: u32) -> u8 {
    // Avoid overflow
    let val = val as i32;

    // According to nRF52840's datasheet, for single_ended saadc:
    // val = v_adc * (gain / reference) * 2^(resolution)
    //
    // When using default setting, gain = 1/6, reference = 0.6v, resolution = 12bits, so:
    // val = v_adc * 1137.8
    //
    // If the battery voltage range is 3.6v ~ 4.2v, the adc val range should be
    // (4096 ~ 4755) * measured / total.
    let mut measured = adc_divider_measured as i32;
    let mut total = adc_divider_total as i32;
    if 500 < val && val < 1000 {
        // The adc value for vddh is vddh/5, so use the vddh divider automatically.
        measured = 1;
        total = 5;
    }
    if val > 4755_i32 * measured / total {
        100_u8
    } else if val < 4055_i32 * measured / total {
        0_u8
    } else {
        ((val * total / measured - 4055) / 7) as u8
    }
}

/// Tray protocol. Bit 7 means charging, bits 0..6 hold the percentage.
pub fn battery_reports() -> [Option<u8>; 2] {
    [&CENTRAL_BATTERY_LEVEL, &PERIPHERAL_BATTERY_LEVEL].map(|level| {
        let level = level.load(Ordering::Acquire);
        (level != BATTERY_UNKNOWN).then_some(level)
    })
}

pub fn battery_levels() -> [Option<u8>; 2] {
    battery_reports().map(|report| report.map(|value| value & !CHARGING))
}

pub(crate) fn current_battery_percent() -> Option<u8> {
    let [central, peripheral] = battery_levels();

    match (central, peripheral) {
        (Some(central), Some(peripheral)) => Some(central.min(peripheral)),
        (Some(central), None) => Some(central),
        (None, Some(peripheral)) => Some(peripheral),
        (None, None) => None,
    }
}

fn publish_merged_battery_level() {
    if let Some(level) = current_battery_percent() {
        if LAST_REPORTED_BATTERY_LEVEL.swap(level, Ordering::AcqRel) != level {
            BATTERY_UPDATE.signal(BatteryState::Normal(level));
        }
    } else {
        LAST_REPORTED_BATTERY_LEVEL.store(BATTERY_UNKNOWN, Ordering::Release);
    }
}

pub(crate) fn update_peripheral_battery_from_adc(val: u16) {
    let measured = BATTERY_DIVIDER_MEASURED.load(Ordering::Acquire);
    let total = BATTERY_DIVIDER_TOTAL.load(Ordering::Acquire);
    let level = battery_report(val, measured, total);
    PERIPHERAL_BATTERY_LEVEL.store(level, Ordering::Release);
    publish_merged_battery_level();
}

pub(crate) fn clear_peripheral_battery_level() {
    PERIPHERAL_BATTERY_LEVEL.store(BATTERY_UNKNOWN, Ordering::Release);
    publish_merged_battery_level();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum BatteryState {
    // The battery state is not available
    NotAvailable,
    // The value range is 0~100
    Normal(u8),
    // Charging
    Charging,
    // Charging completed, ideally the battery level after charging completed is 100
    Charged,
}

pub struct ChargingStateReader<I: InputPin> {
    // Charging state pin or standby pin
    state_input: I,
    // True: low represents charging, False: high represents charging
    low_active: bool,
    // True: charging, False: not charging
    current_charging_state: bool,
    // First read done
    first_read: bool,
}

impl<I: InputPin> ChargingStateReader<I> {
    pub fn new(state_input: I, low_active: bool) -> Self {
        Self {
            state_input,
            low_active,
            current_charging_state: false,
            first_read: false,
        }
    }
}

impl<I: InputPin> InputDevice for ChargingStateReader<I> {
    async fn read_event(&mut self) -> Event {
        // For the first read, don't check whether the charging state is changed
        if !self.first_read {
            // Wait 2s before reading the first value
            embassy_time::Timer::after_secs(2).await;
            let charging_state = self.state_input.is_low().unwrap_or(false);
            self.current_charging_state = charging_state;
            self.first_read = true;
            return Event::ChargingState(charging_state);
        }

        loop {
            // Detect charging state
            let charging_state = self.state_input.is_low().unwrap_or(false);

            // Only send event when charging state changes
            if charging_state != self.current_charging_state {
                self.current_charging_state = charging_state;
                return Event::ChargingState(charging_state);
            }

            // Check charging state every 5 seconds
            embassy_time::Timer::after_secs(5).await;
        }
    }
}

pub struct BatteryAdcPowerPin<P> {
    _pin: P,
}

impl<P> BatteryAdcPowerPin<P> {
    pub fn new(pin: P) -> Self {
        Self { _pin: pin }
    }
}

impl<P> InputDevice for BatteryAdcPowerPin<P> {
    async fn read_event(&mut self) -> Event {
        core::future::pending::<Event>().await
    }
}

pub struct BatteryProcessor<'a, const ROW: usize, const COL: usize, const NUM_LAYER: usize, const NUM_ENCODER: usize> {
    keymap: &'a RefCell<KeyMap<'a, ROW, COL, NUM_LAYER, NUM_ENCODER>>,
    adc_divider_measured: u32,
    adc_divider_total: u32,
    /// Current battery state
    battery_state: BatteryState,
    /// Publisher for controller channel
    #[cfg(feature = "controller")]
    controller_pub: ControllerPub,
}

impl<'a, const ROW: usize, const COL: usize, const NUM_LAYER: usize, const NUM_ENCODER: usize>
    BatteryProcessor<'a, ROW, COL, NUM_LAYER, NUM_ENCODER>
{
    pub fn new(
        adc_divider_measured: u32,
        adc_divider_total: u32,
        keymap: &'a RefCell<KeyMap<'a, ROW, COL, NUM_LAYER, NUM_ENCODER>>,
    ) -> Self {
        BATTERY_DIVIDER_MEASURED.store(adc_divider_measured, Ordering::Release);
        BATTERY_DIVIDER_TOTAL.store(adc_divider_total, Ordering::Release);

        BatteryProcessor {
            keymap,
            adc_divider_measured,
            adc_divider_total,
            battery_state: BatteryState::NotAvailable,
            #[cfg(feature = "controller")]
            controller_pub: unwrap!(CONTROLLER_CHANNEL.publisher()),
        }
    }

}

impl<'a, const ROW: usize, const COL: usize, const NUM_LAYER: usize, const NUM_ENCODER: usize>
    InputProcessor<'a, ROW, COL, NUM_LAYER, NUM_ENCODER> for BatteryProcessor<'a, ROW, COL, NUM_LAYER, NUM_ENCODER>
{
    async fn process(&mut self, event: Event) -> ProcessResult {
        match event {
            Event::Battery(val) => {
                trace!("Detected battery ADC value: {:?}", val);

                #[cfg(feature = "_ble")]
                {
                    if matches!(self.battery_state, BatteryState::Normal(_) | BatteryState::NotAvailable) {
                        let report = battery_report(val, self.adc_divider_measured, self.adc_divider_total);

                        // This processor handles the central/local half. Peripheral battery
                        // samples are merged separately by the split driver.
                        CENTRAL_BATTERY_LEVEL.store(report, Ordering::Release);

                        #[cfg(feature = "controller")]
                        if let Some(level) = current_battery_percent() {
                            send_controller_event(&mut self.controller_pub, ControllerEvent::Battery(level));
                        }

                        // Keep the local state for charging transitions and publish the merged value.
                        self.battery_state = BatteryState::Normal(report & !CHARGING);
                        publish_merged_battery_level();
                    }
                }
                ProcessResult::Stop
            }
            Event::ChargingState(charging) => {
                info!("Charging state changed: {:?}", charging);

                #[cfg(feature = "_ble")]
                {
                    #[cfg(feature = "controller")]
                    send_controller_event(&mut self.controller_pub, ControllerEvent::ChargingState(charging));

                    if charging {
                        self.battery_state = BatteryState::Charging;
                    } else {
                        // When discharging, the battery state is changed to not available
                        // Then wait for the `Event::Battery` to update the battery level to real value
                        self.battery_state = BatteryState::NotAvailable;
                        CENTRAL_BATTERY_LEVEL.store(BATTERY_UNKNOWN, Ordering::Release);
                        publish_merged_battery_level();
                    }
                }

                ProcessResult::Stop
            }
            _ => ProcessResult::Continue(event),
        }
    }

    /// Get the current keymap
    fn get_keymap(&self) -> &RefCell<KeyMap<'a, ROW, COL, NUM_LAYER, NUM_ENCODER>> {
        self.keymap
    }
}
