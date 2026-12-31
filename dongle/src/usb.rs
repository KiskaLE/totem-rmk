//! USB side of the dongle. The computer sees a keyboard, a mouse, media and system keys.
//! It can also ask for the battery of the keyboard and change its keymap with Vial.

use core::cell::Cell;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::Spawner;
use embassy_futures::select::{select, Either};
use embassy_nrf::interrupt::{self, InterruptExt, Priority};
use embassy_nrf::peripherals::USBD;
use embassy_nrf::usb::vbus_detect::{self, HardwareVbusDetect};
use embassy_nrf::{bind_interrupts, pac, Peri};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::blocking_mutex::CriticalSectionMutex;
use embassy_sync::signal::Signal;
use embassy_time::{with_timeout, Duration, Instant, Timer};
use embassy_usb::class::hid::{HidReaderWriter, HidWriter, ReportId, RequestHandler, State};
use embassy_usb::control::OutResponse;
use embassy_usb::{Builder, Handler, UsbDevice};
use heapless::String;
use static_cell::StaticCell;
use totem_link::{Battery, Held, Kind, Report};
use usbd_hid::descriptor::{
    KeyboardReport, MediaKeyboardReport, MouseReport, SerializedDescriptor, SystemControlReport,
};

use crate::radio::{ask, ANSWER, LEDS, REPORTS};

bind_interrupts!(struct Irqs {
    CLOCK_POWER => vbus_detect::InterruptHandler;
    USBD => embassy_nrf::usb::InterruptHandler<USBD>;
});

type Driver = embassy_nrf::usb::Driver<'static, HardwareVbusDetect>;

const MAX_REPORT: usize = 8;
const VIAL_MESSAGE: usize = 32;

/// Vial only shows devices with this in their serial number.
const VIAL_SERIAL: &str = "vial:f64c2b3c";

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

/// How long an answer for Vial may wait until the computer fetches the previous one.
const VIAL_TIMEOUT: Duration = Duration::from_millis(50);

/// A feature report for `tray/TotemTray.cs`: the left half and the right half in percent (255 if
/// it is unknown) and how many minutes ago it came (2 bytes), then
/// millivolts and age in seconds (two little-endian u16s per side).
const BATTERY_DESCRIPTOR: &[u8] = &[
    0x06, 0xBA, 0xFF, // Usage Page (Vendor Defined)
    0x09, 0x01, // Usage (1)
    0xA1, 0x01, // Collection (Application)
    0x09, 0x02, //   Usage (2)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x0C, //   Report Count (12)
    0xB1, 0x02, //   Feature (Data, Variable, Absolute)
    0xC0, // End Collection
];

/// Vial looks for this usage page and usage.
const VIAL_DESCRIPTOR: &[u8] = &[
    0x06, 0x60, 0xFF, // Usage Page (Vendor Defined)
    0x09, 0x61, // Usage (0x61)
    0xA1, 0x01, // Collection (Application)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x20, //   Report Count (32)
    0x09, 0x62, //   Usage (0x62)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x09, 0x63, //   Usage (0x63)
    0x91, 0x02, //   Output (Data, Variable, Absolute)
    0xC0, // End Collection
];

#[derive(Clone, Copy)]
struct Sample {
    level: u8,
    mv: u16,
    age: u16,
    received: Instant,
}

static BATTERY: CriticalSectionMutex<Cell<[Option<Sample>; 2]>> =
    CriticalSectionMutex::new(Cell::new([None; 2]));

pub fn update_battery(battery: Battery, readings: [(u16, u16); 2]) {
    let received = Instant::now();
    BATTERY.lock(|last| {
        let mut samples = last.get();
        for (i, level) in [battery.left, battery.right].into_iter().enumerate() {
            let Some(level) = level else { continue };
            let (mv, age) = readings[i];
            // The left may relay an older right-hand measurement over BLE.
            if let Some(old) = samples[i] {
                if old.mv != 0
                    && (mv == 0 || age as u64 > old.age as u64 + old.received.elapsed().as_secs())
                {
                    continue;
                }
            }
            samples[i] = Some(Sample {
                level,
                mv,
                age,
                received,
            });
        }
        last.set(samples);
    });
}

pub(crate) static IS_ASLEEP: AtomicBool = AtomicBool::new(false);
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
    config.serial_number = Some(serial_number());
    config.max_power = 100;
    config.supports_remote_wakeup = true;

    static CONFIG_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESCRIPTOR: StaticCell<[u8; 16]> = StaticCell::new();
    static CONTROL_BUFFER: StaticCell<[u8; 64]> = StaticCell::new();
    static EVENTS: StaticCell<Events> = StaticCell::new();
    static KEYBOARD_EVENTS: StaticCell<Events> = StaticCell::new();
    static BATTERY_EVENTS: StaticCell<BatteryEvents> = StaticCell::new();
    static STATES: StaticCell<[State; Kind::ALL.len() + 2]> = StaticCell::new();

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
        .init([const { State::new() }; Kind::ALL.len() + 2])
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
    // HID requires the endpoint, but nothing is ever sent over it.
    let config = embassy_usb::class::hid::Config {
        report_descriptor: BATTERY_DESCRIPTOR,
        request_handler: Some(BATTERY_EVENTS.init(BatteryEvents)),
        poll_ms: 255,
        max_packet_size: MAX_REPORT as u16,
    };
    HidWriter::<_, MAX_REPORT>::new(&mut builder, states.next().unwrap(), config);
    let config = embassy_usb::class::hid::Config {
        report_descriptor: VIAL_DESCRIPTOR,
        request_handler: None,
        poll_ms: 1,
        max_packet_size: VIAL_MESSAGE as u16,
    };
    let vial = HidReaderWriter::new(&mut builder, states.next().unwrap(), config);

    spawner.must_spawn(run(builder.build()));
    spawner.must_spawn(run_vial(vial));
    Computer {
        writers,
        held: Held::default(),
    }
}

/// The second part tells the dongles apart.
fn serial_number() -> &'static str {
    static SERIAL_NUMBER: StaticCell<String<24>> = StaticCell::new();
    let serial_number = SERIAL_NUMBER.init(String::new());
    let chip = pac::FICR.deviceid(0).read();
    // There is enough space.
    let _ = write!(serial_number, "{VIAL_SERIAL}:{chip:08x}");
    serial_number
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

/// Passes the messages of Vial on.
#[embassy_executor::task]
async fn run_vial(interface: HidReaderWriter<'static, Driver, VIAL_MESSAGE, VIAL_MESSAGE>) {
    let (mut reader, mut writer) = interface.split();
    loop {
        let mut question = [0; VIAL_MESSAGE];
        let answer = match select(reader.read(&mut question), ANSWER.wait()).await {
            Either::First(Ok(_)) => ask(question),
            Either::First(Err(_)) => {
                // The computer isn't connected.
                reader.ready().await;
                ANSWER.reset();
                None
            }
            Either::Second(answer) => Some(answer),
        };
        match answer {
            // USB can't be used at all while the computer sleeps. Vial will ask again.
            Some(answer) if !IS_ASLEEP.load(Ordering::Relaxed) => {
                // Vial may have been closed in the meantime.
                let _ = with_timeout(VIAL_TIMEOUT, writer.write(&answer)).await;
            }
            _ => {}
        }
    }
}

impl Computer {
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

struct BatteryEvents;

impl RequestHandler for BatteryEvents {
    fn get_report(&mut self, id: ReportId, report: &mut [u8]) -> Option<usize> {
        if id != ReportId::Feature(0) {
            return None;
        }
        let report = report.get_mut(..12)?;
        report.fill(0);
        report[..2].fill(255);
        let mut minutes = u16::MAX;
        for (i, sample) in BATTERY.lock(Cell::get).into_iter().enumerate() {
            let Some(sample) = sample else { continue };
            let elapsed = sample.received.elapsed().as_secs();
            minutes = minutes.min(u16::try_from(elapsed / 60).unwrap_or(u16::MAX));
            let age = u16::try_from(elapsed + sample.age as u64).unwrap_or(u16::MAX);
            report[i] = sample.level;
            let offset = 4 + 4 * i;
            report[offset..offset + 2].copy_from_slice(&sample.mv.to_le_bytes());
            report[offset + 2..offset + 4].copy_from_slice(&age.to_le_bytes());
        }
        report[2..4].copy_from_slice(&minutes.to_le_bytes());
        Some(12)
    }
}
