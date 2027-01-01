#[path = "../../vendor/rmk/src/dongle/wake/keys.rs"]
mod keys;

use keys::WakeKeys;

#[test]
fn physical_pins_map_to_each_halfs_local_columns_once() {
    for right in [false, true] {
        for pin in 0..5 {
            for row in 0..4 {
                let mut sample = [0; 5];
                sample[pin] = 1 << row;
                let mut wake = WakeKeys::sample(right, [sample; 3]);
                let col = if right { 4 - pin } else { pin };
                assert_eq!(wake.next_press(), Some((row, col)));
                assert_eq!(wake.next_press(), None);
            }
        }
    }
}

#[test]
fn bounce_and_simultaneous_keys_are_filtered_per_switch() {
    let mut wake = WakeKeys::sample(
        false,
        [
            [0b0011, 0, 0, 0, 0b0100],
            [0b0010, 0, 0, 0, 0],
            [0, 0, 0, 0, 0b0100],
        ],
    );
    assert_eq!(wake.next_press(), Some((1, 0)));
    assert_eq!(wake.next_press(), Some((2, 4)));
    assert_eq!(wake.next_press(), None);
    assert_eq!(WakeKeys::sample(true, [[0; 5]; 3]).next_press(), None);
}

#[test]
fn released_during_boot_or_held_through_boot_produces_one_hid_tap() {
    use rmk::{
        channel::KEYBOARD_REPORT_CHANNEL,
        config::{BehaviorConfig, PositionalConfig},
        debounce::{default_debouncer::DefaultDebouncer, DebounceState, DebouncerTrait},
        embassy_futures::block_on,
        event::KeyboardEvent,
        hid::Report,
        keyboard::Keyboard,
        keymap::KeyMap,
        matrix::KeyState,
        types::{
            action::{Action, KeyAction},
            keycode::KeyCode,
        },
    };
    use std::cell::RefCell;
    use totem_link::matrix::Matrix;

    let mut layout = [[[KeyAction::No; 10]; 4]; 5];
    layout[0][1][0] = KeyAction::Single(Action::Key(KeyCode::A));
    layout[0][1][9] = KeyAction::Single(Action::Key(KeyCode::B));
    let mut behavior = BehaviorConfig::default();
    let mut positions = PositionalConfig::default();
    let map = RefCell::new(block_on(KeyMap::<4, 10, 5, 0>::new(
        &mut layout,
        None,
        &mut behavior,
        &mut positions,
    )));
    let mut engine = Keyboard::new(&map);

    for (right, expected) in [(false, KeyCode::A), (true, KeyCode::B)] {
        for held in [false, true] {
            let mut wake = WakeKeys::sample(right, [[2, 0, 0, 0, 0]; 3]);
            let (row, col) = wake.next_press().unwrap();
            let mut state = KeyState { pressed: true };
            let mut debouncer = DefaultDebouncer::<4, 5>::new();
            let mut queued = vec![true];
            // Exercise the real debouncer after seeding the initial down edge.
            let _ = embassy_time::Instant::now();
            std::thread::sleep(std::time::Duration::from_millis(60));
            for high in [held, held, false, false, false] {
                std::thread::sleep(std::time::Duration::from_millis(2));
                if let DebounceState::Debounced =
                    debouncer.detect_change_with_debounce(row, col, high, &state)
                {
                    state.toggle_pressed();
                    queued.push(state.pressed);
                }
            }
            assert_eq!(queued, [true, false]);
            let mut previous = Matrix::default();
            for pressed in queued {
                let mut next = Matrix::default();
                next.set(row as u8, col as u8, pressed);
                for (r, c, down) in previous.changes(next, right) {
                    block_on(engine.process_inner(KeyboardEvent::key(r, c, down)));
                }
            }
            let mut codes = vec![];
            while let Ok(Report::KeyboardReport(report)) = KEYBOARD_REPORT_CHANNEL.try_receive() {
                codes.push(report.keycodes[0]);
            }
            assert_eq!(codes, [expected as u8, 0]);
        }
    }
}
