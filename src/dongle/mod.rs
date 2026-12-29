//! Matrix sender shared by both halves. Only the left serves configuration and Vial.
mod radio;
use self::radio::Slots;
use core::future::{pending, Future};
use embassy_futures::select::{select, select4, Either, Either4};
use embassy_time::{Duration, Instant, Timer};
use nrf_sdc::mpsl::MultiprotocolServiceLayer;
use rand_chacha::ChaCha12Rng;
use rand_core::SeedableRng;
use rmk::{
    channel::LED_SIGNAL,
    dongle::{
        self,
        vial::{self, ANSWER, QUESTION},
        DongleCommand, Snapshot, DONGLE_CHANNEL, SNAPSHOT,
    },
    input_device::battery::{battery_reports, Estimate},
    types::led_indicator::LedIndicator,
};
use totem_link::{
    matrix::{self, Matrix, CONTROL, INTERNAL, REQUEST_CONFIG},
    vial::Message,
    Address, Aes128, Battery, Key, Keyboard,
};

const KEY: Key = Key::from_hex(include_str!("../../dongle.key"));

// Keep the fast slot path through a typing burst. Background polls alone
// must not keep the high-frequency clock on between heartbeats.
const TYPING_WINDOW: Duration = Duration::from_millis(250);
const BACKGROUND_WINDOW: Duration = Duration::from_millis(15);

enum Event {
    Command(DongleCommand),
    Answer(vial::Message),
    Config(Snapshot),
    Repeat,
    Poll,
    Rest,
}

pub struct DongleLink<F> {
    setup: Option<F>,
    keyboard: Keyboard<HardwareAes>,
    slots: Slots,
    right: bool,
    held: Matrix,
    snapshot: Option<Snapshot>,
    repeat: Instant,
    check: Instant,
    rest: Instant,
    last_control: Option<u32>,
    battery: Estimate,
    level: Option<u8>,
}

impl<F, T, E> DongleLink<F>
where
    F: Future<Output = Result<T, E>>,
{
    pub fn new(
        mpsl: &'static MultiprotocolServiceLayer<'static>,
        random: &mut ChaCha12Rng,
        setup: F,
        right: bool,
    ) -> Self {
        let aes = HardwareAes(mpsl);
        let address = Address::new(&aes, &KEY);
        let random = defmt::unwrap!(ChaCha12Rng::from_rng(random).ok());
        Self {
            setup: Some(setup),
            keyboard: Keyboard::matrix(aes, KEY, right),
            slots: Slots::new(mpsl, address, random),
            right,
            held: Matrix::default(),
            snapshot: None,
            repeat: Instant::MAX,
            check: Instant::MAX,
            rest: Instant::MIN,
            last_control: None,
            battery: Estimate::default(),
            level: None,
        }
    }

    pub async fn polling_loop(&mut self) {
        if let Some(setup) = self.setup.take() {
            if setup.await.is_err() {
                defmt::warn!("BLE event length unchanged");
            }
        }
        loop {
            let event = self.next().await;
            let check_config = matches!(
                event,
                Event::Poll | Event::Repeat | Event::Command(DongleCommand::Key(_))
            );
            match event {
                Event::Command(DongleCommand::Stop) => {
                    if self.held != Matrix::default() {
                        self.held = Matrix::default();
                        self.send().await;
                    }
                    self.snapshot = None;
                    self.last_control = None;
                    self.check = Instant::MAX;
                    self.repeat = Instant::MAX;
                    self.keyboard.stop_polling();
                    self.rest = Instant::MIN;
                    self.slots.rest().await;
                    continue;
                }
                Event::Command(DongleCommand::Key(event)) => {
                    if let Some((row, col, pressed)) = event.matrix_key() {
                        self.held.set(row, col, pressed);
                        self.send().await;
                        self.rest = Instant::now() + TYPING_WINDOW;
                    }
                }
                Event::Command(DongleCommand::Probe) => {
                    if self.snapshot.is_some() && self.check == Instant::MAX {
                        self.sync().await;
                    }
                }
                Event::Command(DongleCommand::Battery(sample)) => {
                    // Same XIAO divider as keyboard.toml. Filter once per ADC reading.
                    self.level =
                        Some(
                            self.battery
                                .report(sample, 510, 1510, Instant::now().as_secs()),
                        );
                    continue;
                }
                Event::Config(config) => {
                    self.snapshot = Some(config);
                    self.sync().await;
                }
                Event::Repeat => self.send().await,
                Event::Answer(vial::Message { id, data }) => {
                    if self.snapshot.is_some() {
                        self.keyboard.answer(Message { id, data });
                    }
                }
                Event::Poll => {
                    // A key must not wait through retries of a background poll.
                    // poll() retains any unsent Vial answer across cancellation.
                    let result = select(
                        DONGLE_CHANNEL.ready_to_receive(),
                        self.keyboard.poll(&mut self.slots),
                    )
                    .await;
                    let Either::Second(question) = result else {
                        continue;
                    };
                    if let Some(q) = question {
                        if q.id & (INTERNAL | CONTROL) == (INTERNAL | CONTROL) {
                            // Confirm before a profile switch stops this transport.
                            if self.keyboard.send_chunk(&mut self.slots, &q).await
                                && self.last_control != Some(q.id)
                            {
                                self.last_control = Some(q.id);
                                rmk::mirror::CONTROL.signal(q.id as u8);
                            }
                        } else if q.id & INTERNAL == 0 {
                            QUESTION.signal(vial::Message {
                                id: q.id,
                                data: q.data,
                            });
                        }
                    }
                    self.check = Instant::now() + Duration::from_secs(1);
                }
                Event::Rest => {
                    self.slots.rest().await;
                    continue;
                }
            }
            if !self.right && self.snapshot.is_some() {
                if !self.keyboard.is_connected() {
                    dongle::READY.signal(false);
                    self.check = Instant::MAX;
                    self.held = Matrix::default();
                    self.repeat = Instant::MAX;
                } else {
                    if check_config && self.keyboard.leds() & REQUEST_CONFIG != 0 {
                        self.sync().await;
                    }
                    LED_SIGNAL.signal(LedIndicator::from_bits(self.keyboard.leds() & 31));
                }
            }
            self.rest = self.rest.max(Instant::now() + BACKGROUND_WINDOW);
        }
    }

    async fn sync(&mut self) {
        let Some(config) = self.snapshot.as_ref() else {
            return;
        };
        for chunk in matrix::chunks(&config.bytes[..config.len]) {
            if !self.keyboard.send_chunk(&mut self.slots, &chunk).await {
                dongle::READY.signal(false);
                self.check = Instant::MAX;
                return;
            }
        }
        // The last frame is acknowledged in the ISR before the main loop
        // can decode the map. Wait for the receiver to confirm installation.
        for _ in 0..5 {
            Timer::after_millis(3).await;
            if !self
                .keyboard
                .deliver(&mut self.slots, &self.held.report())
                .await
            {
                break;
            }
            if self.keyboard.leds() & REQUEST_CONFIG == 0 {
                dongle::READY.signal(true);
                self.check = Instant::now() + Duration::from_secs(1);
                return;
            }
        }
        dongle::READY.signal(false);
        self.check = Instant::now() + Duration::from_secs(1);
    }

    async fn send(&mut self) {
        let battery = if self.right {
            Battery {
                left: None,
                right: self.level,
            }
        } else {
            let [left, right] = battery_reports();
            Battery { left, right }
        };
        self.keyboard.set_battery(battery);
        self.keyboard
            .deliver(&mut self.slots, &self.held.report())
            .await;
        self.repeat = if self.held == Matrix::default() {
            Instant::MAX
        } else {
            Instant::now()
                + Duration::from_millis(if self.keyboard.is_connected() {
                    100
                } else {
                    1000
                })
        };
    }

    async fn next(&self) -> Event {
        let poll = self
            .keyboard
            .next_poll_us()
            .map(Instant::from_micros)
            .unwrap_or(Instant::MAX)
            .min(self.check);
        let rest = if self.slots.is_resting() {
            Instant::MAX
        } else {
            self.rest
        };
        let deadline = self.repeat.min(poll).min(rest);
        let timeout = async {
            if deadline == Instant::MAX {
                pending::<()>().await;
            }
            Timer::at(deadline).await;
            if deadline == self.repeat {
                Event::Repeat
            } else if deadline == poll {
                Event::Poll
            } else {
                Event::Rest
            }
        };
        match select4(
            DONGLE_CHANNEL.receive(),
            SNAPSHOT.wait(),
            ANSWER.wait(),
            timeout,
        )
        .await
        {
            Either4::First(c) => Event::Command(c),
            Either4::Second(s) => Event::Config(s),
            Either4::Third(a) => Event::Answer(a),
            Either4::Fourth(e) => e,
        }
    }
}

struct HardwareAes(&'static MultiprotocolServiceLayer<'static>);

impl Aes128 for HardwareAes {
    fn encrypt(&self, key: &[u8; 16], block: &mut [u8; 16]) {
        let input = *block;
        defmt::unwrap!(self.0.ecb_block_encrypt(key, &input, block).ok());
    }
}
