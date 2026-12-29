//! USB dongle for the Totem keyboard.
//!
//! Both halves send matrix states. The left owns the configuration and Vial service.

#![no_main]
#![no_std]

mod convert;
mod engine;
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
use totem_link::Key;

const KEY: Key = Key::from_hex(include_str!("../../dongle.key"));

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut config = Config::default();
    // The radio only works with the crystal and it never stops here.
    config.hfclk_source = HfclkSource::ExternalXtal;
    // Nothing may delay the replies to the keyboard.
    config.time_interrupt_priority = Priority::P3;
    let p = embassy_nrf::init(config);

    // The red LED of the XIAO nRF52840, it lights until the keyboard connects.
    let led = Output::new(p.P0_26, Level::Low, OutputDrive::Standard);

    let mut rng = Rng::new_blocking(p.RNG);
    let mut seed = [0; 16];
    rng.blocking_fill_bytes(&mut seed);
    radio::start(p.RADIO, p.TIMER3, KEY, seed, rng.blocking_next_u32());
    engine::run(usb::start(spawner, p.USBD), led).await;
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    SCB::sys_reset()
}

#[exception]
unsafe fn HardFault(_frame: &ExceptionFrame) -> ! {
    SCB::sys_reset()
}
