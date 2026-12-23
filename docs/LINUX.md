# Linux

The Linux build has the same features as the Windows build:

- `eframe`/`egui` window with readings, settings, and in-app confirmation
  dialogs.
- StatusNotifierItem tray icon through `ksni`. Closing the window hides it;
  the tray menu has **Open GUI** and **Exit Monitor**.
- Tray colors: red = UPS not connected, yellow = automatic shutdown off,
  green = automatic shutdown armed.
- HID UPS access through `/dev/hidraw*`.
- Real shutdown and cancel through the system `shutdown` command.
- XDG autostart for **Start with Linux**.
- GitHub release update checks and in-app update restart for the AppImage.

**Status:** the Linux code is implemented. The Linux test suite passes, and
the AppImage passes `--help`, `--once`, and a GUI startup test. The backend has
not been tested with a physical UPS, a real tray host, or a real shutdown on
this development machine. Use the checklist below before you rely on it.

## Requirements

- Linux x86_64 with X11 or Wayland.
- A working OpenGL or EGL driver. The GUI uses `eframe` with the Glow renderer.
- A StatusNotifierItem tray host. KDE Plasma, XFCE, Cinnamon, and many other
  desktops provide one. GNOME needs an AppIndicator or StatusNotifier
  extension.
- The UPS must expose a HID Power Device top-level collection: usage page
  0x84, usage 0x04 (UPS).
- Read access to `/dev/hidraw*`. See [HID permissions](#hid-permissions).
- `curl` or `wget` for automatic update downloads.

The app does not run as root and does not install a driver.

## Run

Build or download `ups-monitor-x86_64.AppImage`, then:

```bash
chmod +x ups-monitor-x86_64.AppImage
./ups-monitor-x86_64.AppImage
```

The command-line modes work the same way:

```bash
./ups-monitor-x86_64.AppImage --once
./ups-monitor-x86_64.AppImage --test --interval 2
./ups-monitor-x86_64.AppImage --monitor
./ups-monitor-x86_64.AppImage --config /path/to/ups-monitor.conf
```

When the app runs from an AppImage, the autostart entry uses the `APPIMAGE`
path, not the temporary mount path.

Click the hamburger button in the top-left corner and choose **App Settings**
to open the **Appearance**, **Updates**, and **Debug** sections. **Appearance**
sets the theme to **Light**, **Dark**, or **System**. **Back to Monitor**
returns to the main view. Right-click the tray icon and choose **Check For
Updates** to open the Updates section and check at once. The **Updates**
section checks GitHub Releases. Automatic checks
are on by default and run at startup and every 24 hours. When a newer release
is found, the app downloads the new AppImage, replaces the running AppImage
after exit, and starts it again. The AppImage folder must be writable. A
pending shutdown pauses update checks until you cancel it.

## HID permissions

A normal user usually cannot open `/dev/hidrawN`. Install a udev rule. The
example rule is for the tested CyberPower SX650U (`0764:0501`):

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

Unplug and replug the UPS, then start the app as your normal user. The example
uses `TAG+="uaccess"`, which gives the active desktop user access without
making the device world-readable. If your distribution does not use
systemd-udevd `uaccess`, use a `MODE`/`GROUP` rule for a trusted group instead.
Do not make the device world-writable.

For another UPS, find its IDs with `lsusb` or:

```bash
udevadm info --attribute-walk --name=/dev/hidraw0
```

Then change `idVendor` and `idProduct` in the rule.

If permission is denied, the app prints an example rule with the IDs it found
and does not try to run as root.

## How the Linux HID backend works

1. It lists `/sys/class/hidraw/hidraw*` and reads each device's `uevent` for
   the product name and vendor/product IDs.
2. It reads the report descriptor from
   `/sys/class/hidraw/hidrawN/device/report_descriptor`. If that file is not
   available, it uses the `HIDIOCGRDESCSIZE` and `HIDIOCGRDESC` ioctls.
3. It parses the descriptor itself and finds the top-level UPS collection and
   the standard usages: AC present, discharging, charge, runtime, input and
   output voltage, and load.
4. It reads input reports with `HIDIOCGINPUT`. If the kernel or device does
   not support that ioctl, it falls back to non-blocking reads of unsolicited
   input reports.
5. It opens the first matching UPS. Other HID devices are ignored.

Only the first matching UPS is used. A UPS that exposes only feature reports,
vendor-specific usages, or a non-HID protocol can show `unavailable` fields or
may not be found. The monitor never substitutes a guessed value.

## Shutdown

The default is log-only mode (no shutdown). Enable **Debug Logging** to record
the decision in the log. To enable a real shutdown, turn on automatic shutdown,
choose **Real shutdown**, and save. The **Shut down now** button is a separate
manual action and always asks for confirmation.

The backend runs the system `shutdown` command:

- `shutdown -P now "message"` for a zero warning period.
- `shutdown -P +N "message"` for a warning period, where N is rounded up to
  whole minutes.
- `shutdown -c` to cancel. The monitor runs this automatically if AC power
  returns during an automatic shutdown.

A normal desktop session may ask for permission through polkit. A headless
session needs root or a polkit rule that permits the user. The app does not
install a polkit rule and does not run the GUI as root. If the command is
denied, the app shows the error, writes it to the log when **Debug Logging**
is on, and does not retry in a loop.

The `shutdown` command must be present in one of the usual system paths or on
`PATH`. Most distributions provide it through systemd, sysvinit, or another
init package.

## Autostart

Turn on **Start with Linux** and save. The app writes:

```text
${XDG_CONFIG_HOME:-$HOME/.config}/autostart/ups-monitor.desktop
```

The entry runs the app with the current config file and `--startup`. With
**Start with Linux** and **Start minimized to tray** on, the window starts
hidden only when the autostart entry launches the app. A manual launch always
shows the window. If the tray is unavailable, the window stays visible so the
app is not left hidden with no way to reopen it.

To remove the entry, turn off **Start with Linux** and save, or delete the
desktop file.

## Build

Install Rust and the X11, Wayland, OpenGL, and EGL development packages. On
Ubuntu or Debian:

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

The binary is `target/release/ups-monitor`.

### AppImage

Download `linuxdeploy` and `appimagetool`, then build:

```bash
mkdir -p tools
curl -fL -o tools/linuxdeploy-x86_64.AppImage \
  https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage
curl -fL -o tools/appimagetool-x86_64.AppImage \
  https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
chmod +x tools/*.AppImage

LINUXDEPLOY="$PWD/tools/linuxdeploy-x86_64.AppImage" \
APPIMAGETOOL="$PWD/tools/appimagetool-x86_64.AppImage" \
bash packaging/linux/build-appimage.sh
```

The result is `release/linux/ups-monitor-x86_64.AppImage`. The GitHub Actions
workflow `.github/workflows/linux.yml` runs the tests, builds the AppImage, and
uploads it as an artifact. A `v*` tag creates a GitHub Release.

## Test checklist for Linux

The boxes are unchecked because the Linux backend has not been tested on real
hardware in this repository yet.

- [ ] App finds the UPS and shows AC, charge, runtime, voltage, and load.
- [ ] Unplug AC: on-battery shows; values change; no false shutdown.
- [ ] Unplug USB: status becomes `UNAVAILABLE`; no shutdown.
- [ ] Save settings; restart; settings persist.
- [ ] A second launch exits and does not start a second monitor.
- [ ] Close hides the window; tray icon stays.
- [ ] Tray menu has **Open GUI** and **Exit Monitor**.
- [ ] Tray colors: red with no UPS, yellow with automatic shutdown off, green
      with it armed.
- [ ] Debug Logging is off by default, and no log or status file is created
      while the app runs.
- [ ] Log-only mode writes one decision when Debug Logging is on and does not
      shut down.
- [ ] Real shutdown waits for the warning and shuts down.
- [ ] Cancel stops a pending shutdown.
- [ ] **Start with Linux** writes the autostart entry; the next login starts
      the app.
- [ ] **Start minimized to tray** (with **Start with Linux** on) opens
      without a visible window from the autostart entry; a manual launch shows
      the window.
- [ ] AppImage runs on a clean Ubuntu and Fedora system.
- [ ] AppImage works on both X11 and Wayland.

CI checks only compilation, unit tests, AppImage packaging, and `--help`. It is
not a hardware or desktop test.
