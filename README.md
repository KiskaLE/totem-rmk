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

The dongle is a Seeed Studio XIAO nRF52840 plugged into the computer, no other parts are needed. It only connects the keyboard with the computer. The keymap stays in the keyboard, and the keyboard still works over Bluetooth without the dongle.

Flash `totem-dongle.uf2` to the dongle and `totem-central.uf2` to the central half. Both have to come from the same version of this repository. Every computer can have its own dongle with the same image. If more of them are in range, the keyboard uses the one that answers first.

These keys select the connection, and the keyboard remembers it:

| Vial         | `keyboard.toml`  | Connection                        |
| ------------ | ---------------- | --------------------------------- |
| DONGLE       | `User8`          | Dongle                            |
| BT0 to BT2   | `User0`–`User2`  | Bluetooth                         |
| SWITCH       | `User6`          | Toggles between USB and Bluetooth |

By default, they are in the first row of the `adjust` layer. A keymap saved in the keyboard survives flashing, so if you have already used the keyboard, add them in Vial.

The red LED of the dongle is on until the first key press arrives.

Vial works through the dongle too. The dongle can't contact the keyboard first, so after you open Vial, press a key that types something, for example Shift. Until then, the window of Vial doesn't respond. If you don't press anything for 20 seconds, Vial shows an error. Click *Refresh* and press a key. After that, changes go through right away. Only if you don't change anything for ten minutes, the next change needs a key press again.

Vial also works over a USB cable, even if the dongle is selected, and over Bluetooth.

The first build creates `dongle.key`, the secret that protects the link. Keep it, because the keyboard and its dongles have to be built with the same key. The images of the central half and the dongle contain it too, so don't publish them.

`cargo make test` tests the link on the computer, including interference and restarts of the dongle.

## Battery in the Windows tray

A small program shows the battery of both halves in the notification area, over Bluetooth, over a USB cable and with the dongle. The left battery in the icon belongs to the left half. A battery turns red at 20 % and gray if its level is unknown. Point at the icon to see the numbers.

A charging half turns green even below 20%, and the tooltip shows “charging” beside its percentage. While active, both halves sample the XIAO nRF52840 charge pin (P0.17, active low) with the battery voltage every 30 seconds. The percentage is an estimate based on a typical single-cell LiPo curve. A median filter rejects isolated voltage dips and spikes.

After five minutes without input, the BLE link between the halves switches from 7.5 ms to 200 ms and both halves pause battery sampling. The first key press on the right may have to wait for the next connection event. Activity restores the 7.5 ms interval and triggers fresh readings.

The tray keeps the last known values, including charging status. The first key press can reach the dongle before fresh readings arrive, so press another key a few seconds later to refresh the display. Flash both halves for this behavior.

Install tray version 1.2 or newer before flashing both halves. Older apps can display charging levels above 100%. The dongle needs no update for this feature.

Run `totem-tray.msi` to install or update the app for your Windows account. You don't need administrator rights.

Windows hides new icons behind the arrow. Drag the icon to the taskbar to see it all the time, and turn on *Start with Windows* in its menu.

Right-click the icon and choose *Low battery alert* to change the default 20% threshold or select *Off*. Windows alerts you when either half reaches or falls below the threshold. That half must recover to at least 5 percentage points above the threshold before it can trigger another alert during the same session.

The keyboard sends the levels to the dongle with every key press, so a dongle that has just been plugged in learns them from the first one. Over Bluetooth and the cable, the program asks the keyboard every five minutes, but not while Vial is open.

### Build the MSI installer

On 64-bit Windows, open PowerShell in the repository root and run

```powershell
.\tray\build.cmd
```

You can also double-click `tray\build.cmd` in File Explorer. The script uses the .NET Framework 4 C# compiler, Windows PowerShell, MakeCab and Windows Installer included with Windows. You don't need Visual Studio or Rust.

The script compiles the app to `target\tray\totem-tray.exe` and writes **`totem-tray.msi`** to the repository root. On success, it prints the installer's full path and version.

## Quick tap

Set `quick_tap_term = "120ms"` under `[behavior.morse]` in `keyboard.toml`,
then rebuild and flash the central half. Tapping an MT/LT key and pressing it
again within this interval holds its tap action for host auto-repeat.
Use `"0ms"` to disable it. The effective interval is capped at the key's hold
timeout. This is independent of Flow Tap and is a build-time setting, not a
Vial setting.
