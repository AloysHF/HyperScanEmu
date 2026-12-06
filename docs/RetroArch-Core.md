# RetroArch Core

This guide covers installing and running the HyperScanEmu libretro core,
loading content, firmware placement, supported features, and controls.

## Supported platforms

| Platform | Architecture | Standalone | Libretro |
|---|---|---|---|
| Windows | x86_64 | ✅ | ✅ |
| Windows | i686 | — | ✅ |
| macOS | x86_64, aarch64 | ✅ | ✅ |
| Linux | x86_64, aarch64 | ✅ | ✅ |
| Linux | i686 | — | ✅ |
| Android | arm64-v8a, armeabi-v7a, x86, x86_64 | — | ✅ |
| iOS | arm64 + x86_64 universal, arm64 simulator | — | ✅ |
| webOS | armv7 | — | ✅ |

> Android, iOS, and webOS are supported through the libretro core only. See
> [Android](Android-Libretro-Core.md) and [iOS](iOS-Libretro-Core.md) for
> platform-specific install steps.

## Installation

### Manual installation

Build the libretro core:

```bash
cargo build -p hyperscanemu-libretro --release
```

Cargo names the cdylib after its lib target (`hyperscanemu`). Rename the
produced library before placing it into RetroArch's `cores/` directory:

| Platform | Build output | Rename to |
|---|---|---|
| Windows | `hyperscanemu.dll` | `hyperscanemu_libretro.dll` |
| Linux | `libhyperscanemu.so` | `hyperscanemu_libretro.so` |
| macOS | `libhyperscanemu.dylib` | `hyperscanemu_libretro.dylib` |

Also copy `crates/hyperscanemu-libretro/hyperscanemu_libretro.info` into
RetroArch's `info/` directory so the frontend can show core metadata.

Release archives already contain the renamed core and `.info` file.

### webOS

Download `hyperscan-emu-webos-libretro.tar.gz` from the
[Releases](https://github.com/AloysHF/HyperScanEmu/releases) page, then place
`hyperscanemu_libretro.so` and `hyperscanemu_libretro.info` into the webOS
RetroArch (or compatible) core/info locations used on the device.

## Firmware

Place legally dumped firmware in the frontend **system** directory:

```text
<system>/hyperscanemu/spg290.bin       32768 bytes
<system>/hyperscanemu/hyperscan.bin  1048576 bytes
```

The folder and file names are case-sensitive. The core reads only this fixed
location; it does not search the content directory or other candidate paths.
The `.info` file declares the same paths.

When both files are absent or the frontend has no system directory, the core
boots through HLE. A partial, unreadable, or invalid firmware set reports a
load error. HLE stops with a diagnostic when a game calls an unimplemented
firmware service.

See [Game File Formats](Game-File-Formats.md) for sizes and roles.

## Loading content

1. Open RetroArch and select the HyperScanEmu core.
2. Select **Load Content**.
3. Choose a BIN, single-track CUE, or ZIP disc package.

Media validation rules are documented in [Game File Formats](Game-File-Formats.md).
Validate packages without firmware first:

```bash
cargo run -p hyperscanemu -- <media.bin|media.cue|media.zip> --inspect
```

## Supported features

- Video output using dynamic-size XRGB8888 frames
- Two joypads plus left analog sticks
- Audio callbacks for the DAC FIFO and 24 SPU voices
- Full-path BIN/CUE/ZIP media loading
- Optional firmware discovery from the frontend system directory (HLE boot
  when the firmware files are absent)
- Save states with a versioned `HSEM` header (format version 2), including
  HLE service state when booted without firmware. Version 1 LLE states
  remain readable with matching content and firmware.

## Current limitations

- No memory blocks are exposed yet.
- Card image selection and atomic card saving remain frontend work.
- Retail title/menu and gameplay have not been validated under RetroArch.

## Diagnostic frontends

For headless regression and firmware tracing, prefer the standalone diagnostic
commands described in [Standalone Emulator](Standalone-Emulator.md) instead of
the libretro path. Boot and compatibility claims live in
[Game Compatibility](Game-Compatibility.md).
