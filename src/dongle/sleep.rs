//! Both Totem halves use the same col2row pins, in different column order.
//! RMK's async matrix already drives the columns high and sets SENSE=High
//! on the four pulled-down rows while waiting. Never steal the pins mid-scan.
use embassy_nrf::pac::{gpio::vals::Sense, radio, saadc, NVMC, P0, P1, POWER, RADIO, SAADC};

const ROWS: [usize; 4] = [2, 3, 28, 29];
const COLS0: u32 = (1 << 4) | (1 << 5);
const COLS1: u32 = (1 << 13) | (1 << 14) | (1 << 15);

// GPREGRET is used by the bootloader. GPREGRET2 is a one-shot flag, not
// a radio credential. No link session or key material survives System OFF.
const RIGHT_WAKE: u32 = 0x52;
const LEFT_WAKE: u32 = 0x4c;

pub fn on_battery() -> bool {
    !POWER.usbregstatus().read().vbusdetect()
}

/// Run immediately after GPIO initialization, before BLE, storage and keymap
/// setup. The temporary pins are returned to RMK before normal scanning.
pub fn capture_wake(p: &mut embassy_nrf::Peripherals, right: bool) {
    use embassy_nrf::gpio::{Input, Level, Output, OutputDrive, Pull};
    let marker = POWER.gpregret2().read().0;
    if marker != if right { RIGHT_WAKE } else { LEFT_WAKE } {
        return;
    }
    POWER.gpregret2().write(|w| w.0 = 0);
    if right {
        rmk::dongle::power::set_resuming(true);
    }
    let rows = [
        Input::new(p.P0_02.reborrow(), Pull::Down),
        Input::new(p.P0_03.reborrow(), Pull::Down),
        Input::new(p.P0_28.reborrow(), Pull::Down),
        Input::new(p.P0_29.reborrow(), Pull::Down),
    ];
    let mut cols = [
        Output::new(p.P0_04.reborrow(), Level::Low, OutputDrive::Standard),
        Output::new(p.P0_05.reborrow(), Level::Low, OutputDrive::Standard),
        Output::new(p.P1_15.reborrow(), Level::Low, OutputDrive::Standard),
        Output::new(p.P1_14.reborrow(), Level::Low, OutputDrive::Standard),
        Output::new(p.P1_13.reborrow(), Level::Low, OutputDrive::Standard),
    ];
    let mut samples = [[0u8; 5]; 3];
    for sample in &mut samples {
        for (index, col) in cols.iter_mut().enumerate() {
            col.set_high();
            cortex_m::asm::delay(192);
            for (row, input) in rows.iter().enumerate() {
                if input.is_high() {
                    sample[index] |= 1 << row;
                }
            }
            col.set_low();
        }
        cortex_m::asm::delay(16_000);
    }
    rmk::dongle::wake::capture(right, samples);
}

pub fn try_power_off(right: bool) {
    if !rmk::dongle::power::can_stop() {
        return;
    }

    // Nothing may disarm a row between this check and SYSTEMOFF. A press
    // after the check asserts DETECT and immediately wakes the chip.
    cortex_m::interrupt::free(|_| {
        if POWER.usbregstatus().read().vbusdetect()
            || !NVMC.ready().read().ready()
            || SAADC.status().read().status() != saadc::vals::Status::READY
            || RADIO.state().read().state() != radio::vals::State::DISABLED
            || P0.out().read().0 & COLS0 != COLS0
            || P1.out().read().0 & COLS1 != COLS1
            || ROWS.iter().any(|&pin| {
                P0.pin_cnf(pin).read().sense() != Sense::HIGH || P0.in_().read().pin(pin)
            })
            || P0.latch().read().0 != 0
            || P1.latch().read().0 != 0
        {
            return;
        }

        // Commit to shutdown. Block hardware triggers before the last DMA
        // check. No code resumes from System OFF, wake starts at reset.
        embassy_nrf::pac::PPI.chenclr().write(|w| w.0 = u32::MAX);
        cortex_m::asm::dsb();
        if RADIO.state().read().state() != radio::vals::State::DISABLED {
            RADIO.tasks_disable().write_value(1);
            for _ in 0..100_000 {
                if RADIO.state().read().state() == radio::vals::State::DISABLED {
                    break;
                }
            }
            if RADIO.state().read().state() != radio::vals::State::DISABLED {
                // Cannot resume the stack with PPI disabled.
                cortex_m::peripheral::SCB::sys_reset();
            }
        }
        if !right {
            POWER.gpregret2().write(|w| w.0 = LEFT_WAKE);
        } else if rmk::dongle::power::can_resume() {
            POWER.gpregret2().write(|w| w.0 = RIGHT_WAKE);
        }
        POWER.systemoff().write(|w| w.set_systemoff(true));
        cortex_m::asm::dsb();
        loop {
            cortex_m::asm::wfe();
        }
    });
}
