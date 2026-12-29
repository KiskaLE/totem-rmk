//! Convert the receiver's RMK output to USB HID reports.
use rmk::hid::Report as HidReport;
use totem_link::{Kind, Report};

pub fn convert(report: HidReport) -> Report {
    let mut data = [0; 8];
    let kind = match report {
        HidReport::KeyboardReport(report) => {
            data[0] = report.modifier;
            data[2..].copy_from_slice(&report.keycodes);
            Kind::Keyboard
        }
        HidReport::MouseReport(report) => {
            data[0] = report.buttons;
            let movement = [report.x, report.y, report.wheel, report.pan];
            data[1..5].copy_from_slice(&movement.map(|distance| distance as u8));
            Kind::Mouse
        }
        HidReport::MediaKeyboardReport(report) => {
            data[..2].copy_from_slice(&report.usage_id.to_le_bytes());
            Kind::Media
        }
        HidReport::SystemControlReport(report) => {
            data[0] = report.usage_id;
            Kind::System
        }
    };
    Report { kind, data }
}
