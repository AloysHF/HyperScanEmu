# SPG290 hardware implementation

This document tracks the guest-visible SPG290 behavior modeled by
`hyperscanemu-core`: the S+Core 7 interpreter, the checked MMIO map, and the DAC
audio path. Crate boundaries and strategy live in [Architecture](Architecture.md).

## S+Core 7 CPU

The interpreter decodes the architecture's mixed instruction stream directly:

- two sequential 16-bit compact instructions in a 32-bit fetch word;
- a conditional parallel compact form selected by the T flag;
- 32-bit instructions with their on-bus format/parity bits removed before decode.

Implemented 32-bit groups include integer arithmetic, compare and flags, Boolean
operations, shifts and rotates, multiply/divide, CE register moves, immediate
forms, control-register moves, direct/indexed loads and stores, jumps, branches,
`syscall`, `trap`, `rte`, and cache hints. Compact support includes register ALU,
loads/stores, stack operations, immediate bit operations, branches, jumps and
BP-relative memory operations.

Unsupported opcodes stop execution with the exact PC, normalized instruction and
instruction width. They are not treated as NOPs. Cycle accounting currently uses
an explicit six-cycle estimate for every instruction until per-opcode timing is
validated. Custom-engine operations, cache effects, debug operations, interrupts
and several carry-rotate/CE compact forms remain open.

## MMIO and peripherals

The bus accepts explicitly modeled MMIO registers with 8-bit, 16-bit and 32-bit
little-endian accesses. Unknown addresses stop execution with the access type and
address.

Implemented today:

- PPU register/RAM windows at `0x0801_0000`, including separate character and sprite palettes, with cycle-driven VBlank status and IRQ source 53;
- SPU register and internal SRAM windows, including 24 PCM and ADPCM voices;
- DAC FIFO control at `0x0805_1034` through `0x0805_1474`, plus clock and buffer registers;
- TVE mode/fade control, triple framebuffer addresses, buffer selection and MIU ready status;
- interrupt pending, software interrupt, priority and mask registers at `0x080a_0000` through `0x080a_0024`;
- CD servo registers at `0x0806_0000` through `0x0806_0080`;
- deterministic 1×/2×/4×/8× sector scheduling, raw-sector ring-buffer DMA and IRQ source 60;
- firmware-visible CD DSP commands, program memory, disc identification and single-track Q subchannel;
- SPG290 I²C master registers at `0x0813_0020` through `0x0813_0038`;
- cycle-scheduled 8-bit, 16-bit and repeating I²C transfers, acknowledge bits and IRQ source 39;
- both HyperScan controllers, including buttons, analog axes and sampled-byte checksums;
- UART setup, ready/empty status and deterministic transmit capture;
- RFID output on GPIO bit 1 at `0x0820_0024` and response input at `0x0820_0068`;
- system configuration, clock, MIU and buffer-control register files needed by BIOS initialization;
- six timer register blocks at `0x0816_0000` through `0x0816_5fff`;
- timer gate/reload controls beginning at `0x0821_006c`;
- shared timer clock selection at `0x0821_00e4`;
- timer mode counter, preload/reload, overflow status/acknowledge and IRQ source 56;
- 27 MHz divided clocks and the 32.768 kHz source using integer phase accumulation.

Capture, comparison and PWM timer modes remain explicit errors. Timer timing is
advanced from emulated CPU cycles rather than host wall-clock time, preserving
determinism. The current CPU cost is still a six-cycle estimate, so long-running
timer accuracy is provisional.

The controller implementation models the firmware-visible protocol rather than
the internal controller MCU and ADC. The stick reports larger axis values for
left and up, smaller values for right and down, and `0x7f` at rest.
Writes to the controller bus complete but
have no external side effect because no write command has yet been identified.

RFID pulse widths are measured in emulated CPU cycles and converted to the
13.56 MHz carrier clock. REQA, WUPA, RID, READ, RALL, WRITE-E and WRITE-NE are
implemented with framing, odd parity and protocol CRC responses. A card image
loaded with `--card` is written back when the guest changed it, and the HLE
firmware-service path can transact against the inserted card without GPIO
pulses.

The CD path currently supports the validated single MODE1 data-track layout.
Seeks cost 100-200 ms depending on distance before sector delivery resumes,
matching retail load pacing. CD audio requests remain an explicit error, and
generated Q-subchannel CRC bytes are placeholders pending a subcode
conformance test.

Peripheral events run through a unified scheduler: each device registers its
next discrete event (timer wrap, I2C transfer completion, CD seek end, vblank
start, frame end) in a central registry, and the bus advance path chunks
emulated time at those registered boundaries. The idle-loop fast-forward
shares this path: after enough consecutive steps at one program counter
without a device-register write, the bus advances straight to the next
registered event through the same tick code.

The display path schedules NTSC/PAL frames from the 27 MHz pixel clock and
converts the selected RGB565 direct framebuffer to XRGB8888. Progressive output
duplicates line pairs as observed. A first-order composition model stretches
the frame-end IRQ interval while the PPU is compositing: the period grows with
the enabled layer count plus the sprite budget, capped at doubling (the
interval measured on hardware for the heaviest scenes). PPU bitmap layers support line tables,
positions, RGB565/ARGB1555 transparency, depth and blending. Character tiles use
number tables and the character palette; sprites use their descriptor RAM,
pattern buffer and independent palette.

The interrupt controller exposes peripheral level state using the documented
vector-to-pending-bit mapping. Priority fields are retained and readable; the CPU
still uses provisional highest-vector arbitration until priority conformance
tests are available.

## Audio

The first audio path models the SPG290 DAC ring-buffer DMA used for software-mixed
PCM. Its sample clock is 54 MHz divided by `P_DAC_SAMPLE_CLK + 1`. The validated
CD-quality divisor `1223` therefore produces approximately 44.117 kHz.

Implemented behavior:

- 1, 2, 4 and 8 KiB circular buffers in emulated memory;
- mono and interleaved stereo 16-bit DMA;
- unsigned PCM to signed host-sample conversion;
- programmable channel and clock enable state;
- half-buffer and wrap interrupts on vector 63;
- deterministic, integer-only sample scheduling.

The DAC follows its 54 MHz hardware clock, reads unsigned PCM from the configured
ring buffer, emits signed stereo samples and raises SPU IRQ source 63 at each
half-buffer boundary.

The output queue contains interleaved signed 16-bit stereo frames and is drained
once per video frame.

### Hardware voice channels 0-23

The SPG2xx-style synthesizer sits alongside the FIFO and mixes with it at the
44100 Hz output rate:

- 4-bit IMA ADPCM (low nibble first, end code `0xffff`), the ADPCM36 block
  codec (16-word blocks with a shift/coefficient header, Ben 10 sound
  effects), 8-bit and 16-bit PCM with end codes;
- per-channel word address, loop address, phase (sample rate), pan, channel
  volume and envelope scaling;
- `CH_ENABLE` with SPG2xx stop-flag gating: a voice that ended naturally
  refuses to restart until the game clears its stop flag, the busy status
  reads from `0x0805_103c`/`0x143c`;
- per-channel sample clocks latch status at `0x0805_100c`/`0x0805_140c`.
  Writing ones clears the corresponding bits. Enabled channel bits at
  `0x0805_1008`/`0x0805_1408` route the status to the shared SPU FIQ;
- a unified output mixer applies the VolSel control (control-flag bits 7:6)
  and the master volume (`0x0805_1004`) to the summed voice and FIFO mix,
  with the FIFO frame held and decayed when the stream runs dry.

Voice sample fetches read guest DRAM. Loop (tone) mode is not implemented.
