//! Gives the link the radio in the gaps between the Bluetooth events.

use core::cell::UnsafeCell;
use core::future::poll_fn;
use core::ptr;
use core::sync::atomic::{AtomicU8, Ordering};
use core::task::Poll;

use embassy_nrf::interrupt::{self, InterruptExt};
use embassy_nrf::pac::timer::regs;
use embassy_nrf::pac::TIMER0;
use embassy_sync::waitqueue::AtomicWaker;
use embassy_time::{Instant, Timer};
use nrf_sdc::mpsl::{raw, Hfclk, MultiprotocolServiceLayer, RetVal};
use rand_chacha::ChaCha12Rng;
use rand_core::RngCore;
use totem_link::keyboard::Radio;
use totem_link::slot::{Exchange, Step, SLOT_US};
use totem_link::{radio, Address};

type Action = raw::mpsl_timeslot_signal_return_param_t;

/// The radio needs the crystal oscillator, so MPSL starts it before the slot.
static REQUEST: raw::mpsl_timeslot_request_t =
    request(raw::MPSL_TIMESLOT_HFCLK_CFG_XTAL_GUARANTEED);
/// Saves more than a millisecond, but the oscillator already has to be running.
static FAST_REQUEST: raw::mpsl_timeslot_request_t =
    request(raw::MPSL_TIMESLOT_HFCLK_CFG_NO_GUARANTEE);

const fn request(hfclk: u32) -> raw::mpsl_timeslot_request_t {
    raw::mpsl_timeslot_request_t {
        request_type: raw::MPSL_TIMESLOT_REQ_TYPE_EARLIEST as u8,
        params: raw::mpsl_timeslot_request_t__bindgen_ty_1 {
            earliest: raw::mpsl_timeslot_request_earliest_t {
                hfclk: hfclk as u8,
                // Slots with the normal priority give way even to the search for the other half.
                priority: raw::MPSL_TIMESLOT_PRIORITY_HIGH as u8,
                length_us: SLOT_US,
                timeout_us: 20_000,
            },
        },
    }
}

/// Shared with the signal handler.
struct Shared<T>(UnsafeCell<T>);

// SAFETY: every access to a shared value explains why nobody else uses it.
unsafe impl<T> Sync for Shared<T> {}

/// Belongs to the task or to the signal handler, depending on `PHASE`.
static SLOT: Shared<Option<Slot>> = Shared(UnsafeCell::new(None));

/// Belongs to the signal handler. MPSL reads it after the handler returns.
static ACTION: Shared<Action> = Shared(UnsafeCell::new(action(
    raw::MPSL_TIMESLOT_SIGNAL_ACTION_NONE,
    0,
)));

static PHASE: AtomicU8 = AtomicU8::new(NO_SLOT);
static PHASE_CHANGED: AtomicWaker = AtomicWaker::new();

// In these phases `SLOT` belongs to the task.
const NO_SLOT: u8 = 0;
const DONE: u8 = 1;
// In these phases it belongs to the signal handler.
const REQUESTED: u8 = 2;
/// The slot is over, but MPSL doesn't accept another request yet.
const ENDED: u8 = 3;

pub struct Slots {
    mpsl: &'static MultiprotocolServiceLayer<'static>,
    /// Keeps the crystal oscillator running.
    crystal: Option<Hfclk>,
    session: u8,
    address: Address,
    random: ChaCha12Rng,
}

impl Slots {
    /// Panics if it is called again.
    pub fn new(
        mpsl: &'static MultiprotocolServiceLayer<'static>,
        address: Address,
        random: ChaCha12Rng,
    ) -> Self {
        let mut session = 0;
        // SAFETY: MPSL is running and it will never stop.
        let status = unsafe { raw::mpsl_timeslot_session_open(Some(on_signal), &mut session) };
        defmt::unwrap!(RetVal::from(status).to_result(), "no free timeslot session");
        Self {
            mpsl,
            crystal: None,
            session,
            address,
            random,
        }
    }

    /// Stops the crystal oscillator, which saves power but delays the next slot.
    pub async fn rest(&mut self) {
        // A running slot still needs it.
        self.wait().await;
        self.crystal = None;
    }

    pub fn is_resting(&self) -> bool {
        self.crystal.is_none()
    }

    fn is_crystal_running(&self) -> bool {
        let mut is_running = 0;
        // SAFETY: MPSL is running.
        let status = unsafe { raw::mpsl_clock_hfclk_is_running(&mut is_running) };
        RetVal::from(status).to_result().is_ok() && is_running != 0
    }

    /// Waits until `SLOT` belongs to the task.
    async fn wait(&self) -> u8 {
        poll_fn(|cx| {
            PHASE_CHANGED.register(cx.waker());
            match PHASE.load(Ordering::Acquire) {
                phase @ (NO_SLOT | DONE) => Poll::Ready(phase),
                _ => Poll::Pending,
            }
        })
        .await
    }
}

impl Radio for Slots {
    fn now_us(&self) -> u64 {
        Instant::now().as_micros()
    }

    async fn run(&mut self, exchange: Exchange) -> Option<Exchange> {
        // The previous slot can still be running if nobody waited for its end.
        self.wait().await;
        let request = if self.crystal.is_some() && self.is_crystal_running() {
            &FAST_REQUEST
        } else {
            &REQUEST
        };
        if self.crystal.is_none() {
            // There may be more to send soon.
            self.crystal = self.mpsl.request_hfclk().await.ok();
        }

        // SAFETY: `SLOT` belongs to the task and there is just one, because of `&mut self`.
        unsafe { *SLOT.0.get() = Some(Slot::new(self.address, exchange)) };
        PHASE.store(REQUESTED, Ordering::Release);

        // SAFETY: the session is open and the request is static.
        let status = unsafe { raw::mpsl_timeslot_request(self.session, request) };
        if RetVal::from(status).to_result().is_err() {
            PHASE.store(NO_SLOT, Ordering::Release);
        }

        if self.wait().await == DONE {
            // SAFETY: as above.
            return unsafe { (*SLOT.0.get()).take() }.map(|slot| slot.exchange);
        }
        // Leave some time to others before the next request.
        Timer::after_micros(500).await;
        None
    }

    fn random(&mut self) -> [u8; 8] {
        self.random.next_u64().to_le_bytes()
    }
}

/// Called by MPSL. All signals of a running slot come from interrupts with the highest
/// priority, the others come from the task of MPSL.
unsafe extern "C" fn on_signal(_session: u8, signal: u32) -> *mut Action {
    match signal {
        raw::MPSL_TIMESLOT_SIGNAL_BLOCKED | raw::MPSL_TIMESLOT_SIGNAL_CANCELLED => {
            PHASE.store(NO_SLOT, Ordering::Release);
            PHASE_CHANGED.wake();
            ptr::null_mut()
        }
        raw::MPSL_TIMESLOT_SIGNAL_SESSION_IDLE => {
            // It can also come late, when the next slot has already been requested.
            if PHASE.load(Ordering::Acquire) == ENDED {
                PHASE.store(DONE, Ordering::Release);
                PHASE_CHANGED.wake();
            }
            ptr::null_mut()
        }
        raw::MPSL_TIMESLOT_SIGNAL_SESSION_CLOSED | raw::MPSL_TIMESLOT_SIGNAL_OVERSTAYED => {
            ptr::null_mut()
        }
        _ => {
            // SAFETY: a slot is running, so both values belong to the signal handler. Its
            // interrupts have the same priority, they can't preempt each other.
            let (slot, next) = unsafe { (&mut *SLOT.0.get(), &mut *ACTION.0.get()) };
            *next = match slot {
                Some(slot) => slot.handle(signal),
                None => action(raw::MPSL_TIMESLOT_SIGNAL_ACTION_END, 0),
            };
            next
        }
    }
}

const fn action(code: u32, extend_us: u32) -> Action {
    Action {
        callback_action: code as u8,
        params: raw::mpsl_timeslot_signal_return_param_t__bindgen_ty_1 {
            extend: raw::mpsl_timeslot_signal_return_param_t__bindgen_ty_1__bindgen_ty_2 {
                length_us: extend_us,
            },
        },
    }
}

/// Runs an exchange during a slot.
struct Slot {
    address: Address,
    exchange: Exchange,
    is_sending: bool,
    extension_us: u32,
}

impl Slot {
    fn new(address: Address, exchange: Exchange) -> Self {
        Self {
            address,
            exchange,
            is_sending: false,
            extension_us: 0,
        }
    }

    fn handle(&mut self, signal: u32) -> Action {
        let now_us = timer::now_us();
        let step = match signal {
            raw::MPSL_TIMESLOT_SIGNAL_START => {
                radio::start_up(&self.address);
                // SAFETY: MPSL passes the interrupt on to us during the slot.
                unsafe { interrupt::RADIO.enable() };
                self.exchange.start(Instant::now().as_micros())
            }
            raw::MPSL_TIMESLOT_SIGNAL_RADIO | raw::MPSL_TIMESLOT_SIGNAL_TIMER0 => {
                if radio::take_done() {
                    timer::cancel(timer::REPLY);
                    if self.is_sending {
                        self.exchange.sent(now_us)
                    } else {
                        self.exchange.received(now_us, radio::is_valid())
                    }
                } else if timer::is_over(timer::END) {
                    Step::Finish
                } else if timer::is_over(timer::REPLY) {
                    timer::cancel(timer::REPLY);
                    self.exchange.timeout(now_us, radio::is_receiving())
                } else {
                    // The cause has been handled together with the previous signal.
                    return action(raw::MPSL_TIMESLOT_SIGNAL_ACTION_NONE, 0);
                }
            }
            raw::MPSL_TIMESLOT_SIGNAL_EXTEND_SUCCEEDED => {
                self.exchange.extended(now_us, Some(self.extension_us))
            }
            raw::MPSL_TIMESLOT_SIGNAL_EXTEND_FAILED => self.exchange.extended(now_us, None),
            _ => Step::Finish,
        };
        self.perform(step)
    }

    fn perform(&mut self, step: Step) -> Action {
        match step {
            Step::Send { channel } => {
                radio::stop();
                radio::tune(channel);
                timer::set(timer::END, self.exchange.cutoff_us());
                // SAFETY: the exchange doesn't move or change its request during the slot.
                unsafe { radio::send(self.exchange.request()) };
                self.is_sending = true;
            }
            Step::Listen { until_us } => {
                // SAFETY: the reply is only read after the radio is done with it.
                unsafe { radio::listen(self.exchange.reply_mut()) };
                self.is_sending = false;
                timer::set(timer::REPLY, until_us);
            }
            Step::KeepListening { until_us } => timer::set(timer::REPLY, until_us),
            Step::Extend { by_us } => {
                self.extension_us = by_us;
                return action(raw::MPSL_TIMESLOT_SIGNAL_ACTION_EXTEND, by_us);
            }
            Step::Finish => {
                radio::shut_down();
                // Bluetooth enables it again when it takes over the radio.
                interrupt::RADIO.disable();
                timer::cancel(timer::REPLY);
                timer::cancel(timer::END);
                PHASE.store(ENDED, Ordering::Release);
                return action(raw::MPSL_TIMESLOT_SIGNAL_ACTION_END, 0);
            }
        }
        action(raw::MPSL_TIMESLOT_SIGNAL_ACTION_NONE, 0)
    }
}

/// MPSL starts TIMER0 from zero with every slot. It counts microseconds.
mod timer {
    use super::*;

    /// Alarm for the end of the slot.
    pub const END: usize = 0;
    /// Alarm for a missing reply.
    pub const REPLY: usize = 1;
    const NOW: usize = 2;

    pub fn now_us() -> u32 {
        TIMER0.tasks_capture(NOW).write_value(1);
        TIMER0.cc(NOW).read()
    }

    pub fn set(alarm: usize, at_us: u32) {
        TIMER0.cc(alarm).write_value(at_us);
        TIMER0.events_compare(alarm).write_value(0);
        TIMER0.intenset().write_value(mask(alarm));
    }

    pub fn is_over(alarm: usize) -> bool {
        TIMER0.events_compare(alarm).read() != 0
    }

    pub fn cancel(alarm: usize) {
        TIMER0.intenclr().write_value(mask(alarm));
        TIMER0.events_compare(alarm).write_value(0);
        // Make sure that the interrupt is gone before its handler returns.
        let _ = TIMER0.events_compare(alarm).read();
    }

    fn mask(alarm: usize) -> regs::Int {
        let mut mask = regs::Int(0);
        mask.set_compare(alarm, true);
        mask
    }
}
