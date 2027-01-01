/// Physical columns are sampled in left-hand pin order on both boards.
#[derive(Default)]
pub(crate) struct WakeKeys(pub(super) u32);

impl WakeKeys {
    pub(crate) fn sample(right: bool, [a, b, c]: [[u8; 5]; 3]) -> Self {
        let mut keys = 0;
        for pin in 0..5 {
            let rows = (a[pin] & b[pin]) | (b[pin] & c[pin]) | (a[pin] & c[pin]);
            let col = if right { 4 - pin } else { pin };
            keys |= u32::from(rows & 15) << (4 * col);
        }
        Self(keys)
    }

    pub(crate) fn next_press(&mut self) -> Option<(usize, usize)> {
        if self.0 == 0 {
            return None;
        }
        let bit = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1;
        Some((bit % 4, bit / 4))
    }
}
