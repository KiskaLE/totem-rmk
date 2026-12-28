//! USB side of the dongle. The computer sees a keyboard, a mouse, media and system keys.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::Spawner;
use embassy_futures::select::{select, Either};
use embassy_nrf::interrupt::{self, InterruptExt, Priority};
use embassy_nrf::peripherals::USBD;
use embassy_nrf::usb::vbus_detect::{self, HardwareVbusDetect};
use embassy_nrf::{bind_interrupts, Peri};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{with_timeout, Duration, Timer};
use embassy_usb::class::hid::{HidWriter, ReportId, RequestHandler, State};
use embassy_usb::control::OutResponse;
use embassy_usb::{Builder, Handler, UsbDevice};
use static_cell::StaticCell;
use totem_link::{Held, Kind, Report};
use usbd_hid::descriptor::{
    KeyboardReport, MediaKeyboardReport, MouseReport, SerializedDescriptor, SystemControlReport,
};

use crate::radio::{LEDS, REPORTS};

bind_interrupts!(struct Irqs {
    CLOCK_POWER => vbus_detect::InterruptHandler;
    USBD => embassy_nrf::usb::InterruptHandler<USBD>;
});

type Driver = embassy_nrf::usb::Driver<'static, HardwareVbusDetect>;

const MAX_REPORT: usize = 8;

/// How long the computer may take to wake up.
const WAKE_UP_TIMEOUT: Duration = Duration::from_secs(3);

/// How long to wait until the computer fetches the previous report. It normally takes a
/// millisecond. Before the system starts, some computers only care about the keyboard.
const fn write_timeout(kind: Kind) -> Duration {
    match kind {
        Kind::Keyboard => WAKE_UP_TIMEOUT,
        _ => Duration::from_millis(50),
    }
}

static IS_ASLEEP: AtomicBool = AtomicBool::new(false);
static WAKE_UP: Signal<CriticalSectionRawMutex, ()> = Signal::new();

pub struct Computer {
    writers: [HidWriter<'static, Driver, MAX_REPORT>; Kind::ALL.len()],
    held: Held,
}

pub fn start(spawner: Spawner, usb: Peri<'static, USBD>) -> Computer {
    interrupt::USBD.set_priority(Priority::P3);
    interrupt::CLOCK_POWER.set_priority(Priority::P3);
    let driver = Driver::new(usb, Irqs, HardwareVbusDetect::new(Irqs));

    let mut config = embassy_usb::Config::new(0x4c4b, 0x4644);
    config.manufacturer = Some("Totem");
    config.product = Some("Totem Dongle");
    config.max_power = 100;
    config.supports_remote_wakeup = true;

    static CONFIG_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESCRIPTOR: StaticCell<[u8; 16]> = StaticCell::new();
    static CONTROL_BUFFER: StaticCell<[u8; 64]> = StaticCell::new();
    static EVENTS: StaticCell<Events> = StaticCell::new();
    static KEYBOARD_EVENTS: StaticCell<Events> = StaticCell::new();
    static STATES: StaticCell<[State; Kind::ALL.len()]> = StaticCell::new();

    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESCRIPTOR.init([0; 256]),
        BOS_DESCRIPTOR.init([0; 16]),
        &mut [],
        CONTROL_BUFFER.init([0; 64]),
    );
    builder.handler(EVENTS.init(Events));

    let mut states = STATES
        .init([const { State::new() }; Kind::ALL.len()])
        .iter_mut();
    let mut keyboard_events = Some(KEYBOARD_EVENTS.init(Events));
    let writers = Kind::ALL.map(|kind| {
        let config = embassy_usb::class::hid::Config {
            report_descriptor: match kind {
                Kind::Keyboard => KeyboardReport::desc(),
                Kind::Mouse => MouseReport::desc(),
                Kind::Media => MediaKeyboardReport::desc(),
                Kind::System => SystemControlReport::desc(),
            },
            request_handler: match kind {
                Kind::Keyboard => keyboard_events.take().map(|events| events as _),
                _ => None,
            },
            poll_ms: 1,
            max_packet_size: MAX_REPORT as u16,
        };
        HidWriter::new(&mut builder, states.next().unwrap(), config)
    });

    spawner.must_spawn(run(builder.build()));
    Computer {
        writers,
        held: Held::default(),
    }
}

#[embassy_executor::task]
async fn run(mut device: UsbDevice<'static, Driver>) {
    loop {
        device.run_until_suspend().await;
        // It must not be woken up by something that happened before it fell asleep.
        WAKE_UP.reset();
        if let Either::Second(()) = select(device.wait_resume(), WAKE_UP.wait()).await {
            // Fails if the computer doesn't want to be woken up.
            let _ = device.remote_wakeup().await;
        }
    }
}

impl Computer {
    /// What the computer believes to be held down.
    pub fn held(&self) -> &Held {
        &self.held
    }

    /// Passes a report on. It is dropped if the computer isn't interested.
    pub async fn send(&mut self, report: &Report) {
        if !self.held.is_changed_by(report) {
            return;
        }
        // USB can't be used at all while the computer sleeps.
        if IS_ASLEEP.load(Ordering::Relaxed) {
            if report.data == [0; 8] {
                // A release isn't a reason to wake it up. It will be sent later.
                return;
            }
            WAKE_UP.signal(());
            let awake = async {
                while IS_ASLEEP.load(Ordering::Relaxed) {
                    Timer::after_millis(5).await;
                }
            };
            if with_timeout(WAKE_UP_TIMEOUT, awake).await.is_err() {
                // Nobody wants to see it later.
                REPORTS.clear();
                return;
            }
        }

        let write = self.writers[report.kind as usize].write(&report.data[..report.kind.size()]);
        match with_timeout(write_timeout(report.kind), write).await {
            Ok(Ok(())) => self.held.update(report),
            // The connection was reset or it isn't ready yet, so nothing is held down.
            Ok(Err(_)) => self.held = Held::default(),
            Err(_) => {}
        }
    }
}

struct Events;

impl Handler for Events {
    fn reset(&mut self) {
        IS_ASLEEP.store(false, Ordering::Relaxed);
    }

    fn suspended(&mut self, suspended: bool) {
        IS_ASLEEP.store(suspended, Ordering::Relaxed);
    }
}

impl RequestHandler for Events {
    fn set_report(&mut self, _id: ReportId, data: &[u8]) -> OutResponse {
        if let [leds] = data {
            LEDS.store(*leds, Ordering::Relaxed);
        }
        OutResponse::Accepted
    }
}
