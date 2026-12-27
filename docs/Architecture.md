# Architecture

The project uses a platform-independent core with thin host adapters.

```text
validated content -> core loader -> execution/memory/services -> frame/audio/state
                                      ^
                                      |
                  scripted input and injected time/storage

standalone adapter -------------------+
libretro adapter ---------------------+
```

## Crate Structure

```text
crates/
├── hyperscanemu-core/      # Platform-independent emulator state and execution
├── hyperscanemu-media/     # Checked BIN/CUE/ZIP host-media loading
├── hyperscanemu/           # Headless/standalone host adapter
└── hyperscanemu-libretro/  # libretro ABI boundary
```

## Current boundary

- `hyperscanemu-core` owns target behavior and deterministic state.
- `hyperscanemu-media` owns bounded host I/O plus strict BIN/CUE/ZIP resolution.
- `hyperscanemu` owns host paths, CLI, window/audio devices, and headless driving.
- `hyperscanemu-libretro` owns only the C ABI and frontend translation.

The S+Core 7 interpreter and checked SPG290 hardware model are shared by
both boot modes. Native HLE provides game playback. Standalone firmware
LLE provides a reference for diagnostic comparisons.

```text
S+Core 7 -> checked SPG290 bus -> DRAM / SRAM / internal ROM / BIOS
                              -> IRQ / timer / I2C / GPIO / CD
                              -> PPU / TVE / SPU
```

The core owns all guest-visible timing and state. Optical media, firmware paths,
windowing, host audio and physical controller mappings stay in adapters. Unknown
instructions and MMIO accesses stop execution with structured diagnostics; they
are never silently treated as successful operations.

`DiscImage` validates raw sectors and exposes their raw framing plus 2048-byte
user payload. The CD servo consumes that interface for DMA, while CUE path
resolution, ZIP decompression and host files remain outside the device model.

## Boot modes

The machine boots one of two ways:

- **Firmware LLE (standalone `--lle-boot`).** Both firmware ROMs are required; the S+Core 7
  interpreter executes the real BIOS from reset at `0x9f000000`. The BIOS
  initializes the peripherals, reads the disc TOC, loads `HYPER.EXE` flat to
  `0xa00901fc` and enters it at `0xa0091000`.
- **HLE boot (default).** The core reproduces the measured BIOS-to-game handoff state
  without executing firmware: an ISO 9660 walk of the disc locates
  `HYPER.EXE`, loads it flat to `0xa00901fc`, and enters `0xa0091000` with
  the stack pointer `0x20000000` and the measured control-register state
  (vector base `0xa0000000`, interrupts enabled).

The handoff contract was measured with the `HYPERSCANEMU_TRACE_BIOS_FETCH`
instrumentation. Across retail titles the games never fetch from either
firmware ROM window after the handoff; they do, however, call firmware code
that the BIOS leaves resident in guest DRAM. The HLE path replaces those
resident services natively (`resident_services.rs`):

- interrupt dispatch: Timer 0 advances the system clock, Timer 2 runs its
  registered game callback, and the audio interrupt runs the SPU callback.
  VBlank calls the game's callback or publishes the BIOS's pending palette
  and sprite updates, then acknowledges the PPU. Native callbacks preserve
  the interrupted computation registers and re-enter service dispatch when
  returning to a firmware trampoline;
- file API: open, read, seek and close over ISO 9660 extents;
- input: the controller services (`0x8f0` through `0x914`) configure the
  requested ports and publish current button and axis reports in guest
  DRAM. HLE completes these reads synchronously;
- card reader: the RFID reader cluster (`0x80c` through `0x86c`) models the
  initialization delay, power calls, presence, UID and block read/write.
  Card transactions can pause timers and VBlank, then restore the timers
  whose interrupts were enabled. Data accesses use the inserted card image;
- helper services: DMA setup, memory-control unlock, critical sections and
  the OS version query;
- boot state: the measured handoff MMIO register file, including the
  640×480 TV encoder mode, write-only timer gates, and CD servo state.
  The seek address is derived from the executable's first sector. The
  spindle position and next DMA sector reflect the completed load.

HLE dispatches the modeled entry points and returns a structured diagnostic
with the target address for unimplemented entries. Reset clears the native
service state. HLE save states include open file handles and offsets,
deferred interrupts, active interrupt frames, and a pending delay. Older
HLE states captured between callbacks can be loaded. Older states taken
during a callback lack its saved computation registers and are rejected.
Game compatibility still depends on which firmware services each game uses.

Setting `HYPERSCANEMU_TRACE_BIOS_FETCH=1` prints the handoff snapshot
(registers, control registers, MMIO state, DRAM occupancy) and an end-of-run
firmware-activity summary in LLE; `HYPERSCANEMU_HANDOFF_DRAM_DUMP=<path>` writes the
DRAM image captured at the handoff for offline analysis.

Windowed and libretro playback advance one sixtieth of a second per
frontend tick and deliver 735 stereo samples at 44.1 kHz. They present
the latest completed hardware frame. Headless capture counts completed
hardware frames and includes the PCM generated during each frame.

## Implementation notes

| Area | Document |
|---|---|
| S+Core 7 CPU, SPG290 MMIO, DAC audio | [Hardware](Hardware.md) |
| Disc and card formats | [Game File Formats](Game-File-Formats.md) |
| Title progress and boot milestones | [Game Compatibility](Game-Compatibility.md) |
| Standalone CLI and controls | [Standalone Emulator](Standalone-Emulator.md) |
| RetroArch install and features | [RetroArch Core](RetroArch-Core.md) |
| Mobile and TV libretro targets | [Android](Android-Libretro-Core.md), [iOS](iOS-Libretro-Core.md) |
| Release checklist | [Release Process](Release-Process.md) |
| Contributor workflow | [Contributing](CONTRIBUTING.md) |
