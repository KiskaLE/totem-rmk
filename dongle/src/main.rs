//! USB dongle for the Totem keyboard.
//!
//! It receives reports from the keyboard over the 2.4 GHz link and passes them on to the
//! computer. It knows nothing about the keymap, that stays in the keyboard. If Vial wants to
//! change it, the dongle passes its messages on.

#![no_main]
#![no_std]

mod radio;
mod usb;

use core::panic::PanicInfo;

use cortex_m::peripheral::SCB;
use cortex_m_rt::{exception, ExceptionFrame};
use embassy_executor::Spawner;
use embassy_nrf::config::{Config, HfclkSource};
use embassy_nrf::gpio::{Level, Output, OutputDrive};
use embassy_nrf::interrupt::Priority;
use embassy_nrf::rng::Rng;
use embassy_time::{with_timeout, Duration};
use totem_link::Key;

const KEY: Key = Key::from_hex(include_str!("../../dongle.key"));

/// The keyboard repeats what is held down every 100 ms. If it doesn't, it is gone and
/// nothing may stay pressed.
const SILENCE: Duration = Duration::from_millis(500);

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut config = Config::default();
    // The radio only works with the crystal and it never stops here.
    config.hfclk_source = HfclkSource::ExternalXtal;
    // Nothing may delay the replies to the keyboard.
    config.time_interrupt_priority = Priority::P3;
    let p = embassy_nrf::init(config);

    // The red LED of the XIAO nRF52840, it lights until the keyboard connects.
    let mut led = Output::new(p.P0_26, Level::Low, OutputDrive::Standard);

    let mut rng = Rng::new_blocking(p.RNG);
    let mut seed = [0; 16];
    rng.blocking_fill_bytes(&mut seed);
    radio::start(p.RADIO, p.TIMER3, KEY, seed, rng.blocking_next_u32());
    let mut computer = usb::start(spawner, p.USBD);

    loop {
        let received = if computer.held().is_empty() {
            Some(radio::REPORTS.receive().await)
        } else {
            with_timeout(SILENCE, radio::REPORTS.receive()).await.ok()
        };
        // The keyboard may also have restarted and forgotten what was held down.
        if received.is_none_or(|received| received.first) {
            for release in computer.held().releases() {
                // The new report takes care of its own kind.
                if received.is_none_or(|received| received.report.kind != release.kind) {
                    computer.send(&release).await;
                }
            }
        }
        if let Some(received) = received {
            led.set_high();
            usb::update_battery(received.battery);
            computer.send(&received.report).await;
        }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    SCB::sys_reset()
}

#[exception]
unsafe fn HardFault(_frame: &ExceptionFrame) -> ! {
    SCB::sys_reset()
}
