# HyperScanEmu — A Mattel HyperScan emulator written in Rust

<p align="center">
  <img src="res/logo-banner.png" alt="HyperScanEmu" width="600">
</p>

<p align="center">
  <a href="https://aloyshf.github.io/HyperScanEmu/"><img src="https://img.shields.io/badge/Website-HyperScanEmu-E8553A?logo=githubpages&logoColor=white" alt="Website"></a>
  <a href="https://github.com/AloysHF/HyperScanEmu/actions/workflows/ci.yml"><img src="https://github.com/AloysHF/HyperScanEmu/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://git.libretro.com/libretro/hyperscanemu/-/pipelines"><img src="https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fgit.libretro.com%2Fapi%2Fv4%2Fprojects%2Flibretro%252Fhyperscanemu%2Fpipelines%3Fref%3Dmaster%26per_page%3D1&query=%24%5B0%5D.status&label=Pipeline%20Status&logo=gitlab&cacheSeconds=300" alt="Gitlab Pipeline Status" ></a>
  <a href="https://github.com/AloysHF/HyperScanEmu/releases/latest"><img src="https://img.shields.io/github/v/release/AloysHF/HyperScanEmu" alt="Release"></a>
  <a href="https://github.com/AloysHF/HyperScanEmu/releases"><img src="https://img.shields.io/github/downloads/AloysHF/HyperScanEmu/total" alt="Downloads"></a>
  <a href="https://sonarcloud.io/dashboard?id=AloysHF_HyperScanEmu"><img src="https://sonarcloud.io/api/project_badges/measure?project=AloysHF_HyperScanEmu&metric=alert_status" alt="Quality Gate Status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-BSD%203--Clause-blue.svg" alt="License: BSD 3-Clause"></a>
  <a href="https://discord.gg/E4SQjXUkZy"><img src="https://img.shields.io/badge/Discord-Join%20Us-5865F2?logo=discord&logoColor=white" alt="Discord"></a>
  <a href="https://qm.qq.com/q/LAO7DKAWUC"><img src="https://img.shields.io/badge/QQ%E7%BE%A4-Join%20Us-12B7F5?logo=tencent-qq&logoColor=white" alt="QQ Group"></a>
</p>

HyperScanEmu is an evidence-driven, clean-room Rust emulator for the Mattel
HyperScan. It boots the retail BIOS and reaches a retail game's loading screen
with real media attached. Opening animation, title/menu, and retail gameplay are
not yet validated.

The HyperScan is a 2006 Mattel home console built around the Sunplus SPG290
SoC (S+Core 7 CPU). Games ship on CD with optional RFID save cards. The
selected strategy is low-level emulation of the firmware-visible hardware.

## Features

- **SPG290 LLE core** — checked memory bus, S+Core 7 interpreter, deterministic peripheral scheduling
- **Firmware boot** — 32 KiB internal ROM plus 1 MiB HyperScan BIOS with structured unknown-instruction / MMIO stops
- **Disc packages** — raw `MODE1/2352` BIN, single-track CUE, and ZIP loading with ISO/UDF validation
- **CD servo** — timed sector DMA, analog feedback, and single-track Q subchannel synthesis
- **Display** — TVE direct frames plus PPU bitmap, character, and sprite layers (640×480 output)
- **Input** — dual I²C controllers with buttons, analog axes, and checksums
- **Audio** — 54 MHz DAC ring-buffer DMA and 24 SPU voices with PCM and ADPCM playback
- **RFID cards** — 120-byte card protocol on GPIO with dirty tracking
- **Standalone frontend** — resizable window, fullscreen, keyboard gamepads, PNG screenshots
- **libretro core** — RetroArch integration with firmware from the system directory
- **Browser play** — EmulatorJS core compiled to WebAssembly, with a ready-to-use [online player](https://AloysHF.github.io/HyperScanEmu/play.html) that runs firmware and BIN/CUE images without uploading them
- **Headless diagnostics** — `--inspect`, `--trace`, and headless frame runs without window or audio devices

## Usage

### Standalone Mode

There are no subcommands. Pass the media path first:

```bash
cargo run -p hyperscanemu --release -- game.cue
cargo run -p hyperscanemu --release -- "game.zip" --system-dir system --scale 2
```

Firmware is loaded from `<system-dir>/hyperscanemu/` with fixed, case-sensitive
names:

```text
system/hyperscanemu/spg290.bin       32768 bytes
system/hyperscanemu/hyperscan.bin  1048576 bytes
```

The emulator boots through HLE when both firmware files are absent or
`--hle-boot` is passed. A partial, unreadable, or invalid firmware set
reports a load error during automatic selection. HLE stops with a diagnostic
when a game calls an unimplemented firmware service. See
[Architecture](docs/Architecture.md) for the boot modes and
[Game Compatibility](docs/Game-Compatibility.md) for firmware-free test results.

Use `--card <PATH>` to insert a 120-byte RFID card image.

See the [Standalone Emulator](docs/Standalone-Emulator.md) guide for options,
keyboard controls, headless capture, and diagnostic CLI workflows.

### RetroArch Mode

Build the libretro core, rename it to `hyperscanemu_libretro.<ext>`, and place
legally dumped firmware in the frontend system directory:

```text
<system>/hyperscanemu/spg290.bin       32768 bytes
<system>/hyperscanemu/hyperscan.bin  1048576 bytes
```

The folder and file names are case-sensitive and the loader never searches
other locations. The core boots through HLE when both files are absent.
Partial, unreadable, or invalid firmware sets report a load error.

See the [RetroArch Core](docs/RetroArch-Core.md) guide for installation,
loading content, and current limitations. Mobile and TV targets:
[Android](docs/Android-Libretro-Core.md), [iOS](docs/iOS-Libretro-Core.md).

### Browser (EmulatorJS)

Open <https://AloysHF.github.io/HyperScanEmu/play.html>, pick a firmware ZIP
containing `hyperscanemu/spg290.bin` and `hyperscanemu/hyperscan.bin`, then a
`.bin` or CUE/BIN `.zip` disc image. Both run locally in the browser through the
HyperScanEmu WebAssembly core; nothing is uploaded. See the
[EmulatorJS Core](docs/EmulatorJS-Core.md) guide for embedding the core in your
own EmulatorJS deployment, bundle contents, firmware placement, and controls.

### Diagnostic CLI

```bash
cargo run -p hyperscanemu -- <media.bin|media.cue|media.zip> --inspect
cargo run -p hyperscanemu -- --system-dir system --trace <steps>
cargo run -p hyperscanemu -- <media> --system-dir system \
  --headless --frames <N> --output frame.ppm
cargo run -p hyperscanemu -- <media> --system-dir system \
  -S startup.png --screenshot-frames 300
cargo run -p hyperscanemu -- <media> --hle-boot
```

`HYPERSCANEMU_TRACE_BIOS_FETCH=1` additionally prints a BIOS-to-game handoff
snapshot and a firmware-activity summary (see
[Architecture](docs/Architecture.md)).

## Building

Requires [Rust](https://www.rust-lang.org/tools/install) (stable).

### Standalone

```bash
cargo build -p hyperscanemu --release
```

The binary is produced at `target/release/hyperscan-emu`.

### Libretro Core

```bash
cargo build -p hyperscanemu-libretro --release
```

Rename the output to `hyperscanemu_libretro.<ext>` before installing it into
RetroArch's `cores/` directory. See [RetroArch Core](docs/RetroArch-Core.md).

### EmulatorJS Core (for the browser)

The browser core links the libretro core into EmulatorJS's RetroArch fork. It
needs an activated emsdk, `p7zip`, and the pinned nightly toolchain:

```bash
cargo +nightly build -p hyperscanemu-libretro \
  --target wasm32-unknown-emscripten --profile wasm-release \
  -Zbuild-std=std,panic_abort

scripts/build-emulatorjs-core.sh
```

The bundle is written to `out/hyperscan-emu-emulatorjs.zip`. See
[EmulatorJS Core](docs/EmulatorJS-Core.md) for details.

## Architecture

```text
crates/
├── hyperscanemu-core/      # Platform-independent emulator state and execution
├── hyperscanemu-media/     # Checked BIN/CUE/ZIP host-media loading
├── hyperscanemu/           # Headless/standalone host adapter
└── hyperscanemu-libretro/  # libretro ABI boundary
```

Details: [Architecture](docs/Architecture.md), [Hardware](docs/Hardware.md),
[Game File Formats](docs/Game-File-Formats.md),
[Game Compatibility](docs/Game-Compatibility.md).

## Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

Firmware and game media are not included and cannot run in CI. Boot milestones
and title progress are tracked in [Game Compatibility](docs/Game-Compatibility.md).

Validate media without firmware:

```bash
cargo run -p hyperscanemu -- <media.bin|media.cue|media.zip> --inspect
```

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](docs/CONTRIBUTING.md) for
code style, validation commands, and areas that need help.

## License

This project is licensed under the [BSD 3-Clause License](LICENSE).
