# Linux packaging

This folder contains the Linux desktop entry, scalable SVG icon, 256x256 PNG
icon, AppImage launcher, an example udev rule, and the AppImage build script.
They are not used by the Windows build.

## Build

Install Rust and the X11/Wayland/OpenGL build dependencies. On Ubuntu or
Debian:

```bash
sudo apt-get update
sudo apt-get install -y \
  build-essential pkg-config patchelf desktop-file-utils \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libx11-dev libxcursor-dev libxrandr-dev libxi-dev \
  libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libgl1-mesa-dev libegl1-mesa-dev
```

Build the binary:

```bash
cargo build --release
./target/release/ups-monitor
```

The GUI uses eframe, winit, OpenGL or EGL, X11, and Wayland. The graphics
backend is loaded at run time, so a working desktop and OpenGL driver are
needed.

The command-line modes also work:

```bash
./target/release/ups-monitor --once
./target/release/ups-monitor --test
./target/release/ups-monitor --monitor
```

## AppImage

The build script needs `linuxdeploy` and `appimagetool`. Download the
continuous AppImages:

```bash
mkdir -p tools
curl -fL -o tools/linuxdeploy-x86_64.AppImage \
  https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage
curl -fL -o tools/appimagetool-x86_64.AppImage \
  https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
chmod +x tools/*.AppImage
```

Build:

```bash
LINUXDEPLOY="$PWD/tools/linuxdeploy-x86_64.AppImage" \
APPIMAGETOOL="$PWD/tools/appimagetool-x86_64.AppImage" \
bash packaging/linux/build-appimage.sh
```

The result is `release/linux/ups-monitor-x86_64.AppImage`. The script also
writes the Linux README, config example, udev rule, license, and SHA-256
checksum to `release/linux/`. It uses `ups-monitor.png` for the AppImage
`.DirIcon` and keeps `ups-monitor.svg` as the scalable menu icon.

The script calls the tools with `--appimage-extract-and-run` when they are
`.AppImage` files, so FUSE is not required. You can also set
`APPIMAGE_EXTRACT_AND_RUN=1`.

`linuxdeploy` collects the shared libraries that the binary links to. The
AppImage does not include the GPU driver or the X11/Wayland server. A system
with a working desktop and OpenGL stack is required. Mesa software rendering
(`LIBGL_ALWAYS_SOFTWARE=1`) can help on a machine without a GPU driver.

## HID permissions

Linux exposes the UPS as `/dev/hidrawN`. By default, only root can open it.
Install the example rule for the tested CyberPower SX650U:

```bash
sudo cp packaging/linux/99-ups-monitor.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
sudo udevadm trigger
```

Unplug and replug the UPS, then start the app as your normal user. The rule
uses `TAG+="uaccess"`, which grants the active desktop user access without
making the device world-readable. On a system that does not use
systemd-udevd `uaccess`, replace the tag with a `MODE`/`GROUP` rule for a
trusted group. Do not make the device world-writable.

Change `idVendor` and `idProduct` for another UPS. Find the values with:

```bash
lsusb
udevadm info --attribute-walk --name=/dev/hidraw0
```

The app does not run as root.

## Shutdown permissions

The Linux backend asks the system to schedule a shutdown. The exact mechanism
is systemd/logind or the `shutdown` command. A normal desktop user may not
have permission. If a real shutdown is denied, the app shows the error. Enable
**Debug Logging** to write it to the log.

Configure your distribution's polkit policy or use a small privileged helper
if you need unattended shutdown. The app does not install a polkit rule. Do
not run the whole GUI as root.

The default is log-only mode (no shutdown). Enable **Debug Logging** to write
the decision to the log. Test with a high threshold before you enable real
shutdown.

## Tray icon and autostart

The tray icon uses the freedesktop StatusNotifierItem specification through
`ksni`. KDE Plasma, XFCE, Cinnamon, and many other desktops show it. GNOME may
need an AppIndicator or StatusNotifier extension. If no tray host is
available, the app warns and keeps the window usable.

**Start with Linux** writes `~/.config/autostart/ups-monitor.desktop` when you
save the setting. The entry passes `--startup`. **Start minimized to tray**
starts hidden in the tray only when the autostart entry launches the app; a
manual launch always shows the window. Both settings need no administrator
rights.

When the app runs from an AppImage, the autostart entry must use the AppImage
path, not the temporary mounted binary. The Linux startup code uses the
`APPIMAGE` environment variable when it is set. Check the generated autostart
file after you save the setting.

## CI

`.github/workflows/linux.yml` runs the tests and release build on Ubuntu,
builds the AppImage with `linuxdeploy` and `appimagetool`, and uploads the
AppImage, checksum, and support files as an artifact. A `v*` tag creates a
GitHub Release with those files.

The CI build is not a hardware test. Test the AppImage on a Linux desktop with
your UPS before you publish it.

## Notes

- The AppImage is an x86_64 build.
- The udev rule is an example, not a universal rule.
- The app does not install itself. It uses the network only to check GitHub
  Releases for updates and download a newer AppImage.
- **Debug Logging** is off by default. When off, the app does not create or
  write log or status files while it runs.
- The AppImage build is not tested on real UPS hardware in CI.
