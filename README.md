# Totem RMK firmware

Firmware for a wireless Totem split keyboard built with RMK and an nRF52840 controller.

## Build

Install [Rustup](https://rustup.rs/) and Cargo Make, then build both UF2 images:

```sh
cargo install cargo-make
cargo make uf2
```

The build creates `totem-central.uf2` and `totem-peripheral.uf2`. Put each half into bootloader mode and copy the matching image to its USB drive.

Keyboard hardware, layers, and debounce are configured in `keyboard.toml`.

## Quick tap

Set `quick_tap_term = "120ms"` under `[behavior.morse]` in `keyboard.toml`,
then rebuild and flash the central half. Tapping an MT/LT key and pressing it
again within this interval holds its tap action for host auto-repeat.
Use `"0ms"` to disable it. The effective interval is capped at the key's hold
timeout. This is independent of Flow Tap and is a build-time setting, not a
Vial setting.
