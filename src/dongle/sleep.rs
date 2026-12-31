//! Both Totem halves use the same col2row pins, in different column order.
//! RMK's async matrix already drives the columns high and sets SENSE=High
//! on the four pulled-down rows while waiting. Never steal the pins mid-scan.
use embassy_nrf::pac::{gpio::vals::Sense, radio, saadc, NVMC, P0, P1, POWER, RADIO, SAADC};

const ROWS: [usize; 4] = [2, 3, 28, 29];
const COLS0: u32 = (1 << 4) | (1 << 5);
const COLS1: u32 = (1 << 13) | (1 << 14) | (1 << 15);

pub fn try_power_off() {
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
        POWER.systemoff().write(|w| w.set_systemoff(true));
        cortex_m::asm::dsb();
        loop {
            cortex_m::asm::wfe();
        }
    });
}
