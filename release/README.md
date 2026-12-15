# Release files

This folder holds files for GitHub Releases. Git ignores the binaries.

## Windows

Run:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/package-windows.ps1
```

The script builds the GNU x64 release and writes:

- `release/windows/ups-monitor.exe`
- `release/windows/ups-monitor-windows-x64.zip`

Upload the zip to a GitHub Release. Do not commit it.

## Linux

Build the AppImage on Linux:

```bash
LINUXDEPLOY="$PWD/tools/linuxdeploy-x86_64.AppImage" \
APPIMAGETOOL="$PWD/tools/appimagetool-x86_64.AppImage" \
bash packaging/linux/build-appimage.sh
```

The output is:

- `release/linux/ups-monitor-x86_64.AppImage`
- `release/linux/ups-monitor-x86_64.AppImage.sha256`
- `release/linux/README.md` (Linux guide)
- `release/linux/ups-monitor.conf.example`
- `release/linux/99-ups-monitor.rules`
- `release/linux/LICENSE`

Upload the AppImage and checksum to the same GitHub Release. The CI workflow
is set up to build the AppImage. See `docs/LINUX.md` for permissions and
testing.
