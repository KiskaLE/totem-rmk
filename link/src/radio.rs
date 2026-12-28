//! RADIO setup. The keyboard and the dongle can only hear each other if it is the same.

use core::sync::atomic::{compiler_fence, Ordering};

use embassy_nrf::interrupt::{InterruptExt, RADIO as INTERRUPT};
use embassy_nrf::pac::radio::{regs, vals};
use embassy_nrf::pac::RADIO;

use crate::frame::{Frame, MAX_PAYLOAD};
use crate::hop::CHANNELS;
use crate::Address;

/// Resets the radio and sets it up. It then stops after every frame and raises
/// an interrupt.
pub fn start_up(address: &Address) {
    RADIO.power().write(|w| w.set_power(false));
    RADIO.power().write(|w| w.set_power(true));

    RADIO.mode().write(|w| w.set_mode(vals::Mode::NRF_2MBIT));
    RADIO.modecnf0().write(|w| w.set_ru(vals::Ru::FAST));
    RADIO
        .txpower()
        .write(|w| w.set_txpower(vals::Txpower::POS8_DBM));

    RADIO.pcnf0().write(|w| {
        w.set_lflen(8);
        w.set_plen(vals::Plen::_8BIT);
    });
    RADIO.pcnf1().write(|w| {
        w.set_maxlen(MAX_PAYLOAD as u8);
        w.set_balen(4);
        w.set_endian(vals::Endian::BIG);
        w.set_whiteen(true);
    });
    RADIO.base0().write_value(address.base);
    RADIO.prefix0().write(|w| w.set_ap0(address.prefix));
    RADIO.txaddress().write(|w| w.set_txaddress(0));
    RADIO.rxaddresses().write(|w| w.set_addr0(true));

    // With whitening, the address can't be a part of the CRC (nRF52840 anomaly 245).
    RADIO.crccnf().write(|w| {
        w.set_len(vals::Len::THREE);
        w.set_skipaddr(vals::Skipaddr::SKIP);
    });
    RADIO.crcpoly().write(|w| w.set_crcpoly(0x00_065b));
    RADIO.crcinit().write(|w| w.set_crcinit(0x55_5555));

    // Going through the disabled state between frames also avoids unwanted
    // emissions while switching between sending and receiving (anomaly 204).
    RADIO.shorts().write(|w| {
        w.set_ready_start(true);
        w.set_end_disable(true);
    });
    INTERRUPT.unpend();
    RADIO.intenset().write(|w| w.set_disabled(true));
}

/// Stops the radio and returns it to its default settings.
pub fn shut_down() {
    RADIO.intenclr().write_value(regs::Int(u32::MAX));
    stop();
    RADIO.power().write(|w| w.set_power(false));
    RADIO.power().write(|w| w.set_power(true));
}

/// Selects one of [`CHANNELS`]. The radio has to be stopped.
pub fn tune(channel: u8) {
    let frequency = CHANNELS[usize::from(channel) % CHANNELS.len()];
    RADIO.frequency().write(|w| w.set_frequency(frequency));
    RADIO.datawhiteiv().write(|w| w.set_datawhiteiv(frequency));
}

/// Sends a frame. The radio has to be stopped.
///
/// # Safety
///
/// The frame has to stay in RAM unchanged until the radio stops.
pub unsafe fn send(frame: *const Frame) {
    prepare(frame.cast());
    RADIO.tasks_txen().write_value(1);
}

/// Listens until a frame comes. The radio has to be stopped.
///
/// # Safety
///
/// Nobody may access the frame until the radio stops.
pub unsafe fn listen(frame: *mut Frame) {
    prepare(frame.cast_const().cast());
    RADIO.tasks_rxen().write_value(1);
}

fn prepare(buffer: *const u8) {
    RADIO.packetptr().write_value(buffer as u32);
    RADIO.events_address().write_value(0);
    RADIO.events_disabled().write_value(0);
    // The buffer has to be written before the radio starts to read it.
    compiler_fence(Ordering::SeqCst);
}

/// Whether the radio has sent or received a frame. Returns true only once for each of them.
pub fn take_done() -> bool {
    if RADIO.events_disabled().read() == 0 {
        return false;
    }
    RADIO.events_disabled().write_value(0);
    // Make sure that the interrupt is gone before its handler returns.
    let _ = RADIO.events_disabled().read();
    // The buffer must not be read before the radio is done with it.
    compiler_fence(Ordering::SeqCst);
    true
}

/// Whether a frame with our address is being received.
pub fn is_receiving() -> bool {
    RADIO.events_address().read() != 0
}

/// Whether the last received frame is undamaged.
pub fn is_valid() -> bool {
    RADIO.crcstatus().read().crcstatus() == vals::Crcstatus::CRCOK
}

/// Stops the radio whatever it is doing. The interrupt of the radio must not
/// be able to preempt the caller.
pub fn stop() {
    if RADIO.state().read().state() != vals::State::DISABLED {
        RADIO.tasks_disable().write_value(1);
        // Takes a few microseconds. The limit is there just for a broken radio.
        for _ in 0..10_000 {
            if RADIO.state().read().state() == vals::State::DISABLED {
                break;
            }
        }
    }
    // Nobody is interested in the interrupted frame.
    let _ = take_done();
    INTERRUPT.unpend();
}
