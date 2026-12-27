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
HyperScan, a console built around the Sunplus SPG290 with CD games and RFID
cards. Game playback boots through native firmware services (HLE) without
either BIOS file. It runs on the desktop, in RetroArch, and in the browser.

## Features

- **SPG290 LLE core** — checked memory bus, S+Core 7 interpreter, and deterministic peripheral scheduling
- **Firmware-free boot** — native HLE loads the game and provides the firmware services it calls, with optional standalone firmware LLE for diagnostics
- **Disc packages** — raw `MODE1/2352` BIN, single-track CUE, and ZIP loading with ISO/UDF validation and a timed CD servo (sector DMA, analog feedback, Q subchannel synthesis)
- **Display** — TVE direct frames plus PPU bitmap, character, and sprite layers (640×480 output)
- **Input and audio** — dual I²C controllers with buttons, analog axes, and checksums; 54 MHz DAC ring-buffer DMA and 24 SPU voices with PCM and ADPCM playback
- **RFID cards** — 120-byte card protocol on GPIO with dirty tracking and per-game card saves
- **Three frontends** — standalone `hyperscan-emu` window/CLI with PNG screenshots, libretro core for RetroArch, and a WebAssembly [EmulatorJS core](https://AloysHF.github.io/HyperScanEmu/play.html) that runs disc images without uploading them
- **Headless diagnostics** — `--inspect`, `--trace`, and headless frame runs without window or audio devices

## Quick Start

Requires [Rust](https://www.rust-lang.org/tools/install) (stable). Firmware and game media are not included; supply legally obtained dumps separately.

```bash
cargo build -p hyperscanemu --release
target/release/hyperscan-emu game.cue
```

- **Desktop**: [Standalone Emulator](docs/Standalone-Emulator.md) — options, keyboard controls, headless capture, and diagnostic CLI workflows
- **RetroArch**: [RetroArch Core](docs/RetroArch-Core.md) — installation, loading content, and current limitations
- **Browser**: [EmulatorJS Core](docs/EmulatorJS-Core.md) — online player, embedding, and RFID save import

## Documentation

- [Architecture](docs/Architecture.md) — crate structure, boot modes, and HLE implementation notes
- [Hardware](docs/Hardware.md) — S+Core 7 CPU, SPG290 MMIO, and DAC audio
- [Game File Formats](docs/Game-File-Formats.md) — disc and card formats
- [Game Compatibility](docs/Game-Compatibility.md) — tested titles and boot milestones
- [Standalone Emulator](docs/Standalone-Emulator.md), [RetroArch Core](docs/RetroArch-Core.md), [Android](docs/Android-Libretro-Core.md), [iOS](docs/iOS-Libretro-Core.md)
- [PS Vita](docs/PSV-Libretro-Core.md), [Switch](docs/Switch-Libretro-Core.md), [EmulatorJS](docs/EmulatorJS-Core.md)
- [Release Process](docs/Release-Process.md) and [Contributing](docs/CONTRIBUTING.md)

## License

This project is licensed under the [BSD 3-Clause License](LICENSE).
