//! Runs the keyboard against dongles in simulated time.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::ptr;
use std::task::{Context, Poll, Waker};

use cipher::{BlockEncrypt, KeyInit};
use totem_link::dongle::Received;
use totem_link::frame::{airtime_us, Frame, Status, MAX_PAYLOAD};
use totem_link::hop::{Position, CHANNELS, CYCLE_US};
use totem_link::keyboard::Radio;
use totem_link::slot::{Exchange, Step, SLOT_US};
use totem_link::vial::{Message, Questions};
use totem_link::{Aes128, Battery, Dongle, Key, Keyboard, Kind, Report};

const KEY: Key = Key::new(*b"only for testing");

/// Ramp-up of the radio.
const RAMP_UP_US: u64 = 40;
/// Preamble and address, the receiver locks on to the frame after them.
const ADDRESS_US: u64 = 24;
/// How long the keyboard needs to react to an interrupt.
const REACTION_US: u64 = 5;
/// From a request for a slot to its earliest start, mostly waiting for the crystal.
const PREPARATION_US: u64 = 1_000;

struct Software;

impl Aes128 for Software {
    fn encrypt(&self, key: &[u8; 16], block: &mut [u8; 16]) {
        aes::Aes128::new(key.into()).encrypt_block(block.into());
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        // SplitMix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }
}

struct Receiver {
    address: [u8; 6],
    contact: totem_link::matrix::LeftContact,
    resets: usize,
    link: Dongle<Software>,
    right: Option<Dongle<Software>>,
    chunks: Vec<Message>,
    started_us: u64,
    /// From the end of a frame until the radio starts to ramp up for the reply.
    thinking_us: u64,
    room: bool,
    leds: u8,
    received: Vec<(u64, Received)>,
    questions: Questions,
    vial: Vial,
}

impl Receiver {
    fn new(seed: u8, started_us: u64) -> Self {
        Self {
            address: [seed; 6],
            link: Dongle::new(Software, KEY, [seed; 16]),
            contact: Default::default(),
            resets: 0,
            right: None,
            chunks: Vec::new(),
            started_us,
            thinking_us: 150,
            room: true,
            leds: 0,
            received: Vec::new(),
            questions: Questions::new(u32::from(seed) << 24),
            vial: Vial::default(),
        }
    }

    fn position(&self, at_us: u64) -> Position {
        Position::at(((at_us - self.started_us) % u64::from(CYCLE_US)) as u32)
    }

    fn reports(&self) -> Vec<Report> {
        self.received
            .iter()
            .map(|(_, received)| received.report)
            .collect()
    }
}

struct Air {
    now_us: u64,
    random: Random,
    dongles: Vec<Receiver>,
    /// Interval and length of the Bluetooth events.
    bluetooth_us: (u64, u64),
    /// Error of the slow clock of the keyboard.
    drift_ppm: i64,
    loss_percent: u64,
    jammed: Option<u8>,
    /// When something more important comes than the current exchange.
    interrupted_us: u64,
    recording: Vec<Frame>,
}

impl Air {
    fn new(seed: u64) -> Self {
        Self {
            now_us: 10_000_000,
            random: Random(seed),
            dongles: Vec::new(),
            bluetooth_us: (7_500, 2_500),
            drift_ppm: 0,
            loss_percent: 0,
            jammed: None,
            interrupted_us: u64::MAX,
            recording: Vec::new(),
        }
    }

    fn is_lost(&mut self, channel: u8) -> bool {
        self.jammed == Some(channel) || self.random.below(100) < self.loss_percent
    }

    /// Waits for a slot. Returns when Bluetooth needs the radio back.
    fn wait_for_slot(&mut self) -> u64 {
        self.now_us += PREPARATION_US;
        let (interval_us, length_us) = self.bluetooth_us;
        let phase_us = self.now_us % interval_us;
        let next_event_us = self.now_us - phase_us + interval_us;
        if phase_us < length_us {
            self.now_us += length_us - phase_us;
            next_event_us
        } else if phase_us + u64::from(SLOT_US) > interval_us {
            self.now_us = next_event_us + length_us;
            next_event_us + interval_us
        } else {
            next_event_us
        }
    }

    /// Sends a frame of the keyboard. Returns the reply and when it starts.
    fn send(&mut self, channel: u8, frame: &Frame) -> Option<(u64, Frame)> {
        self.recording.push(*frame);
        let locked_us = self.now_us + ADDRESS_US;
        self.now_us += u64::from(airtime_us(frame.payload().len()));

        let mut replies = Vec::new();
        for i in 0..self.dongles.len() {
            if self.is_lost(channel) {
                continue;
            }
            let dongle = &mut self.dongles[i];
            let position = dongle.position(locked_us);
            let has_just_hopped =
                u64::from(position.phase_us) < REACTION_US + RAMP_UP_US + ADDRESS_US;
            if position.channel != channel || has_just_hopped {
                continue;
            }
            let status = Status {
                leds: dongle.leds,
                position: dongle.position(self.now_us),
            };
            dongle.vial.run_until(self.now_us, &mut dongle.questions);
            let question = dongle.questions.waiting(self.now_us);
            let mut incoming = *frame;
            let handled = if incoming.take_right() {
                let Some(peer) = dongle.right.as_mut() else {
                    continue;
                };
                dongle.contact.handle_right(
                    peer,
                    &mut incoming,
                    status,
                    dongle.room,
                    self.now_us,
                    dongle.address,
                )
            } else if dongle.right.is_some() {
                let (handled, reset) = dongle.contact.handle(
                    &mut dongle.link,
                    &incoming,
                    status,
                    dongle.room,
                    question,
                    self.now_us,
                );
                if reset {
                    dongle.resets += 1;
                }
                handled
            } else {
                dongle.link.handle(&incoming, status, dongle.room, question)
            };
            dongle
                .received
                .extend(handled.received.map(|received| (self.now_us, received)));
            if let Some(answer) = handled.answer {
                if answer.id & totem_link::matrix::INTERNAL != 0 {
                    dongle.chunks.push(answer);
                }
                let answer = dongle.questions.answer(&answer, self.now_us);
                dongle.vial.receive(answer, self.now_us);
            }
            let reply_us = self.now_us + dongle.thinking_us + RAMP_UP_US;
            replies.extend(handled.reply.map(|reply| (reply_us, reply)));
        }
        // Two replies at once destroy each other.
        let reply = if replies.len() == 1 {
            replies.pop()
        } else {
            None
        };
        reply.filter(|_| !self.is_lost(channel))
    }
}

impl Radio for Air {
    fn now_us(&self) -> u64 {
        let now_us = self.now_us as i64;
        let ticks = (now_us + now_us * self.drift_ppm / 1_000_000) * 32_768 / 1_000_000;
        (ticks * 1_000_000 / 32_768) as u64
    }

    async fn run(&mut self, mut exchange: Exchange) -> Option<Exchange> {
        let bluetooth_us = self.wait_for_slot();
        let start_us = self.now_us;
        let mut end_us = start_us + u64::from(SLOT_US);
        let mut reply = None;
        let mut step = exchange.start(self.now_us());
        loop {
            let event_us = self.now_us;
            self.now_us += REACTION_US;
            step = match step {
                Step::Send { channel } => {
                    self.now_us += RAMP_UP_US;
                    reply = self.send(channel, exchange.request());
                    exchange.sent((self.now_us - start_us) as u32)
                }
                Step::Listen { until_us } | Step::KeepListening { until_us } => {
                    let until_us = start_us + u64::from(until_us);
                    let ready_us = event_us + REACTION_US + RAMP_UP_US;
                    let incoming = reply.filter(|(reply_us, _)| {
                        reply_us + ADDRESS_US <= until_us
                            && (*reply_us >= ready_us || matches!(step, Step::KeepListening { .. }))
                    });
                    match incoming {
                        Some((reply_us, frame))
                            if reply_us + u64::from(airtime_us(frame.payload().len()))
                                <= until_us =>
                        {
                            self.now_us = reply_us + u64::from(airtime_us(frame.payload().len()));
                            *exchange.reply_mut() = frame;
                            exchange.received((self.now_us - start_us) as u32, true)
                        }
                        _ => {
                            self.now_us = until_us;
                            exchange.timeout((self.now_us - start_us) as u32, incoming.is_some())
                        }
                    }
                }
                Step::Extend { by_us } => {
                    assert!(
                        event_us + 87 <= end_us,
                        "MPSL would refuse such a late extension"
                    );
                    assert!(by_us >= 200, "MPSL would refuse such a short extension");
                    let extended = end_us + u64::from(by_us) <= bluetooth_us;
                    if extended {
                        end_us += u64::from(by_us);
                    }
                    self.now_us += 25;
                    exchange.extended((self.now_us - start_us) as u32, extended.then_some(by_us))
                }
                Step::Finish => {
                    assert!(self.now_us + 50 <= end_us, "the slot was exceeded");
                    break;
                }
            };
            assert!(
                self.now_us <= start_us + u64::from(exchange.cutoff_us()),
                "{step:?} came too late"
            );
        }
        if self.now_us >= self.interrupted_us {
            // Whatever happened during the slot, nobody will know.
            std::future::pending::<()>().await;
        }
        Some(exchange)
    }

    fn random(&mut self) -> [u8; 8] {
        self.random.next().to_le_bytes()
    }
}

/// Time that a message spends on USB and in the system.
const USB_US: u64 = 1_000;

/// Does what Vial does. See `hid_send` in its source code.
#[derive(Default)]
struct Vial {
    is_open: bool,
    /// What to ask and how long it takes until the next question.
    script: VecDeque<([u8; 32], u64)>,
    /// When it asks or when it asked.
    asks_us: u64,
    is_reading: bool,
    attempts: u64,
    /// Answers that it hasn't read yet.
    inbox: VecDeque<(u64, [u8; 32])>,
    /// How long it waited for each answer.
    times: Vec<u64>,
}

impl Vial {
    const ATTEMPTS: u64 = 20;

    fn receive(&mut self, answer: Option<[u8; 32]>, now_us: u64) {
        // The system throws away what nobody reads.
        if self.is_open {
            self.inbox
                .extend(answer.map(|answer| (now_us + USB_US, answer)));
        }
    }

    fn run_until(&mut self, now_us: u64, questions: &mut Questions) {
        while let Some((question, thinking_us)) = self.script.front() {
            if !self.is_reading {
                if self.asks_us > now_us {
                    return;
                }
                self.attempts += 1;
                assert!(self.attempts <= Self::ATTEMPTS, "no answer");
                self.is_reading = true;
                let answer = questions.ask(*question, self.asks_us);
                self.receive(answer, self.asks_us);
                continue;
            }
            let timeout_us = self.asks_us + 500_000;
            match self.inbox.front() {
                Some(&(at_us, answer)) if at_us <= timeout_us.min(now_us) => {
                    // Vial itself wouldn't notice a wrong answer.
                    assert_eq!(answer, answer_to(question), "answer to another question");
                    let read_us = at_us.max(self.asks_us);
                    let waited_us = (self.attempts - 1) * 1_000_000 + read_us - self.asks_us;
                    self.times.push(waited_us);
                    self.asks_us = read_us + thinking_us;
                    self.inbox.pop_front();
                    self.script.pop_front();
                    self.is_reading = false;
                    self.attempts = 0;
                }
                _ if timeout_us <= now_us => {
                    self.asks_us = timeout_us + 500_000;
                    self.is_reading = false;
                }
                _ => return,
            }
        }
        assert!(self.inbox.is_empty(), "one answer too many");
    }
}

fn answer_to(question: &[u8; 32]) -> [u8; 32] {
    question.map(|byte| byte ^ 0xa5)
}

/// The part of RMK that answers Vial.
#[derive(Default)]
struct Service {
    last_id: Option<u32>,
    /// How long it takes at most.
    slowness_us: u64,
    answer: Option<(u64, Message)>,
    questions: Vec<[u8; 32]>,
}

struct Simulation {
    keyboard: Keyboard<Software>,
    service: Service,
    air: Air,
}

impl Simulation {
    /// A keyboard with one dongle in range.
    fn new(seed: u64) -> Self {
        let mut air = Air::new(seed);
        let started_us = air.random.below(1_000_000);
        air.dongles.push(Receiver::new(1, started_us));
        Self {
            keyboard: Keyboard::new(Software, KEY),
            service: Service {
                slowness_us: 1_000,
                ..Service::default()
            },
            air,
        }
    }

    fn deliver(&mut self, report: Report) -> bool {
        run(self.keyboard.deliver(&mut self.air, &report)).unwrap()
    }

    /// Nobody types, but the keyboard takes care of Vial.
    fn pause(&mut self, duration_us: u64) {
        let end_us = self.air.now_us + duration_us;
        self.air.interrupted_us = end_us;
        loop {
            let answer_us = self.service.answer.map(|(at_us, _)| at_us);
            let poll_us = self.keyboard.next_poll_us();
            let next_us = answer_us
                .into_iter()
                .chain(poll_us)
                .fold(end_us, |first, us| first.min(us));
            self.air.now_us = self.air.now_us.max(next_us);
            if self.air.now_us >= end_us {
                break;
            }
            if answer_us == Some(next_us) {
                let (_, answer) = self.service.answer.take().unwrap();
                self.keyboard.answer(answer);
                continue;
            }
            if let Some(Some(question)) = run(self.keyboard.poll(&mut self.air)) {
                self.ask(question);
            }
        }
        self.air.interrupted_us = u64::MAX;
        for dongle in &mut self.air.dongles {
            dongle
                .vial
                .run_until(self.air.now_us, &mut dongle.questions);
        }
    }

    fn ask(&mut self, question: Message) {
        if self.service.last_id == Some(question.id) {
            return;
        }
        self.service.last_id = Some(question.id);
        self.service.questions.push(question.data);
        let ready_us = self.air.now_us + self.air.random.below(self.service.slowness_us);
        let data = answer_to(&question.data);
        self.service.answer = Some((ready_us, Message { data, ..question }));
    }

    /// Vial starts to ask. Returns its questions.
    fn open_vial(&mut self, count: usize) -> Vec<[u8; 32]> {
        let script = VecDeque::from_iter((0..count).map(|i| {
            let mut question = [0; 32];
            // It often asks the same thing again.
            question[0] = self.air.random.below(2) as u8;
            question[1..9].copy_from_slice(&(i / 5).to_le_bytes());
            let thinking_us = match self.air.random.below(100) {
                0 => self.air.random.below(60_000_000),
                _ => 500 + self.air.random.below(2_500),
            };
            (question, thinking_us)
        }));
        let questions = script.iter().map(|(question, _)| *question).collect();
        self.air.dongles[0].vial = Vial {
            is_open: true,
            script,
            asks_us: self.air.now_us,
            ..Vial::default()
        };
        self.service.questions.clear();
        questions
    }

    /// Waits until Vial has all the answers. Returns the sorted times it waited for them.
    fn finish_vial(&mut self) -> Vec<u64> {
        while !self.air.dongles[0].vial.script.is_empty() {
            self.pause(100_000);
        }
        // Would there be anything more?
        self.pause(5_000_000);
        let mut times = std::mem::take(&mut self.air.dongles[0].vial.times);
        times.sort_unstable();
        times
    }

    /// Delivers different reports with pauses of up to `pause_us` between them.
    /// Every one of them has to arrive. Returns the sorted times it took.
    fn type_reports(&mut self, count: usize, pause_us: u64) -> Vec<u64> {
        let mut times = Vec::new();
        for i in 0..count {
            let pause_us = self.air.random.below(pause_us);
            let pressed_us = self.air.now_us + pause_us;
            self.pause(pause_us);
            let report = key(i);
            let already_received = self.air.dongles[0].received.len();
            assert!(self.deliver(report), "report {i} wasn't delivered");

            let new = &self.air.dongles[0].received[already_received..];
            assert!(!new.is_empty(), "report {i} never arrived");
            for (n, (_, received)) in new.iter().enumerate() {
                assert_eq!(received.report, report);
                // Nothing may arrive twice, unless the connection had to be renewed.
                assert!(n == 0 || received.first, "report {i} arrived twice");
            }
            times.push(new[0].0 - pressed_us);
        }
        times.sort_unstable();
        times
    }
}

/// The simulated radio never waits in real time. Returns nothing if it was interrupted.
fn run<T>(future: impl Future<Output = T>) -> Option<T> {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    }
}

fn key(i: usize) -> Report {
    Report {
        kind: Kind::Keyboard,
        data: [i as u8, 0, (i >> 8) as u8, 4, 0, 0, 0, 0],
    }
}

fn print(name: &str, times: &[u64]) {
    let at = |percent: usize| times[(times.len() - 1) * percent / 100] as f32 / 1_000.0;
    println!(
        "{name}: median {:.1} ms, 99 % {:.1} ms, maximum {:.1} ms",
        at(50),
        at(99),
        at(100)
    );
}

#[test]
fn delivers_everything_quickly() {
    let mut simulation = Simulation::new(1);
    let times = simulation.type_reports(20_000, 200_000);
    print("undisturbed", &times);
    assert!(times[times.len() / 2] < 3_000);
    assert!(times[times.len() * 99 / 100] < 5_500);
}

#[test]
fn two_matrix_senders_keep_their_sessions_across_right_restart() {
    let mut simulation = Simulation::new(123);
    let air = &mut simulation.air;
    air.loss_percent = 10;
    let receiver = &mut air.dongles[0];
    receiver.link = Dongle::new(Software, KEY.matrix(&Software, false), [1; 16]);
    receiver.right = Some(Dongle::new(Software, KEY.matrix(&Software, true), [2; 16]));
    let mut left = Keyboard::matrix(Software, KEY, false);
    let mut right = Keyboard::matrix(Software, KEY, true);
    let config = [0x5a; 1025];
    for part in totem_link::matrix::chunks(&config) {
        assert!(run(left.send_chunk(air, &part)).unwrap());
    }
    assert_eq!(
        air.dongles[0].chunks,
        totem_link::matrix::chunks(&config).collect::<Vec<_>>()
    );
    for i in 0..24 {
        if i == 12 {
            right = Keyboard::matrix(Software, KEY, true);
        }
        assert!(run(left.deliver(air, &key(i * 2))).unwrap());
        assert!(run(right.deliver(air, &key(i * 2 + 1))).unwrap());
    }
    let receiver = &air.dongles[0];
    assert_eq!(receiver.reports(), (0..48).map(key).collect::<Vec<_>>());
    let starts: Vec<_> = receiver
        .received
        .iter()
        .enumerate()
        .filter_map(|(i, (_, r))| r.first.then_some(i))
        .collect();
    assert_eq!(starts, [0, 1, 25]);
}

#[test]
fn right_wakes_alone_and_left_returns_without_releasing_held_keys() {
    use totem_link::matrix::{Matrix, RECEIVER_ID, REQUEST_CONFIG};
    let mut air = Simulation::new(283).air;
    air.dongles[0].link = Dongle::new(Software, KEY.matrix(&Software, false), [1; 16]);
    air.dongles[0].right = Some(Dongle::new(Software, KEY.matrix(&Software, true), [2; 16]));
    let mut left = Keyboard::matrix(Software, KEY, false);
    let mut right = Keyboard::matrix(Software, KEY, true);
    assert!(run(left.deliver(&mut air, &Matrix::default().report())).unwrap());
    let identity = run(right.poll(&mut air)).unwrap().unwrap();
    assert_eq!(identity.id, RECEIVER_ID);
    let target: [u8; 6] = identity.data[..6].try_into().unwrap();
    assert_eq!(target, air.dongles[0].address);
    assert!(run(left.deliver(&mut air, &Matrix::park())).unwrap());
    air.now_us += 3_600_000_000;

    let mut held = Matrix::default();
    held.set(2, 1, true);
    right = Keyboard::matrix(Software, KEY, true);
    assert!(!run(right.deliver(&mut air, &held.report())).unwrap());
    right.target_receiver(Some([7; 6]));
    assert!(!run(right.deliver(&mut air, &held.report())).unwrap());
    right.target_receiver(Some(target));
    air.dongles[0].leds = REQUEST_CONFIG;
    assert!(!run(right.deliver(&mut air, &held.report())).unwrap());
    air.dongles[0].leds = 0;
    let before = air.dongles[0].received.len();
    assert!(run(right.deliver(&mut air, &held.report())).unwrap());
    assert_eq!(air.dongles[0].received.len(), before + 1);
    assert_eq!(air.dongles[0].reports().last(), Some(&held.report()));
    left = Keyboard::matrix(Software, KEY, false);
    assert!(run(left.deliver(&mut air, &Matrix::default().report())).unwrap());
    assert_eq!(air.dongles[0].resets, 1);
    assert!(run(right.deliver(&mut air, &Matrix::default().report())).unwrap());
    // An unexpected outage is not a new permission to use this receiver.
    air.now_us += 30_000_000;
    right = Keyboard::matrix(Software, KEY, true);
    right.target_receiver(Some(target));
    assert!(!run(right.deliver(&mut air, &held.report())).unwrap());
}

#[test]
fn standalone_right_selects_its_own_receiver_and_stops_after_usb_power_loss() {
    use totem_link::matrix::Matrix;
    let mut air = Air::new(801);
    let mut parked = Vec::new();
    for seed in [1, 2] {
        let mut dongle = Receiver::new(seed, 0);
        dongle.link = Dongle::new(Software, KEY.matrix(&Software, false), [seed; 16]);
        dongle.right = Some(Dongle::new(Software, KEY.matrix(&Software, true), [seed; 16]));
        air.dongles.push(dongle);
        let mut left = Keyboard::matrix(Software, KEY, false);
        assert!(run(left.deliver(&mut air, &Matrix::park())).unwrap());
        parked.push(air.dongles.pop().unwrap());
        air.now_us += 60_000_000;
    }
    air.dongles = parked;
    let mut right = Keyboard::matrix(Software, KEY, true);
    right.target_receiver(Some([1; 6]));
    let mut held = Matrix::default();
    held.set(1, 3, true);
    assert!(run(right.deliver(&mut air, &held.report())).unwrap());
    assert_eq!(air.dongles[0].reports().last(), Some(&held.report()));
    assert_eq!(air.dongles[1].reports(), [Matrix::park()]);

    // Same physical address and radio key, but RAM and the layout are gone.
    let mut restarted = Receiver::new(1, air.now_us);
    restarted.right = Some(Dongle::new(Software, KEY.matrix(&Software, true), [3; 16]));
    air.dongles[0] = restarted;
    assert!(!run(right.deliver(&mut air, &held.report())).unwrap());
    assert!(air.dongles[0].received.is_empty());
    assert_eq!(air.dongles[1].reports(), [Matrix::park()]);
}

#[test]
fn sleeping_left_keeps_right_online_until_wake() {
    use totem_link::matrix::{Matrix, SLEEP_INTERVAL_SECS};
    let mut air = Simulation::new(427).air;
    air.dongles[0].link = Dongle::new(Software, KEY.matrix(&Software, false), [1; 16]);
    air.dongles[0].right = Some(Dongle::new(Software, KEY.matrix(&Software, true), [2; 16]));
    let mut left = Keyboard::matrix(Software, KEY, false);
    let mut right = Keyboard::matrix(Software, KEY, true);
    let idle = Matrix::default().telemetry(true, [(0, 0); 2]);
    assert!(run(left.deliver(&mut air, &idle)).unwrap());
    air.now_us += SLEEP_INTERVAL_SECS * 1_000_000;
    run(left.poll(&mut air)).unwrap();
    air.now_us += SLEEP_INTERVAL_SECS * 1_000_000;
    let mut held = Matrix::default();
    held.set(0, 1, true);
    assert!(run(right.deliver(&mut air, &held.report())).unwrap());
    assert!(run(left.deliver(&mut air, &held.report())).unwrap());
    assert_eq!(air.dongles[0].resets, 1);
    assert!(!air.dongles[0].contact.recent(air.now_us + 3_100_000));
}

#[test]
fn brief_loss_preserves_layout_and_held_keys_but_cold_return_requests_it_immediately() {
    use totem_link::matrix::{Matrix, REQUEST_CONFIG};
    let mut air = Simulation::new(427).air;
    air.bluetooth_us = (200_000, 2_500);
    air.dongles[0].link = Dongle::new(Software, KEY.matrix(&Software, false), [1; 16]);
    air.dongles[0].right = Some(Dongle::new(Software, KEY.matrix(&Software, true), [2; 16]));
    let mut left = Keyboard::matrix(Software, KEY, false);
    let mut held = Matrix::default();
    held.set(1, 2, true);
    assert!(run(left.deliver(&mut air, &held.report())).unwrap());
    assert_eq!(left.leds() & REQUEST_CONFIG, REQUEST_CONFIG);
    // The configuration is installed. Force fresh radio sessions while
    // the same physical key stays down, then release it once.
    for _ in 0..10 {
        air.now_us += 20_000;
        left = Keyboard::matrix(Software, KEY, false);
        assert!(run(left.deliver(&mut air, &held.report())).unwrap());
        assert_eq!(left.leds() & REQUEST_CONFIG, 0);
    }
    assert!(run(left.deliver(&mut air, &Matrix::default().report())).unwrap());
    assert_eq!(air.dongles[0].resets, 1);
    let mut state = Matrix::default();
    let events: Vec<_> = air.dongles[0]
        .reports()
        .into_iter()
        .flat_map(|report| state.changes(Matrix::read(report).unwrap(), false))
        .collect();
    assert_eq!(events, [(1, 2, true), (1, 2, false)]);
    air.now_us += 3_100_000;
    assert!(run(left.deliver(&mut air, &held.report())).unwrap());
    assert_eq!(left.leds() & REQUEST_CONFIG, REQUEST_CONFIG);
    assert_eq!(air.dongles[0].resets, 2);
}

#[test]
fn survives_lost_frames() {
    let mut simulation = Simulation::new(2);
    simulation.air.loss_percent = 20;
    let times = simulation.type_reports(20_000, 200_000);
    print("20 % of frames lost", &times);
    assert!(times[times.len() * 99 / 100] < 15_000);
}

#[test]
fn survives_a_jammed_channel() {
    for channel in 0..CHANNELS.len() as u8 {
        let mut simulation = Simulation::new(3);
        simulation.air.jammed = Some(channel);
        let times = simulation.type_reports(5_000, 200_000);
        print("one channel jammed", &times);
        assert!(times[times.len() * 99 / 100] < 15_000);
    }
}

#[test]
fn survives_a_slow_clock_that_drifts() {
    for drift_ppm in [-500, 500] {
        let mut simulation = Simulation::new(4);
        simulation.air.drift_ppm = drift_ppm;
        let times = simulation.type_reports(5_000, 60_000_000);
        print("typing after long pauses", &times);
        assert!(times[times.len() * 99 / 100] < 15_000);
    }
}

#[test]
fn leaves_enough_time_to_a_slow_dongle() {
    let mut simulation = Simulation::new(5);
    simulation.air.dongles[0].thinking_us = 260;
    let times = simulation.type_reports(5_000, 200_000);
    print("slow dongle", &times);
    assert!(times[times.len() * 99 / 100] < 5_500);
}

#[test]
fn reconnects_when_the_dongle_restarts() {
    let mut simulation = Simulation::new(6);
    for seed in 2..200 {
        simulation.type_reports(5, 100_000);
        assert!(!simulation.air.dongles[0].received.last().unwrap().1.first);
        simulation.air.dongles[0] = Receiver::new(seed, simulation.air.now_us);
        let times = simulation.type_reports(1, 1);
        assert!(times[0] < 100_000, "it took {} us", times[0]);
        assert!(simulation.air.dongles[0].received[0].1.first);
    }
}

#[test]
fn gives_up_without_a_dongle() {
    let mut simulation = Simulation::new(7);
    simulation.type_reports(5, 100_000);
    let dongle = simulation.air.dongles.pop().unwrap();

    let mut started_us = simulation.air.now_us;
    assert!(!simulation.deliver(key(0)));
    assert!(simulation.air.now_us - started_us < 1_020_000);
    assert!(!simulation.keyboard.is_connected());

    started_us = simulation.air.now_us;
    assert!(!simulation.deliver(key(1)));
    assert!(simulation.air.now_us - started_us < 120_000);

    // Back in range.
    simulation.air.dongles.push(dongle);
    simulation.type_reports(5, 100_000);
    assert!(simulation.keyboard.is_connected());
}

#[test]
fn works_with_more_dongles() {
    // One at work and one at home, only one of them is in range.
    let mut simulation = Simulation::new(8);
    let mut other = Receiver::new(2, 0);
    for _ in 0..50 {
        std::mem::swap(&mut simulation.air.dongles[0], &mut other);
        simulation.type_reports(20, 100_000);
    }

    // With both in range, each report has to come out of just one of them.
    simulation.air.dongles.push(other);
    for dongle in &mut simulation.air.dongles {
        dongle.received.clear();
    }
    for i in 0..1_000 {
        assert!(simulation.deliver(key(i)));
    }
    let received: usize = simulation
        .air
        .dongles
        .iter()
        .map(|dongle| dongle.received.len())
        .sum();
    assert_eq!(received, 1_000);
}

#[test]
fn waits_until_there_is_room() {
    let mut simulation = Simulation::new(9);
    simulation.type_reports(1, 1);
    simulation.air.dongles[0].received.clear();

    simulation.air.dongles[0].room = false;
    assert!(!simulation.deliver(key(1)));
    assert_eq!(simulation.air.dongles[0].reports(), []);

    simulation.air.dongles[0].room = true;
    assert!(simulation.deliver(key(1)));
    assert_eq!(simulation.air.dongles[0].reports(), [key(1)]);
}

#[test]
fn suspend_and_resume_reach_the_left_on_background_polls() {
    use totem_link::matrix::{HOST_SUSPENDED, REQUEST_CONFIG};
    let mut simulation = Simulation::new(117);
    assert!(simulation.deliver(key(0)));
    for flags in [2 | HOST_SUSPENDED, 2 | HOST_SUSPENDED | REQUEST_CONFIG, 2] {
        simulation.air.dongles[0].leds = flags;
        run(simulation.keyboard.poll(&mut simulation.air)).unwrap();
        assert_eq!(simulation.keyboard.leds(), flags);
        assert_eq!(simulation.keyboard.leds() & 31, 2);
    }
}

#[test]
fn passes_on_the_lock_leds() {
    let mut simulation = Simulation::new(10);
    simulation.air.dongles[0].leds = 2;
    assert!(simulation.deliver(key(0)));
    assert_eq!(simulation.keyboard.leds(), 2);
    simulation.air.dongles[0].leds = 0;
    assert!(simulation.deliver(key(1)));
    assert_eq!(simulation.keyboard.leds(), 0);
}

#[test]
fn passes_on_the_battery() {
    let mut simulation = Simulation::new(14);
    let levels = [
        Battery::default(),
        Battery {
            left: Some(100),
            right: None,
        },
        Battery {
            left: Some(0),
            right: Some(73),
        },
    ];
    for (i, battery) in levels.into_iter().enumerate() {
        simulation.keyboard.set_battery(battery);
        assert!(simulation.deliver(key(i)));
        let (_, received) = simulation.air.dongles[0].received.last().unwrap();
        assert_eq!((received.report, received.battery), (key(i), battery));
    }
}

#[test]
fn answers_vial() {
    for (loss_percent, limit_us) in [(0, 25_000), (20, 100_000)] {
        let mut simulation = Simulation::new(15);
        simulation.air.loss_percent = loss_percent;
        let questions = simulation.open_vial(5_000);
        assert!(simulation.deliver(key(0)));
        let times = simulation.finish_vial();
        print("answers for Vial", &times);
        assert!(simulation.service.questions == questions, "not once each");
        assert!(times[times.len() / 2] < limit_us);
        assert!(times[times.len() - 1] < 400_000, "Vial had to repeat it");
    }
}

#[test]
fn answers_vial_after_a_key_is_pressed() {
    for seed in 0..500 {
        let mut simulation = Simulation::new(seed);
        // Vial doesn't wait for some of the answers long enough.
        simulation.service.slowness_us = [1_000, 1_200_000][seed as usize % 2];
        let questions = simulation.open_vial(50);
        let pause_us = simulation.air.random.below(18_000_000);
        simulation.pause(pause_us);
        assert_eq!(simulation.service.questions.len(), 0);
        assert!(simulation.deliver(key(0)));
        simulation.finish_vial();
        assert!(simulation.service.questions == questions, "not once each");
    }
}

#[test]
fn forgets_the_question_of_a_closed_vial() {
    for seed in 0..500 {
        let mut simulation = Simulation::new(seed);
        for is_connected in [false, true] {
            simulation.open_vial(1_000);
            let pause_us = simulation.air.random.below(3_000_000);
            simulation.pause(pause_us);
            simulation.air.dongles[0].vial = Vial::default();
            simulation.keyboard.stop_polling();
            simulation.service.questions.clear();
            simulation.pause(1_500_000);
            assert!(simulation.deliver(key(0)));
            simulation.pause(1_000_000);
            assert_eq!(simulation.service.questions.len(), 0, "{is_connected}");

            let questions = simulation.open_vial(20);
            assert!(simulation.deliver(key(1)));
            simulation.finish_vial();
            assert!(simulation.service.questions == questions, "not once each");
        }
    }
}

#[test]
fn answers_vial_after_a_restart() {
    let mut simulation = Simulation::new(16);
    let mut questions = simulation.open_vial(5_000);
    while !simulation.air.dongles[0].vial.script.is_empty() {
        simulation.keyboard = Keyboard::new(Software, KEY);
        (simulation.service.answer, simulation.service.last_id) = (None, None);
        assert!(simulation.deliver(key(0)));
        let pause_us = simulation.air.random.below(3_000_000);
        simulation.pause(pause_us);

        // The keyboard finds out by itself, because it comes for the questions.
        let seed = simulation.air.random.next() as u8;
        simulation.air.dongles[0].link = Dongle::new(Software, KEY, [seed; 16]);
        simulation.pause(1_000_000);
        for is_first in [true, false] {
            assert!(simulation.deliver(key(1)));
            let (_, received) = simulation.air.dongles[0].received.last().unwrap();
            assert_eq!(received.first, is_first);
        }
    }
    // The keyboard could have answered again what it had forgotten.
    simulation.service.questions.dedup();
    questions.dedup();
    assert!(simulation.service.questions == questions);
}

#[test]
fn vial_does_not_delay_reports() {
    let mut simulation = Simulation::new(17);
    simulation.type_reports(1, 1);
    let questions = simulation.open_vial(20_000);
    let times = simulation.type_reports(5_000, 200_000);
    print("typing while Vial loads", &times);
    assert!(times[times.len() / 2] < 6_000);
    assert!(times[times.len() * 99 / 100] < 12_000);
    assert!(simulation.service.questions.len() > 1_000);
    assert!(questions.starts_with(&simulation.service.questions));
}

#[test]
fn polls_only_while_vial_may_be_open() {
    let mut simulation = Simulation::new(18);
    let frames = |simulation: &mut Simulation, seconds: u64| {
        simulation.air.recording.clear();
        simulation.pause(seconds * 1_000_000);
        simulation.air.recording.len()
    };
    assert!(simulation.deliver(key(0)));
    assert_eq!(frames(&mut simulation, 3_600), 0);

    simulation.open_vial(1);
    assert!(simulation.deliver(key(1)));
    simulation.finish_vial();
    let slow = frames(&mut simulation, 60);
    assert!((200..=300).contains(&slow), "{slow} frames a minute");
    frames(&mut simulation, 6);
    assert_eq!(frames(&mut simulation, 3_600), 0);
}

#[test]
fn ignores_strangers() {
    let mut simulation = Simulation::new(11);
    simulation.keyboard = Keyboard::new(Software, Key::new(*b"some other key.."));
    assert!(!simulation.deliver(key(0)));
    assert!(simulation.air.dongles[0].received.is_empty());
}

#[test]
fn ignores_recorded_frames() {
    let mut simulation = Simulation::new(12);
    simulation.type_reports(100, 100_000);
    // The dongle restarts in between, so there are two connections.
    simulation.air.dongles[0].link = Dongle::new(Software, KEY, [2; 16]);
    simulation.type_reports(100, 100_000);

    let recording = std::mem::take(&mut simulation.air.recording);
    let restarted = Dongle::new(Software, KEY, [3; 16]);
    for dongle in [&mut simulation.air.dongles[0].link, &mut { restarted }] {
        for frame in recording.iter().chain(&recording) {
            assert!(dongle
                .handle(frame, Status::default(), true, None)
                .received
                .is_none());
        }
    }
    // It doesn't break the connection either.
    simulation.air.dongles[0].received.clear();
    simulation.type_reports(100, 100_000);
    assert!(simulation.air.dongles[0]
        .received
        .iter()
        .all(|(_, received)| !received.first));
}

#[test]
fn ignores_garbage() {
    let mut simulation = Simulation::new(13);
    simulation.type_reports(1, 1);
    let recording = std::mem::take(&mut simulation.air.recording);
    let air = &mut simulation.air;
    for i in 0..200_000 {
        let mut bytes = [0; 1 + MAX_PAYLOAD];
        for byte in &mut bytes {
            *byte = air.random.next() as u8;
        }
        // Damage real frames as well.
        if i % 2 == 0 {
            let (frame, bit) = (
                recording[i / 2 % recording.len()],
                air.random.below(bytes.len() as u64 * 8) as usize,
            );
            // SAFETY: a frame has the same length.
            unsafe { ptr::copy_nonoverlapping(frame.as_ptr(), bytes.as_mut_ptr(), bytes.len()) };
            bytes[bit / 8] ^= 1 << (bit % 8);
        }
        let mut frame = Frame::EMPTY;
        // SAFETY: a frame has the same length. The radio writes to it in the same way.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), frame.as_mut_ptr(), bytes.len()) };
        let handled = air.dongles[0]
            .link
            .handle(&frame, Status::default(), true, None);
        assert!(handled.received.is_none());
        let is_original = recording
            .iter()
            .any(|original| original.payload() == frame.payload());
        assert!(handled.reply.is_none() || is_original);
    }
}
