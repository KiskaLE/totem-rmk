const ONLINE: u32 = 30 * 60;
const AWAY: u32 = 5 * 60;

pub fn timeout(host: Option<bool>) -> u32 {
    match host {
        None => 0, // USB and Bluetooth profiles
        Some(true) => ONLINE,
        Some(false) => AWAY,
    }
}

pub fn deadline(timeout: u32, last_input: u32, not_before: u32) -> Option<u32> {
    (timeout != 0).then(|| last_input.saturating_add(timeout).max(not_before))
}

pub fn needs_sync(sent: Option<Option<u32>>, deadline: Option<u32>, idle: u32) -> bool {
    match (sent, deadline) {
        (Some(Some(old)), Some(new)) => old != new && (new < old || new - old >= 30 || idle >= 30),
        _ => sent != Some(deadline),
    }
}

// Zero cancels the timer. Expired deadlines must still arm the peer.
pub fn remaining(now: u32, deadline: Option<u32>) -> u16 {
    deadline.map_or(0, |time| time.saturating_sub(now).clamp(1, ONLINE) as u16)
}

pub fn peer_deadline(now: u32, seconds: u16) -> u32 {
    if seconds == 0 {
        0
    } else {
        now.saturating_add(seconds as u32)
    }
}

pub fn peer_due(now: u32, deadline: u32, last_input: u32) -> bool {
    deadline != 0 && now >= deadline && now.saturating_sub(last_input) >= 60
}
