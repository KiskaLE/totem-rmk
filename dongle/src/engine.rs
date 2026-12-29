use crate::{
    convert::convert,
    radio::{self, Input},
    usb,
};
use core::{cell::RefCell, sync::atomic::Ordering};
use embassy_futures::join::join4;
use embassy_nrf::gpio::Output;
use embassy_time::{with_deadline, Duration, Instant};
use rmk::{
    channel::{KEYBOARD_REPORT_CHANNEL, KEY_EVENT_CHANNEL},
    config::{BehaviorConfig, PositionalConfig},
    event::KeyboardEvent,
    input_device::Runnable,
    keyboard::Keyboard,
    keymap::KeyMap,
    types::action::KeyAction,
};
use totem_link::{
    matrix::{Matrix, Staging, CONTROL, INTERNAL, REQUEST_CONFIG},
    Battery,
};

type Map<'a> = KeyMap<'a, 4, 10, 5, 0>;

pub async fn run(mut computer: usb::Computer, led: Output<'static>) {
    let mut keys = [[[KeyAction::No; 10]; 4]; 5];
    let mut behavior = BehaviorConfig::default();
    let mut positions = PositionalConfig::default();
    let map = RefCell::new(Map::new(&mut keys, None, &mut behavior, &mut positions).await);
    let mut engine = Keyboard::new(&map);
    let output = async {
        loop {
            let report = KEYBOARD_REPORT_CHANNEL.receive().await;
            computer.send(&convert(report)).await;
        }
    };
    let control = async {
        let mut serial = 0u32;
        loop {
            let command = rmk::mirror::CONTROL.wait().await;
            serial = (serial + 1) & 0x003f_ffff;
            radio::COMMAND.store(
                INTERNAL | CONTROL | (serial << 8) | u32::from(command),
                Ordering::Release,
            );
        }
    };
    join4(engine.run(), input(&map, led), output, control).await;
}

async fn input(map: &RefCell<Map<'_>>, mut led: Output<'static>) {
    let mut staging = Staging::new();
    let mut ready = false;
    let mut pending = heapless::Deque::<(bool, Matrix), 32>::new();
    let mut states = [Matrix::default(); 2];
    let mut expires = [Instant::MAX; 2];
    let mut battery = Battery::default();
    loop {
        let deadline = *expires.iter().min().unwrap();
        let event = if deadline == Instant::MAX {
            Some(radio::REPORTS.receive().await)
        } else {
            with_deadline(deadline, radio::REPORTS.receive()).await.ok()
        };
        rmk::mirror::host_leds(radio::LEDS.load(Ordering::Relaxed));
        match event {
            Some(Input::Reset) => {
                pending.clear();
                staging = Staging::new();
                ready = false;
                led.set_low();
                for right in [false, true] {
                    apply(&mut states, &mut expires, right, Matrix::default()).await;
                }
            }
            Some(Input::Config(part)) => {
                if let Some(bytes) = staging.push(part) {
                    if map.borrow_mut().install(bytes).is_err() {
                        radio::CONFIG.store(REQUEST_CONFIG, Ordering::Release);
                        continue;
                    }
                    radio::CONFIG.store(0, Ordering::Release);
                    ready = true;
                    led.set_high();
                    while let Some((right, next)) = pending.pop_front() {
                        apply(&mut states, &mut expires, right, next).await;
                    }
                }
            }
            Some(Input::Keys(right, received)) => {
                let Some(next) = Matrix::read(received.report) else {
                    continue;
                };
                if let Some(level) = received.battery.right {
                    battery.right = Some(level);
                }
                if !right {
                    battery.left = received.battery.left;
                }
                usb::update_battery(battery);
                if !ready {
                    if pending.is_full() {
                        pending.clear();
                    }
                    let _ = pending.push_back((right, next));
                    continue;
                }
                // Every packet contains the full bitmap. Reconcile it directly
                // so a session change cannot release and re-press a held key.
                apply(&mut states, &mut expires, right, next).await;
            }
            None => {
                for right in [false, true] {
                    if expires[right as usize] <= Instant::now() {
                        apply(&mut states, &mut expires, right, Matrix::default()).await;
                    }
                }
            }
        }
    }
}

async fn apply(states: &mut [Matrix; 2], expires: &mut [Instant; 2], right: bool, next: Matrix) {
    let side = right as usize;
    expires[side] = if next == Matrix::default() {
        Instant::MAX
    } else {
        Instant::now() + Duration::from_millis(500)
    };
    for (row, col, pressed) in states[side].changes(next, right) {
        KEY_EVENT_CHANNEL
            .send(KeyboardEvent::key(row, col, pressed))
            .await;
    }
}
