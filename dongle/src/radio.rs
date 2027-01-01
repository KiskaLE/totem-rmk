//! Radio side of the dongle.
//!
//! Everything happens in interrupts, because the keyboard waits for a reply only for a few
//! hundred microseconds.

use core::cell::{RefCell, UnsafeCell};
use core::mem;
use core::sync::atomic::{compiler_fence, AtomicU32, AtomicU8, Ordering};
use totem_link::{
    matrix::{LeftContact, CONTROL, HOST_SUSPENDED, INTERNAL, REQUEST_CONFIG},
    vial::Message,
};

use embassy_nrf::interrupt::{InterruptExt, Priority};
use embassy_nrf::pac::timer::{regs, vals};
use embassy_nrf::peripherals::{RADIO, TIMER3};
use embassy_nrf::{interrupt, pac, Peri};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::blocking_mutex::CriticalSectionMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::Instant;
use totem_link::dongle::Received;
use totem_link::frame::{Frame, Status};
use totem_link::hop::{Position, CHANNELS, DWELL_US};
use totem_link::vial::Questions;
use totem_link::{radio, Address, Aes128, Dongle, Key};

/// New reports from the keyboard.
pub enum Input {
    Reset,
    Keys(bool, Received),
    Config(Message),
}
pub static REPORTS: Channel<CriticalSectionRawMutex, Input, 64> = Channel::new();
pub static CONFIG: AtomicU8 = AtomicU8::new(REQUEST_CONFIG);
pub static COMMAND: AtomicU32 = AtomicU32::new(0);

/// Lock LEDs of the computer, the keyboard gets them with every reply.
pub static LEDS: AtomicU8 = AtomicU8::new(0);

/// The last question of Vial.
static QUESTIONS: CriticalSectionMutex<RefCell<Questions>> =
    CriticalSectionMutex::new(RefCell::new(Questions::new(0)));

/// Answers of the keyboard, but only those that Vial is waiting for.
pub static ANSWER: Signal<CriticalSectionRawMutex, [u8; 32]> = Signal::new();

/// Vial asks the keyboard. Returns the answer if it is already here, otherwise it comes
/// through [`ANSWER`].
pub fn ask(question: [u8; 32]) -> Option<[u8; 32]> {
    let now_us = Instant::now().as_micros();
    QUESTIONS.lock(|questions| questions.borrow_mut().ask(question, now_us))
}

struct Shared(UnsafeCell<Option<Receiver>>);

// SAFETY: every access explains why nobody else uses the value.
unsafe impl Sync for Shared {}

static RECEIVER: Shared = Shared(UnsafeCell::new(None));

pub fn start(
    _radio: Peri<'static, RADIO>,
    _timer: Peri<'static, TIMER3>,
    key: Key,
    seed: [u8; 16],
    first_question: u32,
) {
    QUESTIONS.lock(|questions| questions.replace(Questions::new(first_question)));

    // Without the cache, code runs from the flash at a fraction of the speed.
    pac::NVMC.icachecnf().write(|w| w.set_cacheen(true));

    radio::start_up(&Address::new(&HardwareAes, &key));
    // SAFETY: the interrupts are still disabled. They can't have been enabled before,
    // because there is only one of each peripheral.
    unsafe { *RECEIVER.0.get() = Some(Receiver::new(key, seed)) };
    hopping::start();

    for interrupt in [interrupt::RADIO, interrupt::TIMER3] {
        interrupt.set_priority(Priority::P0);
        // SAFETY: everything the handlers need is ready.
        unsafe { interrupt.enable() };
    }
}

#[interrupt]
fn RADIO() {
    on_interrupt();
}

#[interrupt]
fn TIMER3() {
    on_interrupt();
}

fn on_interrupt() {
    // SAFETY: only the two interrupts use the value and they have the same priority, so
    // they can't preempt each other.
    let Some(receiver) = (unsafe { &mut *RECEIVER.0.get() }) else {
        return;
    };
    let has_hopped = hopping::take_event();
    if radio::take_done() {
        receiver.finish_frame();
    } else if has_hopped && !receiver.is_replying && !radio::is_receiving() {
        receiver.listen();
    }
}

struct Receiver {
    address: [u8; 6],
    left: LeftContact,
    links: [Dongle<HardwareAes>; 2],
    frame: Frame,
    reply: Frame,
    is_replying: bool,
}

impl Receiver {
    fn new(key: Key, seed: [u8; 16]) -> Self {
        let low = pac::FICR.deviceaddr(0).read().to_le_bytes();
        let high = pac::FICR.deviceaddr(1).read().to_le_bytes();
        Self {
            address: [low[0], low[1], low[2], low[3], high[0], high[1]],
            left: LeftContact::default(),
            links: [false, true]
                .map(|right| Dongle::new(HardwareAes, key.matrix(&HardwareAes, right), seed)),
            frame: Frame::EMPTY,
            reply: Frame::EMPTY,
            is_replying: false,
        }
    }

    fn listen(&mut self) {
        radio::stop();
        radio::tune(hopping::position().channel);
        // SAFETY: the receiver is static and it only reads the frame when the radio is done.
        unsafe { radio::listen(&mut self.frame) };
    }

    /// Handles the end of a received frame or of our reply.
    fn finish_frame(&mut self) {
        let position = hopping::position();
        if !mem::take(&mut self.is_replying) && radio::is_valid() {
            let right = self.frame.take_right();
            let now_us = Instant::now().as_micros();
            let suspended = crate::usb::IS_ASLEEP.load(Ordering::Relaxed);
            let status = Status {
                leds: (LEDS.load(Ordering::Relaxed) & 31)
                    | CONFIG.load(Ordering::Acquire)
                    | if suspended { HOST_SUSPENDED } else { 0 },
                position,
            };
            let command = COMMAND.load(Ordering::Acquire);
            let question = if right {
                None
            } else if command & CONTROL != 0 {
                Some(Message {
                    id: command,
                    data: [0; 32],
                })
            } else {
                QUESTIONS.lock(|questions| questions.borrow().waiting(now_us))
            };
            let room = REPORTS.free_capacity() >= 2;
            let (handled, reset) = if right {
                (
                    self.left.handle_right(
                        &mut self.links[1],
                        &mut self.frame,
                        status,
                        room,
                        now_us,
                        self.address,
                    ),
                    false,
                )
            } else {
                self.left.handle(
                    &mut self.links[0],
                    &self.frame,
                    status,
                    room,
                    question,
                    now_us,
                )
            };
            if let Some(reply) = handled.reply {
                self.reply = reply;
                self.is_replying = true;
                // SAFETY: the receiver is static and it doesn't touch the reply until it is sent.
                unsafe { radio::send(&self.reply) };
            }
            if reset {
                CONFIG.store(REQUEST_CONFIG, Ordering::Release);
                COMMAND.store(0, Ordering::Release);
                let _ = REPORTS.try_send(Input::Reset);
            }
            if let Some(received) = handled.received {
                // There is room, it was checked above and nobody else sends.
                let _ = REPORTS.try_send(Input::Keys(right, received));
            }
            if let Some(answer) = handled.answer.filter(|_| !right) {
                if answer.id & INTERNAL != 0 {
                    if answer.id & CONTROL != 0 {
                        let _ = COMMAND.compare_exchange(
                            answer.id,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    } else {
                        if totem_link::matrix::starts_snapshot(&answer) {
                            CONFIG.store(REQUEST_CONFIG, Ordering::Release);
                        }
                        let _ = REPORTS.try_send(Input::Config(answer));
                    }
                    return;
                }
                let answer =
                    QUESTIONS.lock(|questions| questions.borrow_mut().answer(&answer, now_us));
                if let Some(answer) = answer {
                    ANSWER.signal(answer);
                }
            }
        }
        if !self.is_replying {
            self.listen();
        }
    }
}

/// TIMER3 counts the microseconds of the hopping cycle and interrupts at every hop.
mod hopping {
    use super::*;

    const TIMER: pac::timer::Timer = pac::TIMER3;
    const NOW: usize = CHANNELS.len();

    pub fn start() {
        TIMER.mode().write(|w| w.set_mode(vals::Mode::TIMER));
        TIMER
            .bitmode()
            .write(|w| w.set_bitmode(vals::Bitmode::_32BIT));
        // 16 MHz / 2^4
        TIMER.prescaler().write(|w| w.set_prescaler(4));

        let mut hops = regs::Int(0);
        for hop in 0..CHANNELS.len() {
            TIMER.cc(hop).write_value((hop as u32 + 1) * DWELL_US);
            hops.set_compare(hop, true);
        }
        TIMER.intenset().write_value(hops);
        // The last hop goes back to the first channel.
        TIMER
            .shorts()
            .write(|w| w.set_compare_clear(CHANNELS.len() - 1, true));
        TIMER.tasks_clear().write_value(1);
        TIMER.tasks_start().write_value(1);
    }

    pub fn position() -> Position {
        TIMER.tasks_capture(NOW).write_value(1);
        Position::at(TIMER.cc(NOW).read())
    }

    /// Whether there was a hop since the last call.
    pub fn take_event() -> bool {
        let mut has_hopped = false;
        for hop in 0..CHANNELS.len() {
            if TIMER.events_compare(hop).read() != 0 {
                TIMER.events_compare(hop).write_value(0);
                // Make sure that the interrupt is gone before its handler returns.
                let _ = TIMER.events_compare(hop).read();
                has_hopped = true;
            }
        }
        has_hopped
    }
}

/// The ECB peripheral. Only the radio uses it, first during the start and then in interrupts.
struct HardwareAes;

impl Aes128 for HardwareAes {
    fn encrypt(&self, key: &[u8; 16], block: &mut [u8; 16]) {
        #[repr(C)]
        struct Data {
            key: [u8; 16],
            input: [u8; 16],
            output: [u8; 16],
        }

        let mut data = Data {
            key: *key,
            input: *block,
            output: [0; 16],
        };
        pac::ECB.ecbdataptr().write_value(&raw mut data as u32);
        pac::ECB.events_endecb().write_value(0);
        compiler_fence(Ordering::SeqCst);
        pac::ECB.tasks_startecb().write_value(1);
        while pac::ECB.events_endecb().read() == 0 {}
        compiler_fence(Ordering::SeqCst);
        // SAFETY: it is a valid array. The compiler doesn't know that the hardware wrote it.
        *block = unsafe { (&raw const data.output).read_volatile() };
    }
}
