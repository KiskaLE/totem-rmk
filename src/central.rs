#![no_main]
#![no_std]

mod dongle;

use rmk::macros::rmk_central;

#[rmk_central]
mod keyboard_central {
    use crate::dongle::DongleLink;

    #[before_ble]
    fn wake_keys() {
        crate::dongle::capture_wake(&mut p, false);
    }

    #[controller(poll)]
    fn dongle_link() -> DongleLink {
        // By default, a connection occupies the radio for the whole interval between its events.
        let shorter_events = stack.command(::nrf_sdc::vendor::NordicEventLengthSet::new(2_500));
        DongleLink::new(mpsl, &mut rng_gen, shorter_events, false)
    }
}
