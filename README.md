# UPS Monitor for CyberPower SX650U (Windows)

A small Windows monitor for the CyberPower SX650U UPS. It reads the
UPS HID Power Device directly with documented Windows HID APIs. It does not
install a driver, change power settings, use the network, or send telemetry.

**Status: read-only by default.** Automatic shutdown requires both
`enable_shutdown = true` and `dry_run = false`. The GUI's **Shut down now**
button is a separate manual action. The controlled on-battery test passed on
2026-12-14. See "Controlled test result".

## What this UPS exposes on this PC

Investigated on 2026-12-14 on Windows 11 (build 26300), with PowerPanel
Personal installed and running.

| Check | Result |
| --- | --- |
| Device Manager / PnP | `CyberPower Battery Backup`, `HID\VID_0764&PID_0501` |
| Driver | `oem46.inf`, provider CyberPower, version 1.2.0.0 (2006). The INF only renames the HID device; it binds no function driver. |
| `Get-CimInstance Win32_Battery` | empty |
| `root\wmi:BatteryStatus` | empty |
| Battery-class interfaces (`GUID_DEVCLASS_BATTERY`) | 0 |
| HID top-level collection | Usage Page 0x84 (Power Device), Usage 0x04 (UPS), product string "ST Series" |
| Input report 0x22 | `ACPresent` (page 0x85 usage 0xD0), `Discharging` (0x45), `Charging` (0x44), `BelowRemainingCapacityLimit` (0x42), `FullyDischarged` (0x43), `FullyCharged` (0x46) |
| Input report 0x20 | `RemainingCapacity` (page 0x85 usage 0x66), 0..100% |
| Input report 0x21 | `RunTimeToEmpty` (page 0x85 usage 0x68), seconds |
| Input report 0x23 | input voltage (page 0x84 usage 0x30, link collection 3), output voltage (same usage, link collection 4) |
| Input report 0x25 | `PercentLoad` (page 0x84 usage 0x35) |

Observed on AC: AC present = yes, on battery = no, charge = 100%, runtime =
1250 s (~20.8 min), input = 123 V, output = 123 V, load = 30%.

**Conclusion:** Windows' battery stack does not expose this UPS. The UPS HID
collection does expose all three required values, through documented HID
usages. The monitor reads that collection. It never reads the PC's internal
battery and never substitutes a value.

## Controlled test result

On 2026-12-14, with the read-only test running every 2 seconds, the UPS input
cable was unplugged for about 22 seconds. The log shows:

```text
2026-12-14 16:50:43.537 [INFO] ... ac=absent on_battery=yes charge=99% runtime=1374s input=0V output=120V load=26% summary=ON BATTERY ...
2026-12-14 16:50:59.534 [INFO] ... ac=absent on_battery=yes charge=98% runtime=1361s input=0V output=120V load=26% summary=ON BATTERY ...
2026-12-14 16:51:05.270 [INFO] summary changed: Some(OnBattery) -> Online
```

The AC flag changed, the charge fell 100% -> 99% -> 98%, the runtime fell
1374 -> 1358 s, and the input voltage fell 123 V -> 0 V. After the input cable
was plugged back in, the AC flag returned and the summary returned to ONLINE.
This confirms the three required readings change correctly. The full log is in
`controlled-test.log`.

## Requirements

- Windows 10 or 11.
- The UPS must appear as `HID\VID_0764&PID_0501` with usage page 0x84 usage 0x04.
- Rust (rustup) with the `x86_64-pc-windows-gnu` target. The build is per-user;
  no administrator rights are needed to build or to monitor.
- No driver install. PowerPanel Personal may stay installed and running; the
  HID collection is opened with shared access.

## Build

```bash
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu
cargo build --release
```

The build needs `dlltool` and `as` from a MinGW-w64 binutils. If the build
stops with `dlltool could not create import library`, put a MinGW-w64 `bin`
folder on `PATH` first. For example, after extracting WinLibs:

```bash
export PATH="/c/tools/winlibs/mingw64/bin:$PATH"
cargo build --release
```

This is a build-time tool only; the resulting `.exe` does not need MinGW at
run time.

The binary is `target/release/ups-monitor.exe`.

## Run

Start the GUI and taskbar icon (the default):

```bash
target/release/ups-monitor.exe
```

The window shows the UPS readings and the shutdown settings. Closing the
window hides it; the taskbar icon stays. Click the icon to open the window
again. Right-click the icon for **Open GUI** and **Exit Monitor**.

The taskbar icon color shows the state:

| Color | Meaning |
| --- | --- |
| Red | UPS not connected, or the reading is stale. |
| Yellow | UPS connected, but automatic shutdown is off (threshold off, `enable_shutdown = false`, or `dry_run = true`). |
| Green | UPS connected and automatic shutdown is on. |

**Save settings** writes the same `ups-monitor.conf` and updates the running
monitor. **Shut down now** is a manual action: it asks for confirmation and
then calls the Windows shutdown API. It does not depend on the automatic
threshold settings.

If an automatic or manual shutdown starts, the window shows **Cancel shutdown**.
Click it to call `AbortSystemShutdown` (the same operation as `shutdown /a`).
The monitor keeps the shutdown latch engaged, so it does not immediately
trigger again.

The GUI has no console window. `--test`, `--once`, and `--monitor` keep their
console output.

Read one sample:

```bash
target/release/ups-monitor.exe --once
```

Print readings every 5 seconds (read-only test mode):

```bash
target/release/ups-monitor.exe --test
```

Headless background monitor (writes `ups-status.txt` and `ups-monitor.log`):

```bash
target/release/ups-monitor.exe --monitor
```

Use a config file:

```bash
target/release/ups-monitor.exe --config ups-monitor.conf
```

`--gui` and `--tray` are accepted as explicit names for the default GUI mode.

## Configuration

Copy `ups-monitor.conf.example` to `ups-monitor.conf`. All keys are optional.
The defaults are safe: threshold off, dry run on, real shutdown off.

| Key | Default | Meaning |
| --- | --- | --- |
| `poll_interval_seconds` | 5 | Read interval. |
| `stale_after_seconds` | 30 | A reading older than this is stale and cannot trigger shutdown. |
| `shutdown_threshold_percent` | `off` | Charge threshold. `off` disables the threshold. |
| `shutdown_delay_seconds` | 0 | Wait after the threshold before shutdown. 0 means no delay. |
| `shutdown_warning_seconds` | 30 | Warning period passed to Windows shutdown. |
| `dry_run` | `true` | Log "would shut down" and never shut down. |
| `enable_shutdown` | `false` | Explicit switch for real shutdown. Requires `dry_run = false`. |
| `latch_reset_seconds` | 60 | After a trigger, the latch clears only when AC returns and charge is above threshold + 5% (capped at 100%) for this long. |
| `log_path` | `ups-monitor.log` | Appended log file. |
| `status_path` | `ups-status.txt` | Status file, replaced each poll. |

## Status file

`ups-status.txt` is replaced every poll. It shows the value, the source, and
the read state. Example:

```text
UPS Monitor status
Updated: 2026-12-14 16:45:00
Device: ST Series (VID_0764 PID_0501)
Device path: \\?\hid#vid_0764&pid_0501#7&30da75a&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}
Read: OK
Summary: ONLINE
AC present: yes [HID report 0x22, page 0x85 usage 0xD0, link collection 2]
On battery: no [HID report 0x22, page 0x85 usage 0x45, link collection 2]
Battery charge: 100% [HID report 0x20, page 0x85 usage 0x66, link collection 1]
Remaining runtime: 1250 s (20.8 min) [HID report 0x21, page 0x85 usage 0x68, link collection 1]
Input voltage: 123 V [HID report 0x23, page 0x84 usage 0x30, link collection 3]
Output voltage: 123 V [HID report 0x23, page 0x84 usage 0x30, link collection 4]
Load: 30% [HID report 0x25, page 0x84 usage 0x35, link collection 4]
Shutdown: disabled (threshold not set)
Dry run: yes
Latch: not engaged
```

If a value is missing, the line says `unavailable (reason)`. If the device is
gone, the read state says `UNAVAILABLE`. If the last complete read is too old,
it says `STALE`. The monitor never prints a guessed value.

## Log file

`ups-monitor.log` is appended. Each line has a local timestamp, the values,
and the source of the AC, charge, and runtime values:

```text
2026-12-14 16:45:00.123 [INFO] device="ST Series" ac=present on_battery=no charge=100% runtime=1250s input=123V output=123V load=30% summary=ONLINE | ac_src=HID report 0x22, page 0x85 usage 0xD0, link collection 2 charge_src=HID report 0x20, page 0x85 usage 0x66, link collection 1 runtime_src=HID report 0x21, page 0x85 usage 0x68, link collection 1
```

The log grows without rotation. Use a longer poll interval or delete the file
when it is large.

## Controlled test (passed)

1. Start the read-only test:

   ```bash
   target/release/ups-monitor.exe --test --interval 2
   ```

2. Confirm the output shows `ac=present on_battery=no`, a charge value, and a
   runtime value.

3. Unplug the UPS input cable from the wall. Keep the USB cable connected.
   Wait 20-30 seconds.

4. Confirm the output changes to `ac=absent on_battery=yes` and that charge
   and runtime change. If they do not change, stop. Do not enable shutdown.

5. Plug the UPS input cable back in. Confirm `ac=present on_battery=no`.

6. The test passed on 2026-12-14. Real shutdown is now available, but it is
   still off by default. Set `enable_shutdown = true` and `dry_run = false`
   only after you have read the safety checklist.

## Safety checklist

- [ ] `--once` shows AC present, charge, and runtime.
- [ ] `--test` updates every interval.
- [x] Controlled test: unplug AC, see on-battery, charge/runtime change (passed 2026-12-14).
- [x] Plug AC back in, see online (passed 2026-12-14).
- [ ] USB disconnect: unplug the USB cable, status shows `UNAVAILABLE`, no shutdown.
- [ ] Sleep/resume: resume, status shows `STALE` or `UNAVAILABLE` until a fresh read.
- [x] Dry run: cross the threshold, see one "would shut down" line, not a loop (unit test `threshold_triggers_once`).
- [x] Latch: AC returns and charge recovers, latch clears after the configured time (unit test `latch_clears_after_ac_return_and_recovery`).
- [ ] Real shutdown: only after all of the above. Use a high threshold and a warning period for the first test.
- [ ] To cancel a pending Windows shutdown, run `shutdown /a` in a command prompt.
- [ ] Keep the log and status file on a local disk.
- [ ] Do not run as administrator unless real shutdown needs it.
- [ ] Check the UPS battery health before relying on runtime.

## Dependencies and privileges

- `windows-sys` 0.101 (Microsoft, official Rust bindings). It provides the
  documented SetupAPI, HID, kernel32, GDI, shell, and window calls. No runtime
  install and no GUI crate.
- No other crates. No network access, telemetry, or auto-update.
- Build-time: Rust toolchain and MinGW-w64 binutils (`dlltool`, `as`). No
  administrator rights.
- Monitoring and dry run: normal user.
- Real shutdown: `InitiateSystemShutdownExW` needs `SeShutdownPrivilege`.
  On the test PC this privilege is present but disabled; the app enables it at
  shutdown time. If it is not assigned, run elevated. The app logs the error
  and does not retry in a loop.
- Cancel shutdown: `AbortSystemShutdownW` needs the same privilege.

## Limitations

- The real shutdown call was not executed during development. Test it with a
  high threshold and a warning period before you rely on it.
- The cancel button was tested with no real shutdown pending. The successful
  cancel path uses `AbortSystemShutdownW`; test it with a real pending shutdown
  before you rely on it.
- The app matches `VID_0764 PID_0501`. Other CyberPower models may need a
  different product ID or report layout.
- The app does not read the PC's internal battery and does not use
  `GetSystemPowerStatus`.
- If the HID descriptor changes, fields become `unavailable`; the app does not
  guess.
- The app does not control the UPS beeper or any UPS settings.
- The latch is in memory. A restart clears it.
- The log has no rotation.
- The GUI has no installer, no autostart entry, and no single-instance guard.
  Start it from a shortcut or the Startup folder if you want it at logon.
- The taskbar icon uses the standard notification area. Windows may put it in
  the overflow area; drag it onto the taskbar to keep it visible.
