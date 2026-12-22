# Universal UPS Monitor

A small monitor for USB HID Power Device UPSes on Windows and Linux. It reads
the UPS directly with documented HID APIs through Windows HID or Linux
hidraw. It does not install a driver, change power settings, or send telemetry.
It uses the network only to check GitHub Releases for updates when automatic
checks are on or when you click **Check For Updates**.

**Status: read-only by default.** Automatic shutdown requires both
`enable_shutdown = true` and `dry_run = false`. The GUI's **Shut down now**
button is a separate manual action. The controlled on-battery test passed on
2026-12-14. See "Controlled test result". **Debug Logging** is off by default;
when it is off, the app does not write log or status files while it runs.

**Platforms:** Windows 10/11 and Linux x86_64 (X11 or Wayland). Linux is
distributed as an AppImage. The Windows backend is hardware-tested. The Linux
build passes its test suite and the AppImage smoke tests, but it has not yet
been tested with a physical UPS here; see [docs/LINUX.md](docs/LINUX.md).

## Download

Get the latest release from
[GitHub Releases](https://github.com/fyzenon/universal-ups-monitor/releases/latest).
Each release provides only two files:

- `ups-monitor-windows-x64.zip` for Windows 10/11 x64. Unzip it and run
  `ups-monitor.exe`.
- `ups-monitor-x86_64.AppImage` for Linux x86_64. Make it executable and run
  it.

SHA-256 hashes for both files are in the release notes.

## Supported UPSes

The monitor scans all present HID devices and uses any top-level collection
with usage page 0x84 (Power Device) and usage 0x04 (UPS). It reads the HID
report descriptor to find the report IDs and link collections for the standard
usages:

- AC present: page 0x85 usage 0xD0.
- Discharging: page 0x85 usage 0x45. If the descriptor does not expose it,
  on-battery is derived from AC present.
- Charge: page 0x85 usage 0x66 (`RemainingCapacity`), then 0x65
  (`RelativeStateOfCharge`), then 0x64 (`AbsoluteStateOfCharge`).
- Runtime: page 0x85 usage 0x68 (`RunTimeToEmpty`), then 0x69
  (`AverageTimeToEmpty`).
- Input and output voltage: page 0x84 usage 0x30 (`Voltage`), using the
  `Input` (0x1A) and `Output` (0x1C) link collections when present.
- Load: page 0x84 usage 0x35 (`PercentLoad`).

This covers many USB UPSes from APC, CyberPower, Eaton, Tripp Lite, and
others that follow the HID Power Device specification. It is not universal:
serial, proprietary, network, and vendor-specific UPSes are not supported.
A UPS that exposes only feature reports or non-standard usages may show
`unavailable` fields or may not be found. If the descriptor does not label
the Input or Output collection, the first voltage is used for input and the
second for output, and the source says `role inferred`. If several HID UPSes
are connected, the first one found is used. Only the CyberPower SX650U has
been tested, on Windows.

## Tested UPS: CyberPower SX650U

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
[`docs/controlled-test.log`](docs/controlled-test.log).

## Requirements

### Windows

- Windows 10 or 11.
- The UPS must appear as a HID Power Device (usage page 0x84 usage 0x04).
- Rust (rustup) with the `x86_64-pc-windows-gnu` target. The build is per-user;
  no administrator rights are needed to build or to monitor.
- No driver install. PowerPanel Personal may stay installed and running; the
  HID collection is opened with shared access.

### Linux

- Linux x86_64 with X11 or Wayland, an OpenGL or EGL driver, and a
  StatusNotifierItem tray host (KDE, XFCE, Cinnamon, and others; GNOME needs
  an AppIndicator or StatusNotifier extension).
- The UPS must appear as a HID Power Device (usage page 0x84 usage 0x04).
- Read access to `/dev/hidraw*`. Install the example udev rule for the tested
  CyberPower SX650U, or make an equivalent rule for your UPS. The app does not
  run as root.
- Real shutdown uses the system `shutdown` command. A desktop session normally
  asks for permission through polkit; a headless session needs root or a
  polkit rule. Log-only mode needs no extra permission.

## Linux

Download or build `ups-monitor-x86_64.AppImage`, then run it:

```bash
chmod +x ups-monitor-x86_64.AppImage
./ups-monitor-x86_64.AppImage
```

The Linux GUI has the same readings, settings, confirmation dialogs, tray menu,
tray colors, startup option, and cancel path as the Windows GUI. Closing the
window hides it; the tray icon stays. If no StatusNotifierItem host is
available, the app warns and closing the window exits.

Install the udev rule before the first run. Change the vendor and product IDs
for another UPS:

```bash
sudo cp packaging/linux/99-ups-monitor.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
sudo udevadm trigger
```

If you downloaded only the AppImage, create
`/etc/udev/rules.d/99-ups-monitor.rules` with this line instead:

```text
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="0764", ATTRS{idProduct}=="0501", TAG+="uaccess"
```

Then unplug and replug the UPS. Check the command-line modes first:

```bash
./ups-monitor-x86_64.AppImage --once
./ups-monitor-x86_64.AppImage --test
```

See [docs/LINUX.md](docs/LINUX.md) for permissions, shutdown policy, the
autostart entry, and the full test checklist.

## Build

### Windows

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

### Linux

Install the build dependencies on Ubuntu or Debian:

```bash
sudo apt-get update
sudo apt-get install -y \
  build-essential pkg-config patchelf desktop-file-utils \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libx11-dev libxcursor-dev libxrandr-dev libxi-dev \
  libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libgl1-mesa-dev libegl1-mesa-dev
cargo build --release
```

The binary is `target/release/ups-monitor`. To build the AppImage locally,
download `linuxdeploy` and `appimagetool`, then run:

```bash
LINUXDEPLOY="$PWD/tools/linuxdeploy-x86_64.AppImage" \
APPIMAGETOOL="$PWD/tools/appimagetool-x86_64.AppImage" \
bash packaging/linux/build-appimage.sh
```

The build script creates `release/linux/ups-monitor-x86_64.AppImage`, plus a
Linux README, config example, udev rule, license, and SHA-256 checksum. The
GitHub Actions workflow runs the tests, builds the AppImage, and attaches only
the AppImage to a tagged GitHub Release.

## Release builds

### Windows

```powershell
powershell -ExecutionPolicy Bypass -File scripts/package-windows.ps1
```

This builds the GNU x64 release and writes:

- `release/windows/ups-monitor.exe`
- `release/windows/ups-monitor-windows-x64.zip`

Upload only the zip to the GitHub Release. Put its SHA-256 hash in the release
notes. Do not commit the binaries.

### Linux

Build the AppImage as shown above. The output is:

- `release/linux/ups-monitor-x86_64.AppImage`
- `release/linux/ups-monitor-x86_64.AppImage.sha256`
- `release/linux/README.md`
- `release/linux/ups-monitor.conf.example`
- `release/linux/99-ups-monitor.rules`
- `release/linux/LICENSE`

Upload only the AppImage to the same GitHub Release. Put its SHA-256 hash in
the release notes. Do not commit the binary. Each release must have only these
two downloadable files: `ups-monitor-windows-x64.zip` and
`ups-monitor-x86_64.AppImage`.

## Run

Start the GUI and tray icon (the default):

```bash
# Windows
target/release/ups-monitor.exe

# Linux
./target/release/ups-monitor
# or: ./ups-monitor-x86_64.AppImage
```

The window shows the UPS readings and the shutdown settings. Confirmation
dialogs are part of the app, not separate message boxes. Closing the window
hides it; the tray or taskbar icon stays. Click the icon to open the window
again. Right-click the icon for **Open GUI**, **Check For Updates**, and
**Exit Monitor**. **Check For Updates** opens App Settings and checks for
updates.

The tray icon color shows the state:

| Color | Meaning |
| --- | --- |
| Red | UPS not connected, or the reading is stale. |
| Yellow | UPS connected, but automatic shutdown is off (threshold off, `enable_shutdown = false`, or `dry_run = true`). |
| Green | UPS connected and automatic shutdown is armed for a real shutdown. |

**Save settings** writes the same `ups-monitor.conf` and updates the running
monitor. Settings and shutdown controls update the window and tray at once.
The next UPS reading still follows `poll_interval_seconds`. **Shut down now** is
a manual action: it asks for confirmation and then calls the platform shutdown
API or command. It does not depend on the automatic threshold settings.

**Shut down when at or below** is the battery percentage that starts automatic
shutdown. When you enable automatic shutdown, the default is 20%. **Action at
this level** has two choices. **Log only** never shuts down; with **Debug
Logging** on, it also writes the decision to the log. **Real shutdown** shuts
down the operating system. The **Enable automatic shutdown** checkbox must
also be on.

**Start with Windows** adds a current-user Run entry that starts
`ups-monitor.exe` directly when you save. It needs no PowerShell and no wrapper
script. Unchecking it removes the entry when you save. At startup, if the entry
path is missing or stale, the app updates the path and removes old PowerShell
or script wrappers for the app. Task Manager can still enable or disable the
UPS Monitor startup item. Saving other settings in the app does not override a
Task Manager choice. **Start with Linux** writes an XDG autostart
entry. **Start minimized to tray** starts the app with only the tray icon next
time; click the icon to open the window. On Windows it is disabled when **Start
with Windows** is unchecked.

Click the hamburger button (three horizontal lines) in the top-left corner of
the main window, then click **App Settings**. The App Settings view has the
**Appearance**, **Updates**, and **Debug** sections. **Appearance** sets the
theme to **Light**, **Dark**, or **System**. **System** follows the Windows or
Linux desktop preference. Theme changes apply at once and are saved. Click
**Back to Monitor** or use the hamburger button to return to the main view.

The **Updates** section has **Automatically Check For Updates** and **Check
For Updates**. The checkbox saves as soon as you change it. When automatic
checks are on, the app checks at startup and every 24 hours. When a newer
release is found, the app downloads it, checks it against the release asset SHA-256 digest, applies the changes, and restarts. The manual button checks immediately. On Windows
the update replaces the program files in the current folder, including
`ups-monitor.exe`, so that folder must be writable. On Linux the update
replaces the running AppImage file, so its folder must be writable. User
config, log, and status files are not changed. A pending shutdown pauses
update checks until you cancel it.

The **Debug** section has **Debug Logging**. It is off by default and saves
as soon as you change it. When it is off, the app does not create or write
log or status files while it runs. When it is on, the app writes `log_path`
and `status_path`.

If an automatic or manual shutdown starts, the window shows **Cancel shutdown**.
Click it to call `AbortSystemShutdown` on Windows or `shutdown -c` on Linux.
If AC power returns during an automatic shutdown, the monitor cancels it
automatically. The monitor keeps the shutdown latch engaged, so it does not
immediately trigger again.

The Windows build uses the GUI subsystem, so Windows creates no console window
at logon. `--test`, `--once`, `--monitor`, `--help`, and `--version` attach to
the parent console and keep their console output. The Windows update check and
download use WinHTTP, and ZIP unpacking runs in the app. The app does not start
PowerShell at startup or during an update.

Read one sample (read-only, never triggers a shutdown):

```bash
target/release/ups-monitor.exe --once          # Windows
./target/release/ups-monitor --once           # Linux
```

Print readings every 5 seconds (read-only test mode):

```bash
target/release/ups-monitor.exe --test          # Windows
./target/release/ups-monitor --test           # Linux
```

Headless background monitor (writes `ups-status.txt` and `ups-monitor.log`
only when Debug Logging is on):

```bash
target/release/ups-monitor.exe --monitor       # Windows
./target/release/ups-monitor --monitor        # Linux
```

Use a config file:

```bash
target/release/ups-monitor.exe --config ups-monitor.conf  # Windows
./target/release/ups-monitor --config ups-monitor.conf   # Linux
```

`--gui` and `--tray` are accepted as explicit names for the default GUI mode.
`--version` and `-V` print the app version and exit. Test and once modes are
read-only and never start or cancel a shutdown.

Only one instance can run at a time. A second launch exits without starting a
second monitor. On Windows, a second launch brings the existing GUI window to
the front when it exists.

## Configuration

Copy `ups-monitor.conf.example` to `ups-monitor.conf`. All keys are optional.
The defaults are safe: threshold off, dry run on, real shutdown off, debug
logging off. Relative `log_path` and `status_path` values are resolved from
the config file's folder.

| Key | Default | Meaning |
| --- | --- | --- |
| `poll_interval_seconds` | 5 | Read interval. |
| `stale_after_seconds` | 30 | A reading older than this is stale and cannot trigger shutdown. |
| `shutdown_threshold_percent` | `off` | Battery percentage at or below which automatic shutdown starts. `off` disables the threshold. |
| `shutdown_delay_seconds` | 0 | Wait after the threshold before shutdown. 0 means no delay. |
| `shutdown_warning_seconds` | 30 | Warning period passed to the platform shutdown operation. Linux rounds minutes up for `shutdown`. Automatic shutdown cancels if AC returns. |
| `dry_run` | `true` | Never shut down. When Debug Logging is on, log "would shut down". |
| `enable_shutdown` | `false` | Explicit switch for real shutdown. Requires `dry_run = false`. |
| `start_with_os` | `false` | Add a Windows Run entry or a Linux XDG autostart entry. The GUI sets this when you save. `start_with_windows` is accepted as a legacy alias. |
| `start_minimized` | `false` | Start hidden in the tray area when `start_with_os` is on. The GUI sets this when you save. |
| `auto_check_updates` | `true` | Check GitHub Releases for updates at startup and every 24 hours. A found update is downloaded, applied, and restarted. |
| `debug_logging` | `false` | Write the log and status files while the app runs. When off, no log or status files are created or written. |
| `theme` | `system` | App appearance: `light`, `dark`, or `system` (follow the desktop preference). |
| `latch_reset_seconds` | 60 | After a trigger, the latch clears only when AC returns and charge is above threshold + 5% (capped at 100%) for this long. |
| `log_path` | `ups-monitor.log` | Appended log file, used when `debug_logging = true`. |
| `status_path` | `ups-status.txt` | Status file, replaced each poll, used when `debug_logging = true`. |

The GUI shows `dry_run` and `enable_shutdown` as one choice: **Log only**
sets `dry_run = true` and `enable_shutdown = false`; **Real shutdown** sets
`dry_run = false` and `enable_shutdown = true`.

## Status file

When **Debug Logging** is on, `ups-status.txt` is replaced every poll. It
shows the value, the source, and the read state. When it is off (the
default), the file is not created or written. Example:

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

The exact report IDs and link collections depend on the UPS. The example above
is from the CyberPower SX650U.

If a value is missing, the line says `unavailable (reason)`. If the device is
gone, the read state says `UNAVAILABLE`. If the last complete read is too old,
it says `STALE`. The monitor never prints a guessed value.

## Log file

When **Debug Logging** is on, `ups-monitor.log` is appended. Each line has a
local timestamp, the values, and the source of the AC, charge, and runtime
values. When it is off (the default), the file is not created or written:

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
- [ ] To cancel a pending shutdown, click **Cancel shutdown** in the GUI, or
      run `shutdown /a` on Windows or `shutdown -c` on Linux.
- [ ] Keep any log and status file on a local disk.
- [ ] Do not run as administrator unless real shutdown needs it.
- [ ] Check the UPS battery health before relying on runtime.

## Repository layout

| Path | Contents |
| --- | --- |
| `src/` | Rust source. |
| `tests/` | Tests. |
| `scripts/` | Packaging scripts. |
| `packaging/linux/` | Desktop entry, icons, AppRun, udev rule, and AppImage build script. |
| `release/` | Publish-ready files. Git ignores the binaries. Releases provide only the AppImage and Windows zip; hashes go in the release notes. |
| `docs/` | Platform notes. |
| `target/` | Build output. Git ignores it. |

## Dependencies and privileges

- Windows: `windows-sys` 0.101 (Microsoft, official Rust bindings). It provides
  the documented SetupAPI, HID, kernel32, GDI, shell, and window calls. It also
  uses WinHTTP for update downloads. `flate2` unpacks the release ZIP. No
  runtime install and no GUI crate. No PowerShell is used.
- Linux: `eframe` 0.38 (egui GUI), `ksni` 0.3 (StatusNotifierItem tray), and
  `libc` for hidraw ioctls and local time. Update downloads use `curl` or
  `wget`. No telemetry.
- Build-time Windows: Rust toolchain and MinGW-w64 binutils (`dlltool`, `as`).
  No administrator rights.
- Build-time Linux: Rust toolchain and the X11, Wayland, OpenGL, and EGL
  development packages.
- Monitoring and dry run: normal user. On Linux, install a udev rule for the
  UPS hidraw device.
- Real shutdown on Windows: `InitiateSystemShutdownExW` needs
  `SeShutdownPrivilege`. On the test PC this privilege is present but disabled;
  the app enables it at shutdown time. If it is not assigned, run elevated.
  The app shows the error, writes it to the log when **Debug Logging** is on,
  and does not retry in a loop.
- Real shutdown on Linux: the system `shutdown` command needs root or a polkit
  policy that permits the user. The app shows the error, writes it to the log
  when **Debug Logging** is on, and does not retry.
- Cancel shutdown: `AbortSystemShutdownW` on Windows, `shutdown -c` on Linux;
  both need the same permission as shutdown.

## Limitations

- The Windows real shutdown call was not executed during development. Test it
  with a high threshold and a warning period before you rely on it.
- The Linux backend has not been tested with a physical UPS on this machine.
  The Linux test suite passes, and the AppImage runs `--help` and `--once`.
  A real UPS, real tray host, and real shutdown need a Linux desktop test.
- The cancel button was tested with no real shutdown pending. The successful
  cancel path uses `AbortSystemShutdownW` on Windows and `shutdown -c` on Linux;
  test it with a real pending shutdown before you rely on it.
- On Linux, the tray needs a StatusNotifierItem host. GNOME needs an extension.
  The AppImage is x86_64 and needs a working desktop OpenGL or EGL stack.
- On Linux, `shutdown` rounds the warning period up to whole minutes. A zero
  warning uses `shutdown -P now`.
- The app uses standard HID Power Device usages and `HidD_GetInputReport` on
  Windows or `HIDIOCGINPUT` and non-blocking hidraw reads on Linux.
  A UPS that uses vendor-specific usages, feature reports only, `ReadFile`
  input reports only, or a non-HID protocol will show `unavailable` fields or
  will not be found. Only the CyberPower SX650U has been tested, on Windows.
- If several HID UPSes are connected, only the first one found is used.
- The app does not read the PC's internal battery and does not use
  `GetSystemPowerStatus`.
- If the HID descriptor changes, fields become `unavailable`; the app does not
  guess.
- The app does not control the UPS beeper or any UPS settings.
- The latch is in memory. A restart clears it.
- The log has no rotation. The log and status files are written only when
  **Debug Logging** is on.
- The app runs one monitor instance at a time for each user. A second launch
  exits. The GUI has no installer. **Start with OS** uses the current-user Run
  key on Windows or an XDG autostart entry on Linux; it needs no administrator
  rights.
- The Windows taskbar icon uses the standard notification area. Windows may put
  it in the overflow area; drag it onto the taskbar to keep it visible.

## License

MIT. See [LICENSE](LICENSE).
