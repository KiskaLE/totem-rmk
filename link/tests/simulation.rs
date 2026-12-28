//! Runs the keyboard against dongles in simulated time.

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
    link: Dongle<Software>,
    started_us: u64,
    /// From the end of a frame until the radio starts to ramp up for the reply.
    thinking_us: u64,
    room: bool,
    leds: u8,
    received: Vec<(u64, Received)>,
}

impl Receiver {
    fn new(seed: u8, started_us: u64) -> Self {
        Self {
            link: Dongle::new(Software, KEY, [seed; 16]),
            started_us,
            thinking_us: 150,
            room: true,
            leds: 0,
            received: Vec::new(),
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
            let handled = dongle.link.handle(frame, status, dongle.room);
            dongle
                .received
                .extend(handled.received.map(|received| (self.now_us, received)));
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
                    return Some(exchange);
                }
            };
            assert!(
                self.now_us <= start_us + u64::from(exchange.cutoff_us()),
                "{step:?} came too late"
            );
        }
    }

    fn random(&mut self) -> [u8; 8] {
        self.random.next().to_le_bytes()
    }
}

struct Simulation {
    keyboard: Keyboard<Software>,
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
            air,
        }
    }

    fn deliver(&mut self, report: Report) -> bool {
        let mut delivery = pin!(self.keyboard.deliver(&mut self.air, &report));
        // The simulated radio never waits in real time.
        match delivery
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(delivered) => delivered,
            Poll::Pending => unreachable!(),
        }
    }

    /// Delivers different reports with pauses of up to `pause_us` between them.
    /// Every one of them has to arrive. Returns the sorted times it took.
    fn type_reports(&mut self, count: usize, pause_us: u64) -> Vec<u64> {
        let mut times = Vec::new();
        for i in 0..count {
            self.air.now_us += self.air.random.below(pause_us);
            let report = key(i);
            let pressed_us = self.air.now_us;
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
                .handle(frame, Status::default(), true)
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
        let handled = air.dongles[0].link.handle(&frame, Status::default(), true);
        assert!(handled.received.is_none());
        let is_original = recording
            .iter()
            .any(|original| original.payload() == frame.payload());
        assert!(handled.reply.is_none() || is_original);
    }
}
