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

This branch uses a Seeed Studio XIAO nRF52840 as a USB receiver. In dongle mode both halves transmit their own 4 × 5 matrix directly over 2.4 GHz. The receiver runs RMK on the combined matrix, including chords across halves. Each half repeats held keys every 100 ms. The receiver releases only the silent half after 500 ms.

Flash all three boards from the same build. The previous HID relay firmware is incompatible. The left half owns the persistent layout and Vial settings. On activation it sends a complete snapshot to RAM on the receiver. This includes all five layers, hand positions, macros, combos, tap dances and timing settings. The receiver checks the format and dimensions and decodes the complete update before installing it. A replacement receiver needs the same firmware and shared key. The BLE profiles stay on the keyboard.

The halves keep a 200 ms BLE control link in direct mode. The left checks the receiver once a second while active. After a minute without input it announces light sleep and checks every 15 seconds. The receiver accepts right-hand input throughout this longer interval. Key changes transmit immediately on either half. The sender keeps the crystal running for 40 ms after a key change. Background checks alone release it as soon as the slot finishes.

### Deep sleep in dongle mode

On battery power, each half enters nRF52840 System OFF after 30 minutes of inactivity. If the receiver stops responding or reports USB suspend, the timeout drops to five minutes since the last activity. When that time has already elapsed, the left allows another 30 seconds to notify the right. The firmware checks the deadline roughly every ten seconds. An always-powered port that never signals suspend uses the 30-minute limit.

**Wake either half first.** System OFF stops the radio and waking resets the controller. The firmware scans the switches before starting Bluetooth and loading the layout. It queues the wake press and its release so a held key or modifier behaves like a normal press. A very short tap that ends before the firmware starts can still be missed. The other half stays asleep until you press one of its keys. Waking the computer alone cannot wake a powered-down keyboard. A half plugged into USB stays awake. Switching to a Bluetooth or wired profile cancels the dongle timer.

After flashing, bring both halves online together once in dongle mode. The right remembers the receiver address. Before System OFF the left tells the receiver to keep its active layout available for the right. A waking right half can then type directly while the left sleeps, even during BLE discovery. It checks the receiver identity before sending keys. The BLE link uses a short interval during discovery and returns to 200 ms in direct mode.

If the receiver lost power or reset, wake the left to reload the layout from flash. Also wake the left for Vial and profile changes. A right half waking by itself uses the last receiver response to select its idle timeout, defaulting to five minutes until contact.

The receiver reports suspend in the existing acknowledgement. The halves send mode and connection status on changes and exchange relative sleep deadlines so their uptime counters can differ. The app needs no update. Flash both halves and the receiver together.

If the receiver disappears, the halves return to local key processing so the Bluetooth selection keys still work. Select a Bluetooth profile to connect without a dongle. To reconnect a previously absent receiver in dongle mode, press and release a harmless key such as Shift and wait for the red LED to turn off. That first press may only trigger synchronization.

These keys select the connection, and the keyboard remembers it:

| Vial         | `keyboard.toml`  | Connection                        |
| ------------ | ---------------- | --------------------------------- |
| DONGLE       | `User8`          | Dongle                            |
| BT0 to BT2   | `User0`–`User2`  | Bluetooth                         |
| SWITCH       | `User6`          | Toggles between USB and Bluetooth |

By default, they are in the first row of the `adjust` layer. A keymap saved in the keyboard survives flashing, so if you have already used the keyboard, add them in Vial.

The red LED stays on until the first configuration has been installed.

Vial requests through the dongle go to the left half. Configuration writes trigger a fresh snapshot after a short delay to group consecutive edits. The receiver keeps no persistent copy. The initial Vial request can take up to a polling interval. The Vial matrix tester on the left cannot see right-hand presses that travel directly to the receiver.

Wake the keyboard before opening Vial to avoid waiting up to 15 seconds for the first check. Frequent polling stops 65 seconds after the last request. Vial also works over a USB cable, even if the dongle is selected, and over Bluetooth.

The first build creates `dongle.key`, the secret shared by the three boards. Keep it private and retain it across builds. All three firmware images contain it. Do not publish them.

`cargo make test` runs the host tests, including packet loss, right-half restarts, snapshot transfer, and a cross-half layer change.

### Hardware checks for this experimental branch

1. Save a Vial export before flashing. Start with one receiver and check typing on both halves, including simultaneous keys, home-row modifiers and layer taps across halves.
2. Remap a key through Vial, unplug the receiver and select BT0. Check the same key over Bluetooth. Edit it again over Bluetooth, select DONGLE, release the layer keys and verify the edit after synchronization.
3. Power-cycle the receiver and check that the layout returns. Disconnect one half while holding a modifier and check for stuck keys. Test a second receiver separately before trying both in range.
4. With both halves on battery, test immediate input on either half after two minutes. After 30 minutes with the PC awake, check current on each half. Wake only the right, type, and hold a modifier while waking the left. Repeat in reverse order. Verify cross-half chords, held-key release, Vial and profile switching after reconnection. Repeat after power-cycling the receiver and confirm it waits for the left.
5. Test USB suspend and a physically unplugged dongle separately. Check for System OFF after five minutes idle. Repeat with one half charging, then with a held key. Confirm the attached or held half stays awake. Test the Bluetooth and wired profiles separately. Use an external current meter without a debugger to verify actual consumption.

## Battery in the Windows tray

A small program shows the battery of both halves in the notification area, over Bluetooth, over a USB cable and with the dongle. The left battery in the icon belongs to the left half. A battery turns red at 20 % and gray if its level is unknown. Point at the icon to see the numbers.

A charging half turns green even below 20%, and the tooltip shows “charging” beside its percentage. The tooltip also shows the approximate age of each reading (seconds, minutes or hours, capped at 18h+). Right-click the icon and enable *Show voltage* to see millivolts for each half. This setting defaults to off, persists across restarts and leaves CSV logging unchanged.

Enable *Show estimated time left* to see an estimate for each half in the tooltip. It ships disabled and works independently of voltage display and CSV logging. It needs firmware that reports sample ages. While enabled, the app saves at most one percentage per half every 30 minutes for up to seven days in the current user's registry. Turning it off clears the history.

The tooltip shows *learning* until there are at least six samples spanning four hours and a sustained drop of five percentage points. The estimate projects the measured trend to zero, including breaks between uses. Charging or a ten-point rise resets that half's history. Estimates disappear during charging and after 15 minutes without fresh measurements. Changes in usage or voltage under load can affect the estimate.

While active, both halves sample the XIAO nRF52840 charge pin (P0.17, active low) with the battery voltage every 30 seconds. Each voltage reading averages eight ADC conversions. The percentage uses a three-sample median, exponential smoothing and a two-point threshold to limit jitter. Charging transitions and long sleep reset the filter. The LiPo curve is approximate.

Light sleep pauses battery sampling after one minute in dongle mode or five minutes in Bluetooth and wired modes. In Bluetooth and wired modes the BLE interval between halves also changes from 7.5 ms to 200 ms. Activity restores the active interval and triggers fresh readings. In direct mode the BLE control link stays at 200 ms until System OFF.

The tray keeps the last known values, including charging status. The first key press can reach the dongle before fresh readings arrive, so press another key on the left a few seconds later to refresh both readings. Update all three boards and the tray app together.

Right-click the icon and select *Log battery to CSV* to append new samples to %LOCALAPPDATA%\TotemTray\battery.csv until unchecked or the app exits. The file records estimated UTC sample time, source, side, mV, percentage and charging status. Logging uses existing reports without extra radio requests. The dongle receives measurements with matrix reports. A long idle period leaves gaps in the log.

For a comparison, use the same firmware, similar starting voltage and equal periods of typing or idle time on Bluetooth and the dongle. Compare each half separately after equal rest times off the charger. Voltage alone cannot establish current draw or runtime.

Install tray version 1.2 or newer. Older apps can display charging levels above 100%.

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
