#![no_main]
#![no_std]

use rmk::macros::rmk_peripheral;

#[rmk_peripheral(id = 0)]
mod keyboard_peripheral {
    use crate::dongle::DongleLink;

    #[before_ble]
    fn wake_keys() {
        crate::dongle::capture_wake(&mut p, true);
    }

    #[controller(poll)]
    fn dongle_link() -> DongleLink {
        let shorter_events = stack.command(::nrf_sdc::vendor::NordicEventLengthSet::new(2_500));
        DongleLink::new(mpsl, &mut rng_gen, shorter_events, true)
    }
}

mod dongle;
