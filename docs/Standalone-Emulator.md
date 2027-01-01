# Standalone Emulator

This guide covers building and running the standalone `hyperscan-emu` binary,
loading media, keyboard controls, headless diagnostics, and all
command-line options.

Firmware and game media are not included. Obtain and dump them legally from
hardware and media you own.

## Build and launch

```bash
cargo build -p hyperscanemu --release
target/release/hyperscan-emu game.cue
```

BIN, single-track CUE, and ZIP disc packages boot through HLE. For
`--trace` or `--lle-boot` diagnostics, place legally dumped firmware under
`--system-dir` (`system` by default):

```text
system/hyperscanemu/spg290.bin       32768 bytes
system/hyperscanemu/hyperscan.bin  1048576 bytes
```

The directory and file names are case-sensitive. See
[Architecture](Architecture.md) for the boot modes.

## GUI launcher

Starting `hyperscan-emu` with **no arguments** opens a launcher window instead
of printing a CLI error. It lets you pick a `.bin`, `.cue`, or `.zip` disc image
and spawns the same executable with explicit CLI arguments. Dropping a file sets
the media path; dropping a folder sets the optional firmware directory.

Normal game playback uses HLE and needs no firmware, so the firmware directory
field can be left empty (the CLI default `system` is then used). It is only
needed for `--lle-boot` or `--trace` diagnostics, with legally dumped firmware
at `<固件目录>/hyperscanemu/spg290.bin` and
`<固件目录>/hyperscanemu/hyperscan.bin`. A non-empty directory that does not
exist blocks launching until corrected.

The launcher shows the equivalent command line (`hyperscan-emu.exe …`) live as
you edit the form, with a copy button for pasting into a terminal. An optional
extra-arguments field appends additional CLI flags (for example `--fullscreen`)
to both the preview and the launched process. The `添加参数` list is generated
from the real `hyperscan-emu` CLI definition, so every available option is
listed with its Chinese description, value placeholder and default; clicking an
entry inserts it. Typing `--` shows matching completions, and the field checks
the input live: unknown options, missing values, values already set by the form
(`--system-dir`), duplicates and stray positional arguments are reported and
block launching until fixed.

Passing **any** argument — including `--help`, `--version`, a media path, or a
headless flag — bypasses the launcher and keeps the command-line behaviour
described below. The launcher remembers the last firmware directory and recent
games in the platform config directory (`%APPDATA%\hyperscanemu` on Windows,
`~/Library/Application Support/hyperscanemu` on macOS,
`$XDG_CONFIG_HOME/hyperscanemu` or `~/.config/hyperscanemu` on Linux). Child
output goes to `%TEMP%\hyperscanemu-last-launch.log` and its tail is shown if
the emulator exits with an error. When started by double-click on Windows, the
short-lived console window is hidden; a terminal you opened yourself stays
open.

The launcher UI lives in the shared [`emu-shell`](https://github.com/AloysHF/emu-shell)
crate so future emulator projects can reuse the same shell instead of copying
the window code.

## Synopsis

```text
hyperscan-emu [OPTIONS] [MEDIA]
```

There are no subcommands. With a media path and no
`--headless`/`--screenshot`/`--output`, the windowed emulator opens. This
matches the sibling desktop frontends (Playdia, Dingoo, SPMP, Native32).

Examples:

```bash
# Windowed play
hyperscan-emu game.zip
hyperscan-emu game.cue --scale 2 --fullscreen

# Validate media only
hyperscan-emu game.zip --inspect

# Instruction trace (firmware only)
hyperscan-emu --system-dir system --trace 200000

# Headless run + PPM
hyperscan-emu game.zip --headless --frames 300 --output frame.ppm

# Headless PNG screenshot
hyperscan-emu game.zip -S startup.png --screenshot-frames 300

# Compare a game against the original firmware
hyperscan-emu game.zip --lle-boot --system-dir system --headless --frames 300
```

## Options

| Option | Default | Description |
|---|---:|---|
| `<MEDIA>` | — | Path to BIN, CUE, or ZIP game media. |
| `--system-dir <DIR>` | `system` | Directory containing firmware for `--trace` and `--lle-boot`. |
| `--lle-boot` | off | Run the original firmware for diagnostic comparison. |
| `--card <PATH>` | none | Insert a 120-byte RFID card image at boot. Press F8 to eject or reinsert it. |
| `-s, --scale <1-8>` | `1` | Initial integer window scale. |
| `-f, --fullscreen` | off | Open a borderless desktop-sized window. |
| `-v, --volume <0-100>` | `100` | Host audio volume; zero disables audio. |
| `--inspect` | off | Validate the media package and exit (no firmware needed). |
| `--trace <STEPS>` | off | Execute a bounded instruction trace (no media needed). |
| `--headless` | off | Run without a window or audio device. |
| `--frames <N>` | `60` | Frame count used with `--headless`. |
| `-S, --screenshot <PATH>` | none | Run headlessly, save a PNG, and exit. |
| `--screenshot-frames <N>` | `300` | Frame count used before a PNG capture. |
| `--output <PATH>` | none | Write the final headless frame as a binary PPM. |

The window can be resized at runtime. The source framebuffer retains its 4:3
aspect ratio and is centered by the host window system. The title bar reports
measured frontend FPS once per second.

## Runtime controls

| Key | Frontend action |
|---|---|
| `P` | Pause or resume emulation. |
| `Ctrl+R` | Cold-reset the emulated system and clear queued audio. |
| `F12` | Save the current native-resolution frame as PNG. |
| `Escape` | Exit. |

### Player 1

| Keys | Controller input |
|---|---|
| Arrow keys | Analog stick |
| `Z`, `X`, `A`, `S` | Green, Red, Blue, Yellow |
| `Q`, `W` | Left, Right shoulder |
| `E`, `R` | Left, Right trigger |
| `Enter`, `Backspace` | Start, Select |

### Player 2

| Keys | Controller input |
|---|---|
| `I`, `J`, `K`, `L` | Analog stick |
| `F`, `G`, `T`, `Y` | Green, Red, Blue, Yellow |
| `3`, `4` | Left, Right shoulder |
| `5`, `6` | Left, Right trigger |
| `1`, `2` | Start, Select |

## Headless PNG capture

```bash
hyperscan-emu game.zip \
  --screenshot startup.png --screenshot-frames 300
```

The PNG captures the native framebuffer after the requested number of
hardware frames, without host scaling. Windowed playback advances emulated
time at 60 Hz and may display a completed hardware frame across several ticks.

## Diagnostic CLI

The same binary supports deterministic workflows that stay free of window, input,
and audio-device dependencies:

```text
hyperscan-emu <media.bin|media.cue|media.zip> --inspect
hyperscan-emu --system-dir <DIR> --trace <steps>
hyperscan-emu <media> --system-dir <DIR> \
  --headless --frames <N> [--output frame.ppm] [-S frame.png]
```

- `--inspect` validates BIN/CUE/ZIP structure without firmware.
- `--trace` executes a bounded instruction count and reports the final PC or the
  structured stop reason (unknown instruction or MMIO).
- Headless mode executes complete video frames and prints the final geometry,
  framebuffer fingerprint, program counter, UART output, and key video state.
  `--output` writes a binary PPM; `-S` writes a PNG.

Optional environment variables:

| Variable | Effect |
|---|---|
| `HYPERSCANEMU_FRAME_TRACE_INTERVAL` | Print frame state every N frames during headless runs. |
| `HYPERSCANEMU_TRACE_SERVICE_CALLS` | Log firmware service calls, GPIO card edges, and timer raises to stderr. |
| `HYPERSCANEMU_CPI` | Override the cycles-per-instruction estimate (default 6). Rescales how much emulated time each executed instruction costs. |
| `HYPERSCANEMU_INPUT_SCRIPT` | Headless menu navigation: `frame:button,...` presses a controller-0 button for 20 frames from each frame (`start`, `select`, `green`, `red`, `blue`, `yellow`, `l`, `r`). |
| `HYPERSCANEMU_WAV_OUT` | Record the drained audio stream to a stereo 44100 Hz WAV file. |
| `HYPERSCANEMU_TRACE_CD_SUBCODE` | Include CD subcode details in the CD command trace. |

## Current compatibility

The standalone frontend and shared core have been validated through a retail
game loading screen. Opening animation, title/menu, and gameplay compatibility
are not yet claimed; CD seek/subcode fidelity and additional CPU/device behavior
remain under development. Audio transport is functional for the DAC ring-buffer
path; the hardware synthesizer is not implemented.

See [Game Compatibility](Game-Compatibility.md) for the title progress matrix
and recorded reference runs.
