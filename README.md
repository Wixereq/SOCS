# SOCS

Simple Open Clipping Software is a local replay recorder for Linux and Windows. It keeps the last few seconds or minutes of your screen and audio in memory and saves them as an MP4 clip when you press a shortcut. Nothing is uploaded anywhere. The desktop app and the `socs` command-line tool control the same recording engine.

## Features

- **Replay buffer:** recording stays in memory, limited by duration (2–900 seconds) and a memory budget. Press the replay shortcut to save the last part as an MP4.
- **Capture:** a full monitor or a single application window.
- **Audio:** system or application audio, plus your default microphone, mixed into one track. Window recordings can take all desktop audio instead of only that application.
- **Hardware encoding:** H.264, HEVC and AV1 through NVENC, AMF, Quick Sync or VA-API, depending on the GPU. The encoder list shows only the combinations that pass a probe on your machine. libx264 on the CPU is the fallback.
- **Clip library:** browse saved clips with thumbnails and play them back in the app.
- **Material 3 interface:** light and dark themes generated from a seed color you choose.

## Requirements

| | Linux | Windows |
|---|---|---|
| OS | A Wayland desktop with PipeWire and an XDG desktop portal (verified on KDE Plasma) | Windows 10 version 1903 or later, or Windows 11 |
| Capture | PipeWire screen-cast portal | Windows Graphics Capture |
| Audio | PipeWire | WASAPI |
| Replay shortcut | Desktop portal global shortcuts | Built in, changeable in the app |

On Windows 10 builds older than 20348, Windows draws a yellow border around the captured area. Newer builds and Windows 11 capture without it.

## Build on Linux

The Linux build is verified on Arch Linux with Rust 1.100, Node.js 26 and FFmpeg 9.1. You need:

- Rust (stable, edition 2024), Node.js with npm, a C toolchain, Clang/libclang and pkg-config
- FFmpeg 7.0–9.1 development libraries, built with libx264
- Development packages for PipeWire, GTK 3, WebKitGTK 4.1 and a system tray library (libayatana-appindicator)
- GStreamer good plugins, which WebKitGTK uses for audio output when playing clips
- PipeWire, WirePlumber and the XDG desktop portal backend for your desktop, running in your session
- For hardware encoding: your GPU's VA-API driver (Mesa for AMD, `intel-media-driver` for Intel) or the NVIDIA driver

On Arch Linux:

```sh
sudo pacman -S --needed base-devel git rust nodejs npm clang pkgconf ffmpeg \
  pipewire wireplumber gtk3 webkit2gtk-4.1 libayatana-appindicator \
  gst-plugins-good xdg-desktop-portal xdg-desktop-portal-kde
```

Replace `xdg-desktop-portal-kde` with the portal for your desktop if you don't use KDE. Other distributions need the same libraries; see the [Tauri Linux prerequisites](https://v2.tauri.app/start/prerequisites/#linux) for their package names.

Then build from the repository root:

```sh
git clone https://github.com/Wixereq/SOCS.git
cd SOCS
npm --prefix desktop ci
npm --prefix desktop run build
cargo build --locked -p socs -p socs-desktop
./target/debug/socs-desktop
```

## Build on Windows

Install the build tools from PowerShell with [winget](https://learn.microsoft.com/windows/package-manager/winget/):

```powershell
winget install Git.Git Rustlang.Rustup OpenJS.NodeJS.LTS LLVM.LLVM
winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
rustup default stable-msvc
```

| Dependency | Why |
|---|---|
| Rust with the MSVC toolchain | Compiles SOCS |
| Visual Studio Build Tools, "Desktop development with C++" | MSVC linker and Windows SDK |
| Node.js LTS with npm | Builds the frontend |
| LLVM | libclang, which generates the FFmpeg bindings |
| WebView2 Runtime | Renders the app; included with Windows 11 and current Windows 10 |
| FFmpeg 7.0–9.1, shared GPL build | Encoding, muxing and clip playback |

**FFmpeg:** you need a shared build that includes headers (`include\`), MSVC import libraries (`lib\*.lib`) and DLLs (`bin\`), built with libx264 and the hardware encoders. A `win64-gpl-shared` build from [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds/releases) has all of these. Extract it, for example to `C:\ffmpeg`. Alternatively, `vcpkg install ffmpeg[gpl,x264,nvcodec,amf,qsv]:x64-windows` works without `FFMPEG_DIR`.

Then build from the repository root, adjusting the paths for your machine:

```powershell
$env:FFMPEG_DIR = 'C:\ffmpeg'
$env:LIBCLANG_PATH = 'C:\Program Files\LLVM\bin'
$env:Path = "$env:FFMPEG_DIR\bin;$env:Path"
git clone https://github.com/Wixereq/SOCS.git
cd SOCS
npm --prefix desktop ci
npm --prefix desktop run build
cargo build --locked -p socs -p socs-desktop
.\target\debug\socs-desktop.exe
```

The FFmpeg DLLs must be on `Path` or next to the executables whenever SOCS runs, not only while building.

## Build notes

- Build the frontend before compiling the desktop app. Cargo embeds the compiled frontend into `socs-desktop`, so it needs no Vite server, but it must be rebuilt after frontend changes.
- The desktop app starts the `socs` recording engine from the same folder. Keep both executables together if you move them.
- For an optimized build, add `--release` to the Cargo command. Both executables then go in `target/release/`.

## Packaging

The package scripts build release binaries, add the `socs` engine to the package, and bundle the libraries SOCS needs.

**Linux AppImage:** install `patchelf` as well as the build dependencies (`sudo pacman -S --needed patchelf` on Arch), then run:

```sh
./scripts/package-linux.sh
```

The AppImage is written to `target/release/bundle/appimage/`. It includes FFmpeg, WebKitGTK and the GStreamer plugins for clip playback, and uses the system's PipeWire. It needs a glibc at least as new as the build machine's, so build on the oldest distribution you want to support.

**Windows installer:** with the Windows build dependencies installed and `FFMPEG_DIR` and `LIBCLANG_PATH` set as above, run in PowerShell:

```powershell
.\scripts\package-windows.ps1
```

The installer is written to `target\release\bundle\nsis\`. It installs SOCS for the current user without administrator rights, includes the FFmpeg DLLs, installs WebView2 if it is missing, and stops a running recording engine before updating or uninstalling.

## Usage

Start recording from the dashboard or with `socs start`. The replay shortcut saves the buffered replay to your clip folder, which defaults to `Videos/SOCS`.

- **Replay shortcut on Linux:** SOCS suggests `Ctrl+Shift+F10` to the desktop portal. Once the desktop registers it, **Dashboard → Replay shortcut → Customize** opens its system settings entry, where the portal supports it.
- **Replay shortcut on Windows:** the default is `Ctrl+Shift+F10`. Use **Dashboard → Replay shortcut → Change** and press a new combination. It needs Ctrl or Alt, unless it's a function key, Pause or Scroll Lock.
- **Settings → Quality:** codec, encoder and GPU, resolution, frame rate, bitrate and replay limits.
- **Settings → Audio:** system or application audio, and **Capture microphone**. For window recordings, **Record all desktop audio** captures everything you hear instead of only that application. When capturing a window, Windows records that application's audio automatically; on Linux, pick the application's audio stream from a list once the capture is running.
- **Settings → Appearance:** light or dark theme and the seed color. On Linux, you can also add SOCS to the application menu from here.

Capture settings apply the next time recording starts. Use **Quit SOCS** from the tray icon to stop both the app and the recording engine, for example before running a new build.

The command-line tool talks to the same engine:

```sh
socs start    # start recording with the saved settings
socs status   # recording, audio, encoder and replay status
socs save     # save the current replay and print its path
socs stop     # stop recording but keep the replay available
socs quit     # shut down the recording engine
```

## Development

```sh
npm --prefix desktop run build          # the desktop test checks the embedded frontend
cargo test --locked -p socs -p socs-desktop
cargo build --locked -p socs
npm --prefix desktop run desktop:dev    # desktop app with Vite hot reload
```

## License

Copyright © 2026 Wixereq and contributors.

SOCS is free software: you can redistribute it and/or modify it under the terms of the [GNU General Public License, version 3](LICENSE). It comes with no warranty.

Bundled fonts keep their own licenses: Roboto under the [SIL Open Font License 1.1](desktop/src/assets/ROBOTO-LICENSE) and Material Symbols under the [Apache License 2.0](desktop/src/assets/MATERIAL-SYMBOLS-LICENSE).
