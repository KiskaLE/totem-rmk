//! Delivers the reports of the keyboard to a USB dongle over its own 2.4 GHz link and answers
//! the questions that Vial has on the other side.

mod radio;

use core::future::{pending, Future};

use embassy_futures::select::{select, select3, Either, Either3};
use embassy_time::{Duration, Instant, Timer};
use nrf_sdc::mpsl::MultiprotocolServiceLayer;
use rand_chacha::ChaCha12Rng;
use rand_core::SeedableRng;
use rmk::channel::LED_SIGNAL;
use rmk::dongle::vial::{self, ANSWER, QUESTION};
use rmk::dongle::{DongleCommand, DONGLE_CHANNEL};
use rmk::hid::Report as HidReport;
use rmk::input_device::battery::battery_reports;
use rmk::types::led_indicator::LedIndicator;
use totem_link::vial::Message;
use totem_link::{Address, Aes128, Battery, Held, Key, Keyboard, Kind, Report};

use self::radio::Slots;

const KEY: Key = Key::from_hex(include_str!("../../dongle.key"));

/// How often to repeat what is held down. The dongle releases everything if it doesn't
/// hear from the keyboard for a while.
const REPEAT_INTERVAL: Duration = Duration::from_millis(100);
/// The same if there is no dongle.
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// How long to stay ready for the next report.
const REST_DELAY: Duration = Duration::from_secs(2);

enum Event {
    Command(DongleCommand),
    /// RMK has answered Vial.
    Answer(vial::Message),
    /// It is time to repeat what is held down.
    Repeat,
    /// It is time to ask the dongle whether Vial wants something.
    Poll,
    /// Nothing has happened for a while.
    Rest,
}

pub struct DongleLink<F> {
    setup: Option<F>,
    keyboard: Keyboard<HardwareAes>,
    slots: Slots,
    held: Held,
    /// When the last report was sent.
    reported: Instant,
    /// When to stop being ready for more.
    rest: Instant,
    was_connected: bool,
    leds: u8,
}

impl<F, T, E> DongleLink<F>
where
    F: Future<Output = Result<T, E>>,
{
    /// The `setup` runs before anything else. It has to make sure that Bluetooth doesn't
    /// keep the radio for itself all the time.
    pub fn new(
        mpsl: &'static MultiprotocolServiceLayer<'static>,
        random: &mut ChaCha12Rng,
        setup: F,
    ) -> Self {
        let aes = HardwareAes(mpsl);
        let address = Address::new(&aes, &KEY);
        let random = defmt::unwrap!(ChaCha12Rng::from_rng(random).ok());
        Self {
            setup: Some(setup),
            keyboard: Keyboard::new(aes, KEY),
            slots: Slots::new(mpsl, address, random),
            held: Held::default(),
            reported: Instant::MIN,
            rest: Instant::MIN,
            was_connected: false,
            leds: 0,
        }
    }

    pub async fn polling_loop(&mut self) {
        if let Some(setup) = self.setup.take() {
            if setup.await.is_err() {
                defmt::error!("Bluetooth didn't accept its new limits, the dongle may be slow");
            }
        }
        loop {
            match self.next_event().await {
                Event::Command(DongleCommand::Report(report)) => {
                    let report = convert(report);
                    self.held.update(&report);
                    // Without the dongle, only the last report is worth trying.
                    if self.keyboard.is_connected() || DONGLE_CHANNEL.is_empty() {
                        self.deliver(&report).await;
                    }
                }
                Event::Command(DongleCommand::Stop) => {
                    for release in core::mem::take(&mut self.held).releases() {
                        self.deliver(&release).await;
                    }
                    self.keyboard.stop_polling();
                }
                Event::Answer(vial::Message { id, data }) => {
                    self.keyboard.answer(Message { id, data });
                }
                Event::Repeat => {
                    for report in self.held.reports() {
                        self.deliver(&report).await;
                    }
                }
                Event::Poll => self.poll().await,
                Event::Rest => self.slots.rest().await,
            }
        }
    }

    async fn next_event(&self) -> Event {
        let interval = if self.keyboard.is_connected() {
            REPEAT_INTERVAL
        } else {
            RETRY_INTERVAL
        };
        let repeat = (!self.held.is_empty()).then_some((self.reported + interval, Event::Repeat));
        let poll = self.keyboard.next_poll_us();
        let poll = poll.map(|at_us| (Instant::from_micros(at_us), Event::Poll));
        let rest = (!self.slots.is_resting()).then_some((self.rest, Event::Rest));
        let next = [repeat, poll, rest]
            .into_iter()
            .flatten()
            .min_by_key(|(at, _)| *at);
        let timeout = async {
            match next {
                Some((at, event)) => {
                    Timer::at(at).await;
                    event
                }
                None => pending().await,
            }
        };

        // If more of them are ready, the first one wins.
        match select3(DONGLE_CHANNEL.receive(), ANSWER.wait(), timeout).await {
            Either3::First(command) => Event::Command(command),
            Either3::Second(answer) => Event::Answer(answer),
            Either3::Third(event) => event,
        }
    }

    async fn deliver(&mut self, report: &Report) {
        let [left, right] = battery_reports();
        self.keyboard.set_battery(Battery { left, right });
        self.keyboard.deliver(&mut self.slots, report).await;
        self.reported = Instant::now();
        self.rest = self.reported + REST_DELAY;
        self.pass_on_changes();
    }

    async fn poll(&mut self) {
        // It must not delay reports.
        let poll = self.keyboard.poll(&mut self.slots);
        if let Either::Second(Some(question)) =
            select(DONGLE_CHANNEL.ready_to_receive(), poll).await
        {
            let Message { id, data } = question;
            QUESTION.signal(vial::Message { id, data });
            self.rest = Instant::now() + REST_DELAY;
        }
        self.pass_on_changes();
    }

    fn pass_on_changes(&mut self) {
        let is_connected = self.keyboard.is_connected();
        if is_connected != self.was_connected {
            self.was_connected = is_connected;
            defmt::info!("Dongle connected: {}", is_connected);
        }
        if self.keyboard.leds() != self.leds {
            self.leds = self.keyboard.leds();
            LED_SIGNAL.signal(LedIndicator::from_bits(self.leds));
        }
    }
}

fn convert(report: HidReport) -> Report {
    let mut data = [0; 8];
    let kind = match report {
        HidReport::KeyboardReport(report) => {
            data[0] = report.modifier;
            data[2..].copy_from_slice(&report.keycodes);
            Kind::Keyboard
        }
        HidReport::MouseReport(report) => {
            data[0] = report.buttons;
            let movement = [report.x, report.y, report.wheel, report.pan];
            data[1..5].copy_from_slice(&movement.map(|distance| distance as u8));
            Kind::Mouse
        }
        HidReport::MediaKeyboardReport(report) => {
            data[..2].copy_from_slice(&report.usage_id.to_le_bytes());
            Kind::Media
        }
        HidReport::SystemControlReport(report) => {
            data[0] = report.usage_id;
            Kind::System
        }
    };
    Report { kind, data }
}

struct HardwareAes(&'static MultiprotocolServiceLayer<'static>);

impl Aes128 for HardwareAes {
    fn encrypt(&self, key: &[u8; 16], block: &mut [u8; 16]) {
        let input = *block;
        defmt::unwrap!(self.0.ecb_block_encrypt(key, &input, block).ok());
    }
}
