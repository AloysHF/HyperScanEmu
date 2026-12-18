# RetroArch Core

This guide covers installing and running the HyperScanEmu libretro core,
loading content, supported features, and controls.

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
| Switch 1 | aarch64 (libnx) | — | ✅ (see [Switch Libretro Core](Switch-Libretro-Core.md)) |
| Switch 2 | aarch64 (libounce) | — | ✅ (see [Switch Libretro Core](Switch-Libretro-Core.md)) |
| PS Vita | armv7 | — | ✅ (see [PS Vita Libretro Core](PSV-Libretro-Core.md)) |

> Android, iOS, webOS, and Switch are supported through the libretro core
> only. See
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

The core boots games through native HLE. Load the disc package directly.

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
- Firmware-free HLE boot from the disc
- Version 2 `HSEM` save states with HLE service state
- One 120-byte RFID card in frontend-managed save RAM

## RFID character cards and saves

Copy a 120-byte card image into RetroArch's configured save directory,
using the content's base name and the `.srm` extension. For example, use
`Game.srm` for `Game.cue` and load the game. An empty save (120 zero
bytes) represents an empty reader. The core reports card writes through
save RAM so RetroArch can persist them using its normal save settings.
Press player one's **L3** (left-stick click) to eject or reinsert the card.
The selected image remains in save RAM while the reader is empty.

Create new save states after switching from a version that ran the
original firmware. Existing HLE states use the same versioned envelope.
A save state captures the card image as part of the emulated machine.

## Diagnostic frontends

For headless regression and firmware tracing, prefer the standalone diagnostic
commands described in [Standalone Emulator](Standalone-Emulator.md) instead of
the libretro path. Boot and compatibility claims live in
[Game Compatibility](Game-Compatibility.md).
