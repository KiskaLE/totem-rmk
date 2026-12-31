use embassy_time::Duration;

// trouble-host 0.5.1 uses bt-hci 0.6.0's 10 ms units for both legacy scan
// commands. The controller reads the raw values in 625 us units (minimum 4).
// Use the original continuous ScanConfig timing for the first connection,
// then listen for 10% of each interval while waiting for the other half.
pub const INTERVAL: Duration = Duration::from_secs(1);

pub fn window(low_duty: bool) -> Duration {
    if low_duty {
        Duration::from_millis(100)
    } else {
        INTERVAL
    }
}
