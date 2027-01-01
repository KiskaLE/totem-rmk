#[path = "../../vendor/rmk/src/split/ble/central/scan_timing.rs"]
mod scan_timing;

use bt_hci::cmd::le::{LeCreateConn, LeSetScanParams};
use bt_hci::cmd::Cmd;
use bt_hci::param::{AddrKind, BdAddr, Duration, LeScanKind, ScanningFilterPolicy};
use bt_hci::AsHciBytes;

// Match trouble-host's conversion, inferring the unit from each HCI command.
fn encode<const US: u32>(d: embassy_time::Duration) -> Duration<US> {
    Duration::from_micros(d.as_micros())
}

fn check(bytes: &[u8], low_duty: bool) {
    let interval = u16::from_le_bytes([bytes[0], bytes[1]]);
    let window = u16::from_le_bytes([bytes[2], bytes[3]]);
    assert!((4..=0x4000).contains(&interval));
    assert!((4..=interval).contains(&window));
    assert_eq!(window * if low_duty { 10 } else { 1 }, interval);
}

#[test]
fn both_legacy_commands_send_valid_scan_windows() {
    let interval = scan_timing::INTERVAL;
    for low_duty in [false, true] {
        let window = scan_timing::window(low_duty);
        let connect = LeCreateConn::new(
            encode(interval),
            encode(window),
            true,
            AddrKind::PUBLIC,
            BdAddr::default(),
            AddrKind::RANDOM,
            Duration::from_millis(200),
            Duration::from_millis(200),
            4,
            Duration::from_secs(5),
            Duration::from_u16(0),
            Duration::from_u16(0),
        );
        check(connect.params().as_hci_bytes(), low_duty);
    }

    let discovery = LeSetScanParams::new(
        LeScanKind::Passive,
        encode(interval),
        encode(scan_timing::window(true)),
        AddrKind::RANDOM,
        ScanningFilterPolicy::BasicUnfiltered,
    );
    check(&discovery.params().as_hci_bytes()[1..], true);
}
