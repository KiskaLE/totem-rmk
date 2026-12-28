//! Channel hopping.

/// Channels in MHz above 2400. They avoid the Bluetooth advertising channels
/// and a Wi-Fi network can only cover one or two of them.
pub const CHANNELS: [u8; 5] = [5, 24, 41, 57, 76];

/// How long the dongle stays on one channel.
pub const DWELL_US: u32 = 4_000;

/// How long it takes to visit all channels.
pub const CYCLE_US: u32 = DWELL_US * CHANNELS.len() as u32;

/// Time from the decision to send until the dongle locks on to the frame.
const LEAD_US: u32 = 70;

/// The slow clock of the keyboard may be off by 500 ppm. Up to this age, an anchor is
/// precise enough to know the channel of the dongle for sure.
const FRESH_US: u64 = 1_000_000;

/// Where the dongle is in its hopping sequence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    /// Index into [`CHANNELS`].
    pub channel: u8,
    /// Time since the dongle arrived on the channel.
    pub phase_us: u16,
}

impl Position {
    /// The position at this time of the cycle that starts with the first channel.
    pub fn at(cycle_us: u32) -> Self {
        let cycle_us = cycle_us % CYCLE_US;
        Self {
            channel: (cycle_us / DWELL_US) as u8,
            phase_us: (cycle_us % DWELL_US) as u16,
        }
    }
}

/// A [`Position`] tied to the clock of the keyboard.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Anchor {
    cycle_us: u32,
    at_us: u64,
}

impl Anchor {
    pub fn new(position: Position, at_us: u64) -> Self {
        let cycle_us =
            (u32::from(position.channel) * DWELL_US + u32::from(position.phase_us)) % CYCLE_US;
        Self { cycle_us, at_us }
    }
}

/// Picks the channel for each attempt to reach the dongle.
#[derive(Clone, Debug)]
pub struct Sweep {
    anchor: Option<Anchor>,
    /// Predicted position in the hopping cycle at the start of the radio slot.
    cycle_us: u32,
    /// How many channels to try, starting with the predicted one.
    spread: usize,
    attempt: usize,
}

impl Sweep {
    /// Distances from the predicted channel, the most likely ones first.
    const OFFSETS: [u32; CHANNELS.len()] = [
        0,
        1,
        CHANNELS.len() as u32 - 1,
        2,
        CHANNELS.len() as u32 - 2,
    ];

    /// For a dongle that may be anywhere, because it is a different one or it has restarted.
    pub(crate) fn search(anchor: Option<Anchor>) -> Self {
        Self {
            anchor,
            cycle_us: 0,
            spread: Self::OFFSETS.len(),
            attempt: 0,
        }
    }

    /// For the dongle that the anchor comes from.
    pub(crate) fn follow(anchor: Option<Anchor>, now_us: u64) -> Self {
        let mut sweep = Self::search(anchor);
        if anchor.is_some_and(|anchor| now_us.saturating_sub(anchor.at_us) < FRESH_US) {
            sweep.spread = 1;
        }
        sweep
    }

    pub(crate) fn start_slot(&mut self, now_us: u64) {
        // Without an anchor, any starting point is as good as another.
        let Anchor { cycle_us, at_us } = self.anchor.unwrap_or(Anchor {
            cycle_us: 0,
            at_us: 0,
        });
        let elapsed_us = now_us.saturating_sub(at_us) % u64::from(CYCLE_US);
        self.cycle_us = (cycle_us + elapsed_us as u32) % CYCLE_US;
    }

    /// Index of the channel to use now, `slot_us` after the start of the slot.
    pub(crate) fn next_channel(&mut self, slot_us: u32) -> u8 {
        let predicted = (self.cycle_us + slot_us + LEAD_US) / DWELL_US;
        let offset = Self::OFFSETS[self.attempt];
        self.attempt = (self.attempt + 1) % self.spread;
        ((predicted + offset) % CHANNELS.len() as u32) as u8
    }
}
