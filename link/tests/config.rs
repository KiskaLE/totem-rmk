use rmk::{
    combo::{Combo, ComboConfig},
    config::{BehaviorConfig, Hand, PositionalConfig},
    embassy_futures::block_on,
    keymap::KeyMap,
    mirror::CAPACITY,
    types::action::{Action, KeyAction},
};
use totem_link::matrix::{chunks, Staging};

#[test]
fn left_layer_key_changes_right_output_after_sync() {
    use rmk::{
        channel::KEYBOARD_REPORT_CHANNEL, event::KeyboardEvent, hid::Report, keyboard::Keyboard,
        types::keycode::KeyCode,
    };
    use std::cell::RefCell;
    use totem_link::matrix::Matrix;
    let mut keys = [[[KeyAction::No; 10]; 4]; 5];
    keys[0][0][0] = KeyAction::Single(Action::LayerOn(1));
    keys[0][0][5] = KeyAction::Single(Action::Key(KeyCode::A));
    keys[1][0][5] = KeyAction::Single(Action::Key(KeyCode::B));
    keys[0][0][1] = KeyAction::Single(Action::Key(KeyCode::User2));
    keys[0][0][2] = KeyAction::Single(Action::DefaultLayer(1));
    let mut behavior = BehaviorConfig::default();
    let mut positions = PositionalConfig::default();
    let map = block_on(KeyMap::<4, 10, 5, 0>::new(
        &mut keys,
        None,
        &mut behavior,
        &mut positions,
    ));
    let mut bytes = [0; CAPACITY];
    let len = map.snapshot(&mut bytes).unwrap();
    let mut local = [[[KeyAction::No; 10]; 4]; 5];
    let mut config = BehaviorConfig::default();
    let mut hands = PositionalConfig::default();
    let mut receiver = block_on(KeyMap::<4, 10, 5, 0>::new(
        &mut local,
        None,
        &mut config,
        &mut hands,
    ));
    receiver.install(&bytes[..len]).unwrap();
    let receiver = RefCell::new(receiver);
    let mut engine = Keyboard::new(&receiver);
    let mut sides = [Matrix::default(); 2];
    for (right, pressed) in [
        (false, true),
        (true, true),
        (true, false),
        (false, false),
        (true, true),
        (true, false),
    ] {
        let mut next = Matrix::default();
        next.set(0, 0, pressed);
        for (r, c, down) in sides[right as usize].changes(next, right) {
            block_on(engine.process_inner(KeyboardEvent::key(r, c, down)));
        }
    }
    let mut codes = vec![];
    while let Ok(Report::KeyboardReport(report)) = KEYBOARD_REPORT_CHANNEL.try_receive() {
        codes.push(report.keycodes[0]);
    }
    assert_eq!(codes, [KeyCode::B as u8, 0, KeyCode::A as u8, 0]);
    for (col, command) in [(1, 2), (2, 0x81)] {
        block_on(engine.process_inner(KeyboardEvent::key(0, col, true)));
        block_on(engine.process_inner(KeyboardEvent::key(0, col, false)));
        assert_eq!(rmk::mirror::CONTROL.try_take(), Some(command));
    }
}

#[test]
fn mirrored_config_is_complete_and_atomic() {
    let mut keys = [[[KeyAction::No; 10]; 4]; 5];
    keys[3][2][6] = KeyAction::Single(Action::DefaultLayer(1));
    keys[4][3][9] = KeyAction::Transparent;
    let mut behavior = BehaviorConfig::default();
    behavior.keyboard_macros.macro_sequences[240] = 0xfe;
    behavior.tap.tap_interval = 94;
    behavior.combo.combos[0] = Some(Combo::new(ComboConfig::new(
        [keys[3][2][6]],
        KeyAction::No,
        Some(3),
    )));
    let mut positions = PositionalConfig::default();
    positions.hand[3][9] = Hand::Right;
    let map = block_on(KeyMap::<4, 10, 5, 0>::new(
        &mut keys,
        None,
        &mut behavior,
        &mut positions,
    ));
    let mut bytes = [0; CAPACITY];
    let len = map.snapshot(&mut bytes).unwrap();
    let mut receiver_keys = [[[KeyAction::No; 10]; 4]; 5];
    let mut receiver_behavior = BehaviorConfig::default();
    let mut receiver_positions = PositionalConfig::default();
    let mut receiver = block_on(KeyMap::<4, 10, 5, 0>::new(
        &mut receiver_keys,
        None,
        &mut receiver_behavior,
        &mut receiver_positions,
    ));
    let mut stage = Staging::new();
    for chunk in chunks(&bytes[..len]) {
        if let Some(full) = stage.push(chunk) {
            receiver.install(full).unwrap();
        }
    }
    for end in [0, 1, len / 2, len - 1] {
        assert!(receiver.install(&bytes[..end]).is_err());
    }
    let mut check = [0; CAPACITY];
    assert_eq!(receiver.snapshot(&mut check).unwrap(), len);
    assert_eq!(bytes[..len], check[..len]);
    assert_eq!(receiver_keys[3][2][6], keys[3][2][6]);
    assert_eq!(receiver_behavior.keyboard_macros.macro_sequences[240], 0xfe);
    assert_eq!(receiver_positions.hand[3][9], Hand::Right);
}
