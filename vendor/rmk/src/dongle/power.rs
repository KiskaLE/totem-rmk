//! Both halves have independent clocks. Only the left knows the selected
//! profile and the receiver's USB state. Relay a relative deadline over BLE.
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use embassy_time::Instant;

mod policy;

// The peripheral uses a separate peer record for the receiver address.
// Only write flash on first use or when the user changes receivers.
pub(crate) const RECEIVER_SLOT: u8 = 1;
static RESUMING: AtomicBool = AtomicBool::new(false);
static STANDALONE_ONLINE: AtomicBool = AtomicBool::new(false);
pub(crate) static RIGHT_DIRECT: AtomicBool = AtomicBool::new(false);
static ADDRESS: embassy_sync::blocking_mutex::Mutex<crate::RawMutex, core::cell::Cell<Option<[u8; 6]>>> =
    embassy_sync::blocking_mutex::Mutex::new(core::cell::Cell::new(None));

pub fn set_resuming(value: bool) {
    RESUMING.store(value, Ordering::Release);
}

pub fn standalone_host(online: bool) {
    STANDALONE_ONLINE.store(online, Ordering::Release);
}

pub(crate) fn resuming() -> bool {
    RESUMING.load(Ordering::Acquire)
}

pub(crate) fn load_receiver(address: [u8; 6]) {
    ADDRESS.lock(|cell| cell.set(Some(address)));
}

pub fn can_resume() -> bool {
    RIGHT_DIRECT.load(Ordering::Acquire) && ADDRESS.lock(|cell| cell.get().is_some())
}

pub(crate) fn expect_shutdown() -> bool {
    let deadline = PEER_DEADLINE.load(Ordering::Acquire);
    deadline != 0 && deadline <= now().saturating_add(20)
}

pub(crate) async fn resume(address: [u8; 6]) {
    set_resuming(true);
    RIGHT_DIRECT.store(true, Ordering::Release);
    super::DONGLE_CHANNEL.send(super::DongleCommand::Resume(address)).await;
}

pub(crate) async fn continue_standalone() -> bool {
    if let Some(address) = ADDRESS.lock(|cell| cell.get())
        && (resuming() || expect_shutdown())
    {
        resume(address).await;
        return true;
    }
    false
}

#[cfg(all(feature = "storage", feature = "split"))]
pub async fn remember_receiver(address: [u8; 6]) {
    if ADDRESS.lock(|cell| cell.get()) != Some(address) {
        use crate::{channel::FLASH_CHANNEL, split::ble::PeerAddress, storage::FlashOperationMessage};
        FLASH_CHANNEL
            .send(FlashOperationMessage::PeerAddress(PeerAddress::new(
                RECEIVER_SLOT,
                true,
                address,
            )))
            .await;
        load_receiver(address);
    }
}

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
        if deadline == 0 && resuming() && can_resume() {
            let idle = time.saturating_sub(LAST_INPUT.load(Ordering::Acquire));
            return idle >= policy::timeout(Some(STANDALONE_ONLINE.load(Ordering::Acquire)));
        }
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
