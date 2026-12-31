//! Both halves have independent clocks. Only the left knows the selected
//! profile and the receiver's USB state. Relay a relative deadline over BLE.
use core::sync::atomic::{AtomicU32, Ordering};
use embassy_time::Instant;

mod policy;
static LAST_INPUT: AtomicU32 = AtomicU32::new(0);
static TIMEOUT: AtomicU32 = AtomicU32::new(0);
static NOT_BEFORE: AtomicU32 = AtomicU32::new(0);
static PEER_DEADLINE: AtomicU32 = AtomicU32::new(0);

fn now() -> u32 {
    Instant::now().as_secs() as u32
}

pub fn activity() {
    LAST_INPUT.store(now(), Ordering::Release);
}

/// Called by the left only. A receiver disappearing is not a keystroke.
pub fn host(available: Option<bool>) {
    let timeout = policy::timeout(available);
    let old = TIMEOUT.swap(timeout, Ordering::AcqRel);
    if old != timeout {
        // Allow pending BLE writes to reach the other half even if the
        // shorter deadline has already passed when the computer sleeps.
        NOT_BEFORE.store(now().saturating_add(30), Ordering::Release);
        if old == 0 || timeout > old {
            activity();
        }
        #[cfg(feature = "split")]
        if old == 0 || timeout == 0 {
            crate::split::ble::central::update_activity_time();
        }
        super::MODE.signal(super::DIRECT.load(Ordering::Acquire));
    }
}

pub fn selected() -> bool {
    TIMEOUT.load(Ordering::Acquire) != 0
}

pub fn deadline() -> Option<u32> {
    let timeout = TIMEOUT.load(Ordering::Acquire);
    policy::deadline(
        timeout,
        LAST_INPUT.load(Ordering::Acquire),
        NOT_BEFORE.load(Ordering::Acquire),
    )
}

pub(crate) fn remaining(deadline: Option<u32>) -> u16 {
    policy::remaining(now(), deadline)
}

// Coalesce typing bursts, but send the final deadline once things quiet down.
pub(crate) fn needs_sync(sent: Option<Option<u32>>, deadline: Option<u32>) -> bool {
    policy::needs_sync(sent, deadline, now().saturating_sub(LAST_INPUT.load(Ordering::Acquire)))
}

pub(crate) fn receive(seconds: u16) {
    let deadline = policy::peer_deadline(now(), seconds);
    PEER_DEADLINE.store(deadline, Ordering::Release);
}

pub fn due(right: bool) -> bool {
    let time = now();
    if right {
        let deadline = PEER_DEADLINE.load(Ordering::Acquire);
        // Give a right-hand press time to reach the central and extend the deadline.
        policy::peer_due(time, deadline, LAST_INPUT.load(Ordering::Acquire))
    } else {
        deadline().is_some_and(|deadline| time >= deadline)
            && matches!(
                crate::state::get_connection_type(),
                crate::state::ConnectionType::Dongle
            )
    }
}

pub fn can_stop() -> bool {
    #[cfg(feature = "storage")]
    if !crate::channel::FLASH_CHANNEL.is_empty() || FLASH_BUSY.load(Ordering::Acquire) {
        return false;
    }
    crate::channel::KEY_EVENT_CHANNEL.is_empty() && super::DONGLE_CHANNEL.is_empty() && !super::SNAPSHOT.signaled()
}

#[cfg(feature = "storage")]
static FLASH_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "storage")]
pub(crate) struct FlashGuard;
#[cfg(feature = "storage")]
impl FlashGuard {
    pub fn start() -> Self {
        FLASH_BUSY.store(true, Ordering::Release);
        Self
    }
}
#[cfg(feature = "storage")]
impl Drop for FlashGuard {
    fn drop(&mut self) {
        FLASH_BUSY.store(false, Ordering::Release);
    }
}
