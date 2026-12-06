# Builds a SOCS installer in target\release\bundle\nsis\.
# Set FFMPEG_DIR to a shared FFmpeg build (include\, lib\, bin\) and LIBCLANG_PATH to LLVM's bin\ first.
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

if (-not $env:FFMPEG_DIR) { throw 'Set FFMPEG_DIR to your FFmpeg build, for example C:\ffmpeg' }
$env:Path = "$env:FFMPEG_DIR\bin;$env:Path"
# Link the C runtime statically so the installed app does not need the Visual C++ Redistributable.
# Windows gives a main thread 1 MB of stack, which some build scripts overflow; use 8 MB.
$env:RUSTFLAGS = '-C target-feature=+crt-static -C link-arg=/STACK:8388608'
$triple = (rustc -vV | Select-String '^host: (.+)$').Matches[0].Groups[1].Value

Write-Host '==> Building the frontend'
npm --prefix desktop run build
if ($LASTEXITCODE) { throw 'Frontend build failed' }

Write-Host '==> Building the recording engine'
cargo build --locked --release -p socs
if ($LASTEXITCODE) { throw 'Engine build failed' }
New-Item -ItemType Directory -Force desktop\src-tauri\binaries | Out-Null
Copy-Item target\release\socs.exe "desktop\src-tauri\binaries\socs-$triple.exe"

Write-Host '==> Collecting FFmpeg DLLs'
$ffmpeg = 'desktop\src-tauri\bundle\ffmpeg'
Remove-Item -Recurse -Force $ffmpeg -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $ffmpeg | Out-Null
Copy-Item "$env:FFMPEG_DIR\bin\*.dll" $ffmpeg
$license = Get-ChildItem $env:FFMPEG_DIR -Filter 'LICENSE*' -File | Select-Object -First 1
if ($license) { Copy-Item $license.FullName "$ffmpeg\FFmpeg-LICENSE.txt" }

Write-Host '==> Bundling the installer'
Push-Location desktop
npx tauri build --config src-tauri\bundle\windows.json
$status = $LASTEXITCODE
Pop-Location
if ($status) { throw 'Bundling failed' }

Get-ChildItem target\release\bundle\nsis\*.exe | ForEach-Object { $_.FullName }
