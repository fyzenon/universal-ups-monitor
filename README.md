# Universal UPS Monitor

**A small, safe-by-default monitor for USB HID UPSes on Windows and Linux, with a tray icon, on-battery alerts, and optional automatic shutdown.**

[![Latest release](https://img.shields.io/github/v/release/fyzenon/universal-ups-monitor?label=latest%20release)](https://github.com/fyzenon/universal-ups-monitor/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Platforms](https://img.shields.io/badge/platform-Windows%2010%2F11%20%7C%20Linux%20x86__64-555)

> **100% AI-coded.** Every part of this project — code, tests, documentation,
> and release tooling — was written by an AI coding agent (Freebuff). No part
> is hand-written. See [Credits](#credits).

## What it does

Universal UPS Monitor reads a USB HID UPS directly through documented HID
APIs (Windows HID or Linux hidraw). It shows AC power, battery state, charge,
remaining runtime, input and output voltage, and load in a small window and
tray icon. It installs no driver, changes no power settings, and sends no
telemetry. It uses the network only to check GitHub Releases for updates.

**Read-only by default.** Automatic shutdown is off until you enable both
`enable_shutdown = true` and `dry_run = false` and set a threshold. The
**Shut down now** button is a separate manual action.

## Key features

- **Live UPS readings**: AC present, on battery, charge %, runtime, input and
  output voltage, load, and the connected device. Each value shows its source.
  Missing values show as `unavailable`; the app never guesses.
- **Tray icon colors**: red means the UPS is not connected or the reading is
  stale; yellow means connected with automatic shutdown off; green means
  connected and armed for a real shutdown.
- **On-battery notification (Windows)**: the **Notify When On Battery** toggle
  in **App Settings** is ON by default. When the UPS switches to battery, the
  app shows a Windows notification (toast) and plays the notification sound.
  If notifications are off, it plays the system alert sound instead. It fires
  once when the state changes to on-battery — not on every poll, and not again
  while the UPS stays on battery.
- **Automatic shutdown**: battery threshold, delay after threshold, warning
  period, log-only (dry run) or real shutdown, a latch that stops repeats, and
  automatic cancel when AC returns. A pending shutdown shows **Cancel
  shutdown** in the window.
- **Start with OS**: on Windows, a current-user Run entry starts
  `ups-monitor.exe` directly with `--startup` (no PowerShell, no wrapper
  script). At startup the app repairs a missing or stale entry path, rewrites
  an old entry that has no `--startup` in the correct form, and removes old
  PowerShell or script wrappers for the app. Task Manager can still enable or
  disable the startup item. On Linux, an XDG autostart entry passes `--startup`
  too.
- **Start minimized to tray**: start hidden in the tray, with no window, when
  the startup entry launches the app. The app also recognizes a logon launch
  from an old Run entry or Startup folder item that has no `--startup`, so the
  window stays hidden at logon and the entry is repaired to include
  `--startup`. A manual launch always shows the window. An update that restarts
  the app while it is still hidden keeps the hidden start.
- **Updates**: checks GitHub Releases at startup and every 24 hours. It
  downloads a newer release, verifies the release asset SHA-256 digest,
  applies it, and restarts. On Windows this uses WinHTTP and built-in ZIP
  unpacking — no PowerShell. On Linux it replaces the AppImage.
- **Appearance**: Light, Dark, and System themes.
- **Privacy-friendly debugging**: **Debug Logging** is off by default, so no
  log or status files are created while it runs.
- **Command-line modes**: `--once`, `--test`, `--monitor`, `--config`,
  `--startup`, `--help`, and `--version`. `--once` and `--test` are always
  read-only. `--startup` is for the startup entry; a logon launch from an old
  startup entry without the flag is also detected. A manual launch always
  shows the window.

## Supported UPS models and protocols

The app looks for USB HID Power Device top-level collections with usage page
`0x84` (Power Device) and usage `0x04` (UPS). It reads the HID report
descriptor and uses standard usages:

| Reading | HID usage |
| --- | --- |
| AC present | Page `0x85`, usage `0xD0` |
| Discharging / on battery | Page `0x85`, usage `0x45` (derived from AC present if absent) |
| Battery charge | Page `0x85`, usage `0x66` (`RemainingCapacity`), then `0x65` (`RelativeStateOfCharge`), then `0x64` (`AbsoluteStateOfCharge`) |
| Remaining runtime | Page `0x85`, usage `0x68` (`RunTimeToEmpty`), then `0x69` (`AverageTimeToEmpty`) |
| Input and output voltage | Page `0x84`, usage `0x30` (`Voltage`), using the `Input` (`0x1A`) and `Output` (`0x1C`) link collections when present |
| Load | Page `0x84`, usage `0x35` (`PercentLoad`) |

- **Tested model:** CyberPower SX650U (`VID_0764 PID_0501`, product
  "ST Series") on Windows 11. All readings above were confirmed, including a
  controlled AC-unplug test on 2026-12-14 (see
  [`docs/controlled-test.log`](docs/controlled-test.log)).
- **May work with:** other USB UPSes that follow the HID Power Device
  specification, such as models from APC, CyberPower, Eaton, and Tripp Lite.
  It is not universal, and only the CyberPower SX650U has been tested.
- **Not supported:** serial, proprietary, network, and vendor-specific UPSes.
  A UPS that exposes only feature reports or non-standard usages may show
  `unavailable` fields or may not be found.
- **Limits:** if several HID UPSes are connected, only the first one is used.
  The app never reads the PC's internal battery and never substitutes a value.
  If the descriptor does not label the voltage collections, the first voltage
  is used for input and the second for output, and the source says
  `role inferred`.
- **Linux hardware status:** the Linux build passes its test suite and AppImage
  smoke tests, but it has not yet been tested with a physical UPS. See
  [`docs/LINUX.md`](docs/LINUX.md).

## Download and install

Get the latest release from
[GitHub Releases](https://github.com/fyzenon/universal-ups-monitor/releases/latest).
Each release provides exactly two files:

### Windows 10/11 x64

Download **`ups-monitor-windows-x64.zip`**, unzip it, and run
`ups-monitor.exe`. There is no installer and no administrator requirement for
normal use. The zip includes `README.md`, `ups-monitor.conf.example`,
`LICENSE`, and docs.

### Linux x86_64

Download **`ups-monitor-x86_64.AppImage`**, make it executable, and run it:

```bash
chmod +x ups-monitor-x86_64.AppImage
./ups-monitor-x86_64.AppImage
```

Requirements: X11 or Wayland, a working OpenGL or EGL driver, and a
StatusNotifierItem tray host (KDE, XFCE, Cinnamon, and others; GNOME needs an
AppIndicator or StatusNotifier extension). Give your user read access to the
UPS hidraw device with a udev rule. For the tested CyberPower SX650U:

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

Then unplug and replug the UPS. Change the vendor and product IDs for another
model. More details are in [`docs/LINUX.md`](docs/LINUX.md).

SHA-256 hashes for both files are in the release notes.

## Quick start

1. Start the app: run `ups-monitor.exe` on Windows, or the AppImage on Linux.
2. Check that the main window shows **ONLINE**, AC present, charge, and
   runtime. For a read-only check from a terminal:

   ```bash
   ups-monitor.exe --once                  # Windows
   ./ups-monitor-x86_64.AppImage --once    # Linux
   ```

   Use `--test` (optionally `--interval 2`) to print readings every few
   seconds. Both modes never start or cancel a shutdown.
3. Open **App Settings** from the hamburger button (three lines, top-left):
   - **Appearance**: theme.
   - **Notifications** (Windows): **Notify When On Battery**, on by default.
   - **Updates**: automatic update checks and **Check For Updates**.
   - **Debug**: **Debug Logging**, off by default.
4. On the main window, turn on **Start with Windows** (or **Start with Linux**)
   and optionally **Start minimized to tray** (hidden at logon when the startup
   entry or an old startup entry starts the app), then click **Save settings**.
5. Automatic shutdown is off by default. Read [Safety](#safety) first, then
   enable the threshold and choose **Real shutdown**, or leave **Log only** to
   test. Closing the window hides it; the tray icon stays. Right-click the
   tray icon for **Open GUI**, **Check For Updates**, and **Exit Monitor**.

Use `--config PATH` to load a config file, or place `ups-monitor.conf` next to
the app. `--help` shows all options.

## Configuration

Copy [`ups-monitor.conf.example`](ups-monitor.conf.example) to
`ups-monitor.conf`. All keys are optional, and the defaults are safe. The GUI
writes the same file (comments are not kept). Relative `log_path` and
`status_path` values are resolved from the config file's folder.

| Key | Default | Meaning |
| --- | --- | --- |
| `poll_interval_seconds` | `5` | Read interval in seconds. |
| `stale_after_seconds` | `30` | A reading older than this is stale and cannot trigger shutdown. |
| `shutdown_threshold_percent` | `off` | Battery percentage at or below which automatic shutdown starts. `off` disables the threshold. |
| `shutdown_delay_seconds` | `0` | Wait after the threshold before shutdown. `0` means no delay. |
| `shutdown_warning_seconds` | `30` | Warning period passed to the platform shutdown operation. Linux rounds up to whole minutes. |
| `dry_run` | `true` | Never shut down. With Debug Logging on, logs "would shut down". |
| `enable_shutdown` | `false` | Explicit switch for real shutdown. Requires `dry_run = false`. |
| `start_with_os` | `false` | Start with Windows (Run entry) or Linux (XDG autostart). `start_with_windows` is accepted as a legacy alias. |
| `start_minimized` | `false` | Start hidden in the tray when the startup entry launches the app (`--startup`, or a detected logon launch from an old startup entry). A manual launch always shows the window. |
| `auto_check_updates` | `true` | Check GitHub Releases at startup and every 24 hours. A found update is downloaded, verified, applied, and restarted. |
| `notify_when_on_battery` | `true` | Windows: show a notification and play the notification sound when the UPS switches to battery. Fires once on the change to on-battery, not on every poll. This is the **Notify When On Battery** toggle in App Settings. |
| `debug_logging` | `false` | Write the log and status files while the app runs. When off, no log or status files are created or written. |
| `theme` | `system` | App appearance: `light`, `dark`, or `system` (follow the desktop preference). |
| `latch_reset_seconds` | `60` | After a trigger, the latch clears only when AC returns and charge is above threshold + 5% (capped at 100%) for this long. |
| `log_path` | `ups-monitor.log` | Appended log file, used when `debug_logging = true`. |
| `status_path` | `ups-status.txt` | Status file, replaced each poll, used when `debug_logging = true`. |

The GUI shows `dry_run` and `enable_shutdown` as one choice: **Log only** sets
`dry_run = true` and `enable_shutdown = false`; **Real shutdown** sets
`dry_run = false` and `enable_shutdown = true`.

## Safety

- **Read-only by default.** Automatic shutdown requires a threshold,
  `enable_shutdown = true`, and `dry_run = false`.
- **Controlled test passed on 2026-12-14** (read-only): AC was unplugged for
  about 22 seconds. AC went absent, on-battery went yes, charge fell, runtime
  fell, input voltage fell to 0 V, and everything returned to online when AC
  came back. The log is in
  [`docs/controlled-test.log`](docs/controlled-test.log).
- **Before relying on real shutdown:** test with a high threshold and a
  warning period. Check that the readings change correctly on battery, that
  USB disconnect shows `UNAVAILABLE` and does not shut down, and that
  **Cancel shutdown** (or `shutdown /a` on Windows, `shutdown -c` on Linux)
  works during a pending shutdown.
- **Stale or incomplete readings never shut down.** If AC state or charge is
  missing, the reading is stale, or the AC/discharging flags disagree, the
  shutdown timer is cancelled.
- **Latch:** after a trigger, the latch stays engaged until AC returns and the
  charge recovers for `latch_reset_seconds`.
- Only the first HID UPS is used. Check the UPS battery health before relying
  on runtime.
- **Windows privilege:** real shutdown needs `SeShutdownPrivilege`; the app
  enables it when present. Otherwise run elevated.
- **Linux privilege:** the `shutdown` command needs root or a polkit rule that
  permits your user for a desktop session.

## Troubleshooting

| Problem | What to check |
| --- | --- |
| UPS not found / **UPS not connected** | The UPS must be a USB HID Power Device (usage page `0x84`, usage `0x04`), not serial, network, or vendor-specific. On Linux, install the udev rule, replug the UPS, and check `/dev/hidraw*` access. |
| Some fields show **Unavailable** or **UNKNOWN** | The descriptor may use vendor-specific usages or only feature reports. Try `--once` to see which field is missing and why. The app does not guess values. |
| Readings show **STALE** or **UNAVAILABLE** | The USB cable may be loose or the device stopped answering. No shutdown can trigger until a complete, fresh read returns. |
| No on-battery notification | On Windows, check that **Notify When On Battery** is on in **App Settings** (default on) and that `notify_when_on_battery = true` is not overridden in the config. Check **Windows Settings > System > Notifications**; when notifications are off, the app plays the system alert sound instead. Check volume and the Windows sound scheme. The alert fires only when the state changes to on-battery. |
| No sound with the notification | Check the Windows notification sound setting and your volume. If toasts are disabled, the app uses the system alert sound. |
| Start with Windows does not start the app | Check **Task Manager > Startup Apps** for **UPS Monitor** and enable it. The Run entry runs `ups-monitor.exe --config <path> --startup` directly — no PowerShell and no wrapper script. The window starts hidden when the startup entry or an old startup entry without `--startup` starts the app and **Start minimized to tray** is on. At startup the app repairs a stale or missing entry path, rewrites an old entry without `--startup`, and removes old wrapper entries. |
| Window opens at logon or a manual launch stays hidden | On Windows, **Start minimized to tray** hides the window when the launch comes from the startup entry. The app recognizes the current Run entry (`--startup`), an old Run entry without `--startup` with the same arguments, and a bare Run entry or Startup folder item that starts right after the shell starts at logon. A manual launch, such as a double-click on `ups-monitor.exe`, always shows the window. To check the logon behavior, sign out and sign in again, then look for the tray icon and no window. |
| Automatic shutdown does not trigger | Check the shutoff threshold is set, **Enable automatic shutdown** is on, and **Real shutdown** is selected (or `dry_run = false` and `enable_shutdown = true`). The reading must be complete and fresh, AC absent, charge at or below the threshold, and the latch not engaged. Use Debug Logging and **Log only** to see the decision. |
| Shutdown request fails | On Windows the process may lack shutdown privilege; run elevated. On Linux the `shutdown` command may need root or a polkit rule. Use **Cancel shutdown** if a warning is pending. |
| Update check or update fails | The app needs network access to GitHub. The app folder must be writable because an update replaces program files there; user config and logs are kept. Updates require a matching SHA-256 digest from the release. Try **Check For Updates** in App Settings. |
| Linux tray icon is missing | The desktop needs a StatusNotifierItem host; GNOME needs an AppIndicator or StatusNotifier extension. Without a tray host, closing the window exits the app. |
| AppImage will not start | Run `chmod +x ups-monitor-x86_64.AppImage`. The system needs X11 or Wayland and a working OpenGL or EGL driver. |
| Need logs | **Debug Logging** is off by default. Turn it on in **App Settings** to write `ups-monitor.log` and `ups-status.txt`. |

## Build from source

**Windows** (Rust with the `x86_64-pc-windows-gnu` target and MinGW-w64 binutils
`as`/`dlltool` on `PATH`):

```bash
rustup toolchain install stable-x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

**Linux** (Rust and the X11, Wayland, OpenGL, and EGL development packages):

```bash
cargo build --release
```

See [`docs/LINUX.md`](docs/LINUX.md) and
[`release/README.md`](release/README.md) for the AppImage and Windows release
packaging steps. Do not commit binaries; releases provide only
`ups-monitor-windows-x64.zip` and `ups-monitor-x86_64.AppImage`.

## License

MIT. See [`LICENSE`](LICENSE).

## Credits

- **Author and maintainer:** [fyzenon](https://github.com/fyzenon)
- **100% AI-coded:** all code, tests, documentation, and release scripts were
  written with Freebuff, an AI coding agent.
- **Built with:** Rust and open-source crates — `windows-sys` and `flate2`
  (Windows), `eframe`/`egui`, `ksni`, and `libc` (Linux). AppImage packaging
  uses `linuxdeploy` and `appimagetool`; releases are built with GitHub
  Actions.
- **Hardware tested:** CyberPower SX650U on Windows 11.
