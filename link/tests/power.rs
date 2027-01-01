#[path = "../../vendor/rmk/src/dongle/power/policy.rs"]
mod policy;

use policy::*;

#[test]
fn host_loss_shortens_idle_timeout_without_restarting_it() {
    let active = deadline(timeout(Some(true)), 100, 30);
    assert_eq!(active, Some(1900));
    let suspended = deadline(timeout(Some(false)), 100, 250);
    assert_eq!(suspended, Some(400));
    assert!(needs_sync(Some(active), suspended, 0));
    // Already idle when the PC suspends. Leave time to notify the other side.
    assert_eq!(deadline(timeout(Some(false)), 100, 830), Some(830));
    assert_eq!(deadline(timeout(Some(true)), 900, 930), Some(2700));
}

#[test]
fn changing_profile_cancels_both_timers() {
    let disabled = deadline(timeout(None), 10, 0);
    assert_eq!(disabled, None);
    assert!(needs_sync(Some(Some(1800)), disabled, 0));
    assert!(needs_sync(None, disabled, 0)); // newly connected peer
    assert!(!needs_sync(Some(None), disabled, 900));
    let peer = peer_deadline(4000, remaining(12, disabled));
    assert!(!peer_due(9000, peer, 0));
}

#[test]
fn independent_clocks_and_late_right_hand_press() {
    let left = deadline(timeout(Some(true)), 10, 30);
    let right = peer_deadline(7200, remaining(110, left));
    assert_eq!(right, 8900);
    assert!(!peer_due(8899, right, 7200));
    assert!(peer_due(8900, right, 7200));
    assert!(!peer_due(8900, right, 8899));
    assert_eq!(remaining(1900, left), 1);
}

#[test]
fn typing_updates_are_coalesced_and_idle_links_stay_quiet() {
    let sent = Some(Some(1800));
    assert!(!needs_sync(sent, Some(1800), 120));
    assert!(!needs_sync(sent, Some(1805), 1));
    assert!(needs_sync(sent, Some(1805), 30));
    assert!(needs_sync(sent, Some(1830), 0));
}
