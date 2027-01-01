//! Preserve the first matrix transitions while the receiver loads its layout.
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};

mod keys;
pub(crate) use keys::WakeKeys;

static PRESSED: AtomicU32 = AtomicU32::new(0);
static WAITING: AtomicBool = AtomicBool::new(false);
static ROUTED: Signal<crate::RawMutex, ()> = Signal::new();

pub fn capture(right: bool, samples: [[u8; 5]; 3]) {
    PRESSED.store(WakeKeys::sample(right, samples).0, Ordering::Release);
    // The peripheral already queues its input until standalone or BLE routing starts.
    WAITING.store(!right, Ordering::Release);
}

pub(crate) fn take() -> WakeKeys {
    WakeKeys(PRESSED.swap(0, Ordering::AcqRel))
}

pub(crate) fn route_ready() {
    if WAITING.swap(false, Ordering::AcqRel) {
        ROUTED.signal(());
    }
}

pub(crate) async fn wait_for_route() {
    if WAITING.load(Ordering::Acquire) {
        // Keep local profile switching available even if the dongle is unplugged.
        let _ = with_timeout(Duration::from_millis(1200), ROUTED.wait()).await;
        WAITING.store(false, Ordering::Release);
    }
}
