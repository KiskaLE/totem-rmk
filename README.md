# Totem RMK firmware

Firmware for a wireless Totem split keyboard built with RMK and an nRF52840 controller. The keyboard connects over Bluetooth, over USB, or over its own 2.4 GHz link to a [USB dongle](#dongle).

## Build

Install [Rustup](https://rustup.rs/) and Cargo Make, then build all UF2 images:

```sh
cargo install cargo-make
cargo make uf2
```

The build creates `totem-central.uf2`, `totem-peripheral.uf2`, and `totem-dongle.uf2`. Put each board into bootloader mode and copy the matching image to its USB drive.

Keyboard hardware, layers, and debounce are configured in `keyboard.toml`.

## Dongle

The dongle is a Seeed Studio XIAO nRF52840 plugged into the computer, no other parts are needed. It only passes on what the keyboard sends. The keymap stays in the keyboard, and the keyboard still works over Bluetooth without the dongle.

Flash `totem-dongle.uf2` to the dongle and `totem-central.uf2` to the central half. Every computer can have its own dongle with the same image. If more of them are in range, the keyboard uses the one that answers first.

These keys select the connection, and the keyboard remembers it:

| Vial         | `keyboard.toml`  | Connection                        |
| ------------ | ---------------- | --------------------------------- |
| DONGLE       | `User8`          | Dongle                            |
| BT0 to BT2   | `User0`–`User2`  | Bluetooth                         |
| SWITCH       | `User6`          | Toggles between USB and Bluetooth |

By default, they are in the first row of the `adjust` layer. A keymap saved in the keyboard survives flashing, so if you have already used the keyboard, add them in Vial.

The red LED of the dongle is on until the first key press arrives. The battery level and Vial aren't available through the dongle.

The first build creates `dongle.key`, the secret that protects the link. Keep it, because the keyboard and its dongles have to be built with the same key. The images of the central half and the dongle contain it too, so don't publish them.

`cargo make test` tests the link on the computer, including interference and restarts of the dongle.

## Quick tap

Set `quick_tap_term = "120ms"` under `[behavior.morse]` in `keyboard.toml`,
then rebuild and flash the central half. Tapping an MT/LT key and pressing it
again within this interval holds its tap action for host auto-repeat.
Use `"0ms"` to disable it. The effective interval is capped at the key's hold
timeout. This is independent of Flow Tap and is a build-time setting, not a
Vial setting.
