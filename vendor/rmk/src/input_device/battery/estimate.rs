const CHARGING: u16 = 0x8000;

pub fn battery_sample(sample: u16, charging: bool) -> u16 {
    if charging { sample | CHARGING } else { sample }
}

/// Keep one history per half. Restart it when the charging pin changes.
#[derive(Default)]
pub struct Estimate {
    previous: Option<[u16; 2]>,
    last_seconds: u64,
    measured_mv: u16,
    smooth_mv: u32,
    displayed: u8,
}

impl Estimate {
    /// Latest averaged ADC conversion before temporal filtering, and age in seconds.
    pub fn reading(&self, seconds: u64) -> (u16, u16) {
        (self.measured_mv, seconds.saturating_sub(self.last_seconds).min(u16::MAX as u64) as u16)
    }

    pub fn report(&mut self, sample: u16, measured: u32, total: u32, seconds: u64) -> u8 {
        // Don't let old readings mask the first measurement after a long sleep.
        if seconds.saturating_sub(self.last_seconds) > 60 {
            self.previous = None;
        }
        self.last_seconds = seconds;
        let [a, b] = self.previous.unwrap_or([sample; 2]);
        let reset = self.previous.is_none() || (b ^ sample) & CHARGING != 0;
        let filtered = if reset {
            self.previous = Some([sample; 2]);
            sample
        } else {
            self.previous = Some([b, sample]);
            // Median of three rejects one transient voltage dip or spike.
            sample.clamp(a.min(b), a.max(b))
        };
        // 12-bit SAADC with 0.6 V reference and 1/6 gain. The board config
        // supplies the divider, including 1:5 for VDDH.
        let scale = 4096 * u64::from(measured.max(1));
        let voltage = |value: u16| {
            let counts = u64::from(value & !CHARGING);
            ((counts * 3600 * u64::from(total) + scale / 2) / scale).min(u16::MAX as u64) as u32
        };
        self.measured_mv = voltage(sample) as u16;
        let mv = voltage(filtered);
        // Exponential average (alpha 1/4) after the median. Don't delay a
        // confirmed low battery or carry charging voltage into discharge.
        self.smooth_mv = if reset || mv <= 3650 {
            mv
        } else {
            (3 * self.smooth_mv + mv + 2) / 4
        };
        let level = percent(self.smooth_mv);
        if reset || level <= 10 || level == 100 || level.abs_diff(self.displayed) >= 2 {
            self.displayed = level;
        }
        self.displayed | ((sample & CHARGING) >> 8) as u8
    }
}

fn percent(mv: u32) -> u8 {
    // Approximate single-cell LiPo curve at light load, not a calibrated fuel gauge.
    const CURVE: &[(u32, u32)] = &[
        (3300, 0),
        (3500, 5),
        (3650, 10),
        (3730, 20),
        (3770, 30),
        (3830, 50),
        (3920, 70),
        (4060, 90),
        (4200, 100),
    ];
    for pair in CURVE.windows(2) {
        let [(lo, start), (hi, end)] = [pair[0], pair[1]];
        if mv <= hi {
            let width = hi - lo;
            return (start + (mv.saturating_sub(lo) * (end - start) + width / 2) / width) as u8;
        }
    }
    100
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_adc_range_is_monotonic() {
        for (measured, total) in [(510, 1510), (1, 5)] {
            let mut last = 0;
            for adc in 0..=4095 {
                let level = Estimate::default().report(adc, measured, total, 0);
                assert!((last..=100).contains(&level));
                last = level;
            }
            assert_eq!(last, 100);
        }
    }

    #[test]
    fn rejects_one_dip_and_resets_on_charge_transition() {
        let mut estimate = Estimate::default();
        let mut report = |adc, charging| estimate.report(battery_sample(adc, charging), 510, 1510, 0);
        assert_eq!(report(1472, false), 50);
        assert_eq!(report(1200, false), 50);
        assert_eq!(report(1472, false), 50);
        assert_eq!(report(1200, false), 0);
        assert_eq!(report(1615, true), 100 | 0x80);
        assert_eq!(report(1472, false), 50);
    }

    #[test]
    fn telemetry_tracks_dips_while_percent_rejects_jitter() {
        let mut estimate = Estimate::default();
        for i in 0..10 {
            assert_eq!(estimate.report(1472 + (i % 2) as u16, 510, 1510, 30 * i), 50);
        }
        assert_eq!(estimate.report(1460, 510, 1510, 300), 50);
        assert_eq!(estimate.reading(307), (3799, 7));
        let next = estimate.report(1460, 510, 1510, 330);
        assert!((41..50).contains(&next));
        assert_eq!(estimate.report(1615 | CHARGING, 510, 1510, 360), 100 | 0x80);
        assert_eq!(estimate.report(1460, 510, 1510, 390), 40);
    }

    #[test]
    fn wake_after_long_idle_uses_fresh_sample() {
        let mut estimate = Estimate::default();
        assert_eq!(estimate.report(1615, 510, 1510, 300), 100);
        assert_eq!(estimate.report(1472, 510, 1510, 3600), 50);
    }
}
