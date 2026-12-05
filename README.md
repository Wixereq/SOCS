# SOCS

Simple Open Clipping Software is a local replay recorder. It keeps recent screen and audio capture in memory and saves replays as MP4 clips. The desktop app and CLI control the same recording engine.

## Build on Linux

The Linux build was verified on Arch Linux with Rust 1.100.1, Node.js 26, and FFmpeg 9.1. You need a recent Rust toolchain, Node.js with npm, a C toolchain, Clang/libclang, and pkg-config. Install FFmpeg development libraries with libx264 enabled, plus the development packages for PipeWire, GTK 3, WebKitGTK 4.1, and a system tray library. Clip playback in the library also needs the GStreamer good plugins (`autoaudiosink`), which WebKitGTK uses for audio output. [Tauri Linux prerequisites](https://v2.tauri.app/start/prerequisites/#linux)

On an up-to-date Arch Linux system, install the dependencies with:

```sh
sudo pacman -S --needed base-devel git rust nodejs npm clang pkgconf ffmpeg \
  pipewire wireplumber gtk3 webkit2gtk-4.1 libayatana-appindicator \
  xdg-desktop-portal xdg-desktop-portal-kde gst-plugins-good
```

PipeWire, WirePlumber, and the KDE desktop portal must be running in your graphical session for live KDE Wayland capture. Use the portal backend for your desktop if you run a different compositor.

Clone the repository and build from its root:

```sh
git clone https://github.com/Wixereq/SOCS.git
cd SOCS
npm --prefix desktop ci
npm --prefix desktop run build
cargo build --locked -p socs -p socs-desktop
./target/debug/socs-desktop
```

Build the frontend before compiling the desktop app. Cargo embeds the compiled frontend, so launching this executable requires no Vite server. The desktop app expects the `socs` recorder executable beside it. Keep both binaries together if you move them.

For an optimized build, add `--release` to the Cargo build command. Both executables then go in `target/release/`.

## Windows development build

The Windows build and installer are still pending verification. Use Windows 11 with the Rust MSVC toolchain, Visual Studio C++ Build Tools, Node.js/npm, WebView2, and LLVM/libclang. Provide a compatible FFmpeg development build with headers, MSVC import libraries, and matching DLLs. FFmpeg needs libx264 for the software fallback. [Tauri Windows prerequisites](https://v2.tauri.app/start/prerequisites/#windows) · [FFmpeg bindings build configuration](https://github.com/zmwangx/rust-ffmpeg-sys/blob/master/build.rs)

From the repository root in PowerShell, adjust the FFmpeg path for your machine:

```powershell
$env:FFMPEG_DIR = 'C:\ffmpeg'
$env:Path = "$env:FFMPEG_DIR\bin;$env:Path"
npm --prefix desktop ci
npm --prefix desktop run build
cargo build --locked -p socs -p socs-desktop
.\target\debug\socs-desktop.exe
```

## Run and test

Start recording explicitly from the dashboard or with `socs start`. On KDE, SOCS suggests `Ctrl+Shift+F10` for saving a replay. After KDE registers the action, use **Dashboard → Replay shortcut → Customize** to open its System Settings entry when supported by the desktop portal. On Windows the default is also `Ctrl+Shift+F10`; use **Dashboard → Replay shortcut → Change** and press a new combination with Ctrl or Alt, or a function key. Under **Settings → Quality**, the encoder list shows the combinations that passed a runtime probe for the selected codec.

```sh
./target/debug/socs status
./target/debug/socs save
./target/debug/socs stop
./target/debug/socs quit
```

Use **Quit SOCS** from the tray when restarting after a rebuild so the app also shuts down the old recording engine.

Under **Settings → Audio**, enable **Capture microphone** and apply your changes before the next recording. SOCS uses the default input device and mixes it with playback audio when both are enabled.

For Linux testing, open **Settings → Appearance → Application menu shortcut** to add or remove a launcher for the current SOCS build.

To run tests or work on the frontend with Vite hot reload:

```sh
cargo test --locked -p socs -p socs-desktop
cargo build --locked -p socs
npm --prefix desktop run desktop:dev
```

The desktop test uses the compiled frontend, so run `npm --prefix desktop run build` first on a clean checkout.

## License

[GNU General Public License v3.0](LICENSE).
