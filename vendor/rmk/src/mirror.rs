//! RAM-only snapshot of the keyboard's configuration. No bonds, secrets or runtime key state.
use crate::{
    combo::{Combo, ComboConfig},
    config::Hand,
    fork::Fork,
    keymap::KeyMap,
    morse::Morse,
};
use embassy_sync::signal::Signal;
use embassy_time::Duration;
use rmk_types::action::KeyAction;
use serde::Deserialize;

pub static CONTROL: Signal<crate::RawMutex, u8> = Signal::new();
pub static CHANGED: Signal<crate::RawMutex, ()> = Signal::new();
pub const CAPACITY: usize = 8192;
const VERSION: u8 = 1;

pub fn host_leds(leds: u8) {
    crate::keyboard::LOCK_LED_STATES.store(leds, core::sync::atomic::Ordering::Relaxed);
}

impl<const R: usize, const C: usize, const L: usize, const E: usize> KeyMap<'_, R, C, L, E> {
    pub fn snapshot(&self, out: &mut [u8]) -> postcard::Result<usize> {
        let mut n = 0;
        let b = &self.behavior;
        let m = &b.morse;
        macro_rules! put {
            ($v:expr) => {
                n += postcard::to_slice(&$v, &mut out[n..])?.len()
            };
        }
        put!((
            VERSION,
            R,
            C,
            L,
            self.get_default_layer(),
            b.tri_layer,
            b.tap.tap_interval,
            b.tap.tap_capslock_interval,
            b.one_shot.timeout.as_millis(),
            b.combo.timeout.as_millis(),
            m.quick_tap_term.as_millis(),
            m.enable_flow_tap,
            m.prior_idle_time.as_millis(),
            m.default_profile,
            b.mouse_key
        ));
        for hand in self.positional_config.hand.iter().flatten() {
            put!(hand);
        }
        for action in self.layers.iter().flatten().flatten() {
            put!(action);
        }
        for combo in &b.combo.combos {
            put!(combo.map(|v| v.config));
        }
        put!(b.fork.forks.as_slice());
        put!(m.morses.as_slice());
        let macros = &b.keyboard_macros.macro_sequences;
        let used = macros.iter().rposition(|v| *v != 0).map_or(0, |i| i + 1);
        put!(&macros[..used]);
        Ok(n)
    }

    /// Decode into temporary storage. A truncated update never changes the live map.
    pub fn install(&mut self, mut bytes: &[u8]) -> postcard::Result<()> {
        fn take<'a, T: Deserialize<'a>>(input: &mut &'a [u8]) -> postcard::Result<T> {
            let (v, rest) = postcard::take_from_bytes(*input)?;
            *input = rest;
            Ok(v)
        }
        fn list<'a, T: Deserialize<'a>, const N: usize>(input: &mut &'a [u8]) -> postcard::Result<heapless::Vec<T, N>> {
            let count: usize = take(input)?;
            let mut vec = heapless::Vec::new();
            for _ in 0..count {
                vec.push(take(input)?)
                    .map_err(|_| postcard::Error::DeserializeBadEncoding)?;
            }
            Ok(vec)
        }
        let (version, r, c, l, default, tri, tap, caps, one, combo, quick, flow, prior, profile, mouse): (
            u8,
            usize,
            usize,
            usize,
            u8,
            Option<[u8; 3]>,
            u16,
            u16,
            u64,
            u64,
            u64,
            bool,
            u64,
            rmk_types::action::MorseProfile,
            crate::config::MouseKeyConfig,
        ) = take(&mut bytes)?;
        if (version, r, c, l) != (VERSION, R, C, L) || default as usize >= L {
            return Err(postcard::Error::DeserializeBadEncoding);
        }
        let mut hands = [[Hand::Unknown; C]; R];
        for hand in hands.iter_mut().flatten() {
            *hand = take(&mut bytes)?;
        }
        let mut layers = [[[KeyAction::No; C]; R]; L];
        for action in layers.iter_mut().flatten().flatten() {
            *action = take(&mut bytes)?;
        }
        let mut combos = [None; crate::COMBO_MAX_NUM];
        for slot in &mut combos {
            *slot = take::<Option<ComboConfig>>(&mut bytes)?.map(Combo::new);
        }
        let forks = list::<Fork, { crate::FORK_MAX_NUM }>(&mut bytes)?;
        let morses = list::<Morse, { crate::MORSE_MAX_NUM }>(&mut bytes)?;
        let macros: &[u8] = take(&mut bytes)?;
        if !bytes.is_empty() || macros.len() > crate::MACRO_SPACE_SIZE {
            return Err(postcard::Error::DeserializeBadEncoding);
        }
        self.set_default_layer(default);
        self.positional_config.hand = hands;
        *self.layers = layers;
        let b = &mut self.behavior;
        b.tri_layer = tri;
        b.tap.tap_interval = tap;
        b.tap.tap_capslock_interval = caps;
        b.one_shot.timeout = Duration::from_millis(one);
        b.combo.timeout = Duration::from_millis(combo);
        b.combo.combos = combos;
        b.fork.forks = forks;
        b.morse.quick_tap_term = Duration::from_millis(quick);
        b.morse.enable_flow_tap = flow;
        b.morse.prior_idle_time = Duration::from_millis(prior);
        b.morse.default_profile = profile;
        b.morse.morses = morses;
        b.mouse_key = mouse;
        b.keyboard_macros.macro_sequences.fill(0);
        b.keyboard_macros.macro_sequences[..macros.len()].copy_from_slice(macros);
        Ok(())
    }
}
