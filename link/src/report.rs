//! HID reports as they travel over the link.

/// What a report describes. All but the keyboard use their HID report ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Keyboard = 0,
    Mouse = 1,
    Media = 2,
    System = 3,
}

impl Kind {
    pub const ALL: [Self; 4] = [Self::Keyboard, Self::Mouse, Self::Media, Self::System];

    fn from_u8(value: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| *kind as u8 == value)
    }

    /// Length of the report without its report ID.
    pub const fn size(self) -> usize {
        match self {
            Self::Keyboard => 8,
            Self::Mouse => 5,
            Self::Media => 2,
            Self::System => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub kind: Kind,
    /// The first [`Kind::size`] bytes are the report, the rest is zero.
    pub data: [u8; 8],
}

impl Report {
    pub(crate) const LEN: usize = 9;

    pub(crate) fn to_bytes(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        bytes[0] = self.kind as u8;
        bytes[1..].copy_from_slice(&self.data);
        bytes
    }

    pub(crate) fn from_bytes([kind, data @ ..]: [u8; Self::LEN]) -> Option<Self> {
        Kind::from_u8(kind).map(|kind| Self { kind, data })
    }
}

/// Keys and buttons that are held down according to the last reports.
#[derive(Clone, Default)]
pub struct Held([[u8; 8]; Kind::ALL.len()]);

impl Held {
    pub fn update(&mut self, report: &Report) {
        let state = &mut self.0[report.kind as usize];
        *state = report.data;
        if report.kind == Kind::Mouse {
            // Only the buttons are held, a movement is over with its report.
            state[1..].fill(0);
        }
    }

    /// Whether the report says anything new.
    pub fn is_changed_by(&self, report: &Report) -> bool {
        self.0[report.kind as usize] != report.data
    }

    pub fn is_empty(&self) -> bool {
        self.reports().next().is_none()
    }

    /// Reports that press everything what is held once again.
    pub fn reports(&self) -> impl Iterator<Item = Report> + use<> {
        let state = self.0;
        Kind::ALL
            .into_iter()
            .map(move |kind| Report {
                kind,
                data: state[kind as usize],
            })
            .filter(|report| report.data != [0; 8])
    }

    /// Reports that release everything.
    pub fn releases(&self) -> impl Iterator<Item = Report> + use<> {
        self.reports()
            .map(|Report { kind, .. }| Report { kind, data: [0; 8] })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_what_is_held() {
        let released = |kind| Report { kind, data: [0; 8] };
        let shift = Report {
            kind: Kind::Keyboard,
            data: [2, 0, 0, 0, 0, 0, 0, 0],
        };
        let drag = Report {
            kind: Kind::Mouse,
            data: [1, 5, 250, 0, 0, 0, 0, 0],
        };
        let button = Report {
            kind: Kind::Mouse,
            data: [1, 0, 0, 0, 0, 0, 0, 0],
        };

        let mut held = Held::default();
        assert!(held.is_empty());
        assert!(!held.is_changed_by(&released(Kind::Keyboard)));
        assert!(held.is_changed_by(&shift));
        held.update(&shift);
        assert!(!held.is_changed_by(&shift));

        assert!(held.is_changed_by(&drag));
        held.update(&drag);
        // The same movement twice moves twice as far.
        assert!(held.is_changed_by(&drag));
        assert!(!held.is_changed_by(&button));
        assert_eq!(held.reports().collect::<Vec<_>>(), [shift, button]);
        assert_eq!(
            held.releases().collect::<Vec<_>>(),
            [released(Kind::Keyboard), released(Kind::Mouse)]
        );

        for release in held.releases() {
            assert!(held.is_changed_by(&release));
            held.update(&release);
        }
        assert!(held.is_empty());
    }

    #[test]
    fn survives_the_conversion_to_bytes() {
        for kind in Kind::ALL {
            let report = Report {
                kind,
                data: [1, 2, 3, 4, 5, 6, 7, 8],
            };
            assert_eq!(Report::from_bytes(report.to_bytes()), Some(report));
        }
        assert_eq!(Report::from_bytes([4, 0, 0, 0, 0, 0, 0, 0, 0]), None);
    }
}
