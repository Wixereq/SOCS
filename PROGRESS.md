# SOCS development handoff

SOCS (Simple Open Clipping Software) is a local replay recorder. This snapshot contains a working synthetic replay pipeline, a Linux desktop build, and an unfinished Windows backend. Live capture and hardware paths still need end-to-end verification. The project is GPLv3.

## Architecture and implementation

- The Cargo workspace contains the `socs` recorder and CLI in `crates/socs` and the Tauri 2 desktop host in `desktop/src-tauri`. The React and TypeScript frontend lives in `desktop/src`. The engine is launched on demand as a separate process and survives the GUI closing. Recording starts explicitly.
- `crates/socs/src/ipc.rs` defines the versioned local protocol shared by the GUI and CLI. Commands include `socs start`, `socs stop`, `socs save`, `socs status`, and `socs quit`. Linux IPC uses a private Unix socket. The Windows source includes a per-session named pipe with a current-user ACL. Settings are written atomically to the OS user configuration directory.
- `media.rs` uses FFmpeg libraries for video conversion, hardware frame upload, H.264/HEVC/AV1 encoding, and AAC encoding. It probes candidates by opening the encoder and checking for packets. Linux enumeration covers NVENC, VA-API, and QSV. The Windows source covers NVENC, AMF, and QSV. Auto mode can fall back to H.264 libx264. Manual selection preserves the chosen GPU and encoder and reports failure.
- `ring.rs` buffers encoded packets by GOP under time and memory limits. It tracks packets retained by exports, evicts at keyframes, and remuxes a snapshot into a temporary MP4 before publishing the finished file. Recording continues while one save is in progress. The default configuration is H.264 Auto, up to 1080p at 60 fps, 30 seconds, and a 256 MiB replay budget.
- `platform.rs` contains Linux XDG ScreenCast and GlobalShortcuts integration. The current video path requests CPU-visible PipeWire buffers. Monitor audio requests the output monitor. Window audio lets users confirm a PipeWire application stream and reports unavailable audio via desktop and in-app notices. The default Save Replay shortcut is `Ctrl+Shift+F10`.
- `windows.rs` contains WGC monitor and window capture, WASAPI system and process loopback, DXGI adapter enumeration, notifications, and hotkey registration. The current WGC path reads textures back to CPU memory.
- The desktop app provides a recording dashboard, tray controls, source and audio selectors, recording and replay settings, and a clip library. It has local Roboto and subset Material Symbols Rounded assets, seed-based Material Design 3 light and dark palettes, and an FFmpeg clip player with thumbnails, play/pause, and seeking. Builds obtain their dependencies normally. The packaged application is designed for local operation with no updater or remote assets.

## Build and verification

Run these commands from the repository root on Linux after installing the platform prerequisites.

```sh
npm --prefix desktop ci
npm --prefix desktop run build
cargo test --locked -p socs
cargo check --locked -p socs-desktop
cargo build --locked -p socs -p socs-desktop
target/debug/socs-desktop
```

The desktop host looks for the `socs` executable beside itself. Build the frontend before compiling the desktop host for a clean checkout. Linux needs a Rust toolchain, Node/npm, pkg-config, Clang/libclang, compatible FFmpeg development libraries with libx264, PipeWire development libraries, GTK 3, WebKitGTK 4.1, and tray libraries. Live KDE capture also needs a working user D-Bus session, PipeWire session manager, and KDE XDG Desktop Portal backend. The handoff environment used Rust 1.100.1, FFmpeg 9.1, and Node 22. The Linux build used temporary libclang and WebKitGTK dependencies outside the repository. Tauri regenerates its capability schemas during build.

- **Passed:** Linux recorder build and `cargo test -p socs`. The synthetic replay test encoded H.264 and AAC, checked the time and memory limits, exported a keyframe-starting MP4, read clip metadata, and decoded video and audio after a seek.
- **Passed:** Isolated Unix IPC smoke checks for `status`, the expected empty-buffer error from `save`, and `quit`. The smoke test ran without a desktop D-Bus session.
- **Passed before the final font subsetting change:** frontend TypeScript/Vite production build and Linux Tauri host `cargo check`. The subsetting change still needs a fresh production build and visual check. The desktop binary and live UI were not exercised in this workspace.
- **Incomplete:** An isolated Windows API type check found that `get_default_device` in the monitor-audio path receives `&Direction::Render` where the current `wasapi` API expects `Direction`. The scratch check also used a non-`Copy` codec stand-in, while the actual project codec derives `Copy`. A full Windows Cargo build remains pending.

## Remaining work

1. **Validate KDE Wayland end to end.** Test monitor and window capture, restore tokens, tray actions, shortcuts, and both kinds of audio-unavailable notice. Verify that window audio excludes unrelated apps during stream changes or disconnection. The Linux implementation currently relies on the explicit stream picker for window audio. Reliable automatic window-to-app matching remains pending.
2. **Implement and verify GPU interop.** Negotiate and import DMA-BUF on Linux, and pass D3D11 textures through the Windows encode path. Keep compatibility fallback and report the active path. Validate real NVENC, VA-API, AMF, and QSV hardware, codec availability, multi-GPU selection, and runtime fallback. The handoff workspace exposes no GPU render node.
3. **Finish Windows build and distribution.** Resolve the WASAPI compile error, test WGC and process loopback on Windows 11, and verify Windows notifications. Build an offline package with the recorder executable, GPL-compatible FFmpeg/libx264 DLLs, corresponding sources, build instructions, and notices. The current Tauri configuration disables bundling. Linux should use compatible distro FFmpeg libraries.
4. **Complete acceptance testing.** Exercise hardware-produced H.264, HEVC, and AV1 clips, A/V sync under load, static capture sources, long-running memory pressure, asynchronous save failures and disk-full behavior, source removal, and 125%/150% display scaling. Verify that the desktop and player work with networking disabled.
