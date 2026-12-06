//! Native replacement for the firmware-resident DRAM services.
//!
//! The retail BIOS keeps a runtime in guest DRAM below the game image: an
//! interrupt dispatcher (vector slots at `0x200 + source * 4`), a set of
//! small API services entered through trampolines at fixed addresses, and
//! shared data fields that games read directly. Without firmware those
//! regions are empty, so this module implements the measured portions of
//! the resident runtime that retail titles use:
//!
//! - service calls are intercepted before the fetch and executed natively;
//! - interrupt delivery calls the game-registered handler with the same
//!   register conventions the firmware dispatcher uses and returns through
//!   a magic address (`IRQ_RETURN_MAGIC`) that restores the interrupted
//!   state;
//! - BIOS data fields games read are maintained in guest DRAM so plain
//!   loads observe them.

use crate::{
    iso9660,
    state::{StateReader, StateWriter},
    Bus, DiscImage, EmulatorError, Score7, CARD_SIZE, PPU_INTERRUPT_SOURCE, SPU_INTERRUPT_SOURCE,
    TIMER_INTERRUPT_SOURCE,
};

/// Context pointer every service trampoline installs in `r28`.
pub const FIRMWARE_CONTEXT: u32 = 0xa004_5140;
/// First DRAM address outside the firmware-resident region.
pub const GAME_IMAGE_START: u32 = 0x0009_0000;
/// Start of the resident region (exception vector page).
pub const RESIDENT_START: u32 = 0x0000_0200;
/// Native return address for the SPU callback.
pub const IRQ_RETURN_MAGIC: u32 = 0x0000_027c;
/// Return address handed to the VBlank handler: the native continuation
/// that performs the firmware's post-VBlank bookkeeping.
pub const VBLANK_CONTINUATION_MAGIC: u32 = 0x0000_0278;
/// Park address while a blocking service waits for its wake condition.
pub const BLOCKED_MAGIC: u32 = 0x0000_0274;
/// Native return address for the Timer 2 callback.
pub const TIMER2_CONTINUATION_MAGIC: u32 = 0x0000_0270;
/// Counter used to pace native card-reader initialization.
pub const DELAY_TICKS: u32 = 0xa004_13c4;
/// Allow the card reader ten ticks to settle after resetting the protocol.
const DELAY_TICKS_PER_SLEEP: u32 = 10;
/// Version returned by the OS version service (measured).
pub const OS_VERSION: u32 = 21;

/// BIOS data fields maintained in guest DRAM, indexed from the measured
/// firmware image.
pub mod bios_field {
    /// Frame counter incremented by the frame-tick service (0xc500).
    pub const FRAME_TICKS: u32 = 0xa004_14d4;
    /// System tick counter read by service 0xa94, incremented by Timer 0.
    pub const TICKS: u32 = 0xa004_1434;
    /// VBlank handler slot written by service 0xa4c.
    pub const VBLANK_HANDLER: u32 = 0xa004_16c0;
    /// Timer 2 callback slot written by service 0xa58.
    pub const TIMER2_HANDLER: u32 = 0xa004_16c4;
    /// SPU callback slot written by service 0xa88.
    pub const SPU_HANDLER: u32 = 0xa004_16d4;
    /// Mode fields written by service 0xa1c.
    pub const MODE_FIELD: u32 = 0xa004_12a4;
    pub const MODE_FIELD_2: u32 = 0xa004_12a8;
    pub const MODE_FLAG: u32 = 0xa004_2b70;
    /// Staged sprite descriptors published by the default VBlank handler.
    pub const SPRITE_LIST: u32 = 0xa004_76b0;
    pub const SPRITE_LIST_LIMIT: u32 = 0xa004_14dc;
    /// The game's runtime sprite list (filled by the game's compiler).
    pub const GAME_SPRITE_LIST: u32 = 0xa015_0ab0;
}

/// PPU register the frame-tick service writes (measured 0xc500 body).
const PPU_FRAME_SERVICE_REG: u32 = 0x0801_0084;
/// Sprite hardware config the firmware sprite manager publishes per frame.
const SPRITE_CONFIG: u32 = 0x0801_0008;
const SPRITE_UPDATE_PENDING: u32 = 0xa004_14d0;
const CHARACTER_PALETTE_PENDING: u32 = 0xa004_14e0;
const SPRITE_PALETTE_PENDING: u32 = 0xa004_14e4;
const VIDEO_UPDATE_BUSY: u32 = 0xa004_2a30;
const VIDEO_UPDATE_LOCK: u32 = 0xa004_2a34;
const PALETTE_WORDS: u32 = 0x200;
const MAX_SPRITE_DESCRIPTORS: i32 = 0x200;

const TIMER0_CONTROL: u32 = 0x0816_0000;
const TIMER1_CONTROL: u32 = 0x0816_1000;
const TIMER2_CONTROL: u32 = 0x0816_2000;
const TIMER2_GATE: u32 = 0x0821_0074;
const TIMER_OVERFLOW: u32 = 1 << 26;
const TIMER_IRQ_ENABLE: u32 = 1 << 27;
const TIMER_ACK: u32 = 0x8c00_0000;
const PPU_IRQ_ENABLE: u32 = 0x0801_0080;
const CARD_TIMER_SNAPSHOT: u32 = 0xa004_13c8;
const DAC_ACK: u32 = 0xc007;
const PAD_REPORT_COUNT: u32 = 0xa004_129c;
const PAD_PORT_MASK: u32 = 0xa004_12a0;
const PAD_REPORTS: u32 = 0xa004_903c;
const FILE_SLOTS: usize = 32;
const IRQ_FRAME_SLOTS: usize = 64;
const LEGACY_STATE_VERSION: u32 = 1;
const STATE_VERSION: u32 = 2;

/// Service entry points (physical DRAM addresses), measured from retail
/// titles and the resident firmware image.
pub mod entry {
    pub const OS_VERSION: u32 = 0x0b18;
    pub const MODE_SET: u32 = 0x0a1c;
    pub const VBLANK_REGISTER: u32 = 0x0a4c;
    pub const SPU_REGISTER: u32 = 0x0a88;
    pub const TICKS_GET: u32 = 0x0a94;
    pub const FILE_OPEN: u32 = 0x089c;
    pub const FILE_READ: u32 = 0x08a8;
    pub const FILE_SEEK: u32 = 0x08b4;
    pub const FILE_CLOSE: u32 = 0x08c0;
    pub const PAD_CONFIGURE: u32 = 0x08f0;
    pub const PAD_READ: u32 = 0x08fc;
    pub const PAD_RESET: u32 = 0x0908;
    pub const PAD_READY: u32 = 0x0914;
    /// Critical-section enter/leave pair (measured bodies are flag waits).
    pub const CRITICAL_ENTER: u32 = 0x0890;
    pub const CRITICAL_LEAVE: u32 = 0x08cc;
    /// Mode-field query returning whether the field equals -1.
    pub const MODE_QUERY: u32 = 0x0a28;
    /// Tick counter read (same counter as 0xa94's slot at 0x1434).
    pub const TICKS_GET2: u32 = 0x0a9a;
    /// Register a Timer 2 callback and its reload value, or stop the timer.
    pub const TIMER2_REGISTER: u32 = 0x0a58;
    /// MIU/PPU DMA setup writing measured register windows.
    pub const DMA_SETUP: u32 = 0x0b00;
    /// Memory-control unlock sequence plus a status query.
    pub const MEM_CONTROL: u32 = 0x08e4;
    pub const FRAME_TICK: u32 = 0xc500;
    pub const CARD_READER_INIT: u32 = 0x080c;
    pub const CARD_POWER_ON: u32 = 0x0818;
    pub const CARD_POWER_OFF: u32 = 0x0824;
    pub const CARD_PRESENCE: u32 = 0x0830;
    pub const CARD_GET_UID: u32 = 0x083c;
    pub const CARD_READ: u32 = 0x0848;
    pub const CARD_WRITE: u32 = 0x0854;
    pub const CARD_PAUSE_INTERRUPTS: u32 = 0x0860;
    pub const CARD_RESUME_INTERRUPTS: u32 = 0x086c;
}

/// Why a resident-service dispatch could not be completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResidentError {
    /// A fetch landed in the resident region with no native replacement.
    UnhandledResidentEntry { pc: u32 },
    /// A service returned to an address outside the game image.
    BadReturn { entry: u32, target: u32 },
    /// A service referenced a file handle that is not open.
    BadFileHandle { entry: u32, handle: u32 },
}

/// A blocking delay service call waiting for its tick budget.
#[derive(Debug, Clone, Copy)]
struct BlockedDelay {
    saved: u32,
    return_addr: u32,
}

#[derive(Debug, Clone, Copy)]
struct OpenFile {
    lba: u32,
    size: u32,
    pos: u32,
}

/// Saved CPU state for one native interrupt-handler invocation.
#[derive(Debug, Clone)]
struct IrqFrame {
    registers: [u32; 32],
    control: [u32; 32],
    ce: [u32; 2],
    pc: u32,
}

impl IrqFrame {
    const LEGACY_STATE_SIZE: usize = (32 + 32 + 1) * 4;
    const STATE_SIZE: usize = Self::LEGACY_STATE_SIZE + 2 * 4;

    fn capture(cpu: &Score7) -> Self {
        let mut registers = [0; 32];
        let mut control = [0; 32];
        for (index, slot) in registers.iter_mut().enumerate() {
            *slot = cpu.register(index).unwrap_or(0);
        }
        for (index, slot) in control.iter_mut().enumerate() {
            *slot = cpu.control_register(index).unwrap_or(0);
        }
        Self {
            registers,
            control,
            ce: cpu.ce_registers(),
            pc: cpu.pc(),
        }
    }

    fn restore(&self, cpu: &mut Score7) {
        for (index, value) in self.registers.iter().enumerate() {
            let _ = cpu.set_register(index, *value);
        }
        for (index, value) in self.control.iter().enumerate() {
            let _ = cpu.set_control_register(index, *value);
        }
        cpu.set_ce_registers(self.ce);
        cpu.set_pc(self.pc);
    }

    fn save_state(&self, writer: &mut StateWriter) {
        for &value in self.registers.iter().chain(&self.control) {
            writer.u32(value);
        }
        writer.u32(self.pc);
        for value in self.ce {
            writer.u32(value);
        }
    }

    fn read_state(reader: &mut StateReader<'_>) -> Result<Self, EmulatorError> {
        let mut registers = [0; 32];
        let mut control = [0; 32];
        for slot in registers.iter_mut().chain(&mut control) {
            *slot = reader.u32()?;
        }
        Ok(Self {
            registers,
            control,
            pc: reader.u32()?,
            ce: [reader.u32()?, reader.u32()?],
        })
    }
}

/// Native state for the firmware-resident services.
#[derive(Debug, Default)]
pub struct ResidentServices {
    files: [Option<OpenFile>; FILE_SLOTS],
    irq_frames: Vec<IrqFrame>,
    delivery_counts: std::collections::HashMap<u32, u64>,
    /// Interrupt sources observed while delivery was deferred (handler
    /// running or multiple sources in one batch).
    carry: u64,
    blocked: Option<BlockedDelay>,
    log: bool,
}

impl ResidentServices {
    const STATE_PREFIX_SIZE: usize = 4 + 8 + (1 + 4 + 4) + FILE_SLOTS * (1 + 4 + 4 + 4) + 4;
    pub(crate) const LEGACY_STATE_SIZE: usize =
        Self::STATE_PREFIX_SIZE + IRQ_FRAME_SLOTS * IrqFrame::LEGACY_STATE_SIZE;
    pub(crate) const STATE_SIZE: usize =
        Self::STATE_PREFIX_SIZE + IRQ_FRAME_SLOTS * IrqFrame::STATE_SIZE;

    pub fn new() -> Self {
        Self {
            log: std::env::var_os(crate::SERVICE_TRACE_ENV_VAR).is_some(),
            ..Self::default()
        }
    }

    pub(crate) fn save_state(&self, writer: &mut StateWriter) {
        writer.u32(STATE_VERSION);
        writer.u64(self.carry);
        writer.bool(self.blocked.is_some());
        writer.u32(self.blocked.map_or(0, |delay| delay.saved));
        writer.u32(self.blocked.map_or(0, |delay| delay.return_addr));
        for file in &self.files {
            writer.bool(file.is_some());
            writer.u32(file.map_or(0, |file| file.lba));
            writer.u32(file.map_or(0, |file| file.size));
            writer.u32(file.map_or(0, |file| file.pos));
        }
        writer.u32(self.irq_frames.len() as u32);
        for frame in &self.irq_frames {
            frame.save_state(writer);
        }
        writer.byte_slot(
            &[],
            (IRQ_FRAME_SLOTS - self.irq_frames.len()) * IrqFrame::STATE_SIZE,
        );
    }

    pub(crate) fn read_state(
        reader: &mut StateReader<'_>,
        legacy: bool,
    ) -> Result<Self, EmulatorError> {
        let expected = if legacy {
            LEGACY_STATE_VERSION
        } else {
            STATE_VERSION
        };
        if reader.u32()? != expected {
            return Err(EmulatorError::InvalidSaveState(
                "the HLE service state version is unsupported",
            ));
        }
        let carry = reader.u64()?;
        let delayed = reader.bool()?;
        let saved = reader.u32()?;
        let return_addr = reader.u32()?;
        let blocked = delayed.then_some(BlockedDelay { saved, return_addr });

        let mut files = [None; FILE_SLOTS];
        for slot in &mut files {
            let open = reader.bool()?;
            let lba = reader.u32()?;
            let size = reader.u32()?;
            let pos = reader.u32()?;
            if open {
                if pos > size
                    || lba
                        .checked_add(size.div_ceil(crate::USER_DATA_SIZE as u32))
                        .is_none()
                {
                    return Err(EmulatorError::InvalidSaveState(
                        "invalid HLE file extent or offset",
                    ));
                }
                *slot = Some(OpenFile { lba, size, pos });
            }
        }

        let depth = reader.u32()? as usize;
        if depth > IRQ_FRAME_SLOTS {
            return Err(EmulatorError::InvalidSaveState(
                "too many HLE interrupt frames",
            ));
        }
        let frame_size = if legacy {
            if depth != 0 {
                return Err(EmulatorError::InvalidSaveState(
                    "the legacy HLE state lacks CE registers for an active interrupt",
                ));
            }
            IrqFrame::LEGACY_STATE_SIZE
        } else {
            IrqFrame::STATE_SIZE
        };
        let irq_frames = (0..depth)
            .map(|_| IrqFrame::read_state(reader))
            .collect::<Result<_, _>>()?;
        reader.byte_slot((IRQ_FRAME_SLOTS - depth) * frame_size)?;
        Ok(Self {
            carry,
            blocked,
            files,
            irq_frames,
            ..Self::new()
        })
    }

    /// Classify a physical fetch address inside the resident region.
    pub fn classify(pc: u32) -> Option<ResidentFetch> {
        if matches!(
            pc,
            IRQ_RETURN_MAGIC | VBLANK_CONTINUATION_MAGIC | TIMER2_CONTINUATION_MAGIC
        ) {
            return Some(ResidentFetch::IrqReturn);
        }
        if Self::implemented_entry(pc) {
            return Some(ResidentFetch::Service(pc));
        }
        // Some titles enter a modeled trampoline at its second halfword.
        let aligned = pc & !3;
        if pc == aligned + 2 && Self::implemented_entry(aligned) {
            return Some(ResidentFetch::Service(aligned));
        }
        (RESIDENT_START..GAME_IMAGE_START)
            .contains(&pc)
            .then_some(ResidentFetch::Unhandled(pc))
    }

    fn implemented_entry(pc: u32) -> bool {
        matches!(
            pc,
            entry::OS_VERSION
                | entry::MODE_SET
                | entry::VBLANK_REGISTER
                | entry::SPU_REGISTER
                | entry::TICKS_GET
                | entry::TICKS_GET2
                | entry::FILE_OPEN
                | entry::FILE_READ
                | entry::FILE_SEEK
                | entry::FILE_CLOSE
                | entry::PAD_CONFIGURE
                | entry::PAD_READ
                | entry::PAD_RESET
                | entry::PAD_READY
                | entry::CRITICAL_ENTER
                | entry::CRITICAL_LEAVE
                | entry::MODE_QUERY
                | entry::TIMER2_REGISTER
                | entry::DMA_SETUP
                | entry::MEM_CONTROL
                | entry::FRAME_TICK
                | entry::CARD_READER_INIT
                | entry::CARD_POWER_ON
                | entry::CARD_POWER_OFF
                | entry::CARD_PRESENCE
                | entry::CARD_GET_UID
                | entry::CARD_READ
                | entry::CARD_WRITE
                | entry::CARD_PAUSE_INTERRUPTS
                | entry::CARD_RESUME_INTERRUPTS
        )
    }

    /// Run the native replacement for a service call.
    pub fn handle_service(
        &mut self,
        cpu: &mut Score7,
        bus: &mut Bus,
        disc: Option<&DiscImage>,
        entry: u32,
    ) -> Result<(), EmulatorError> {
        if self.log {
            eprintln!(
                "[svc] entry={entry:04x} ret={:08x}",
                cpu.register(3).unwrap_or(0)
            );
            // Card services: dump the call contract while the semantics are
            // being measured.
            if (entry::CARD_READER_INIT..=entry::CARD_WRITE).contains(&entry) {
                let registers = (3..8)
                    .filter_map(|index| {
                        cpu.register(index)
                            .map(|value| format!("r{index}={value:08x}"))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                eprintln!("[svc-card] entry={entry:04x} {registers}");
            }
        }
        match entry {
            entry::OS_VERSION => {
                cpu.set_register(4, OS_VERSION)?;
                self.return_register(cpu, entry)
            }
            entry::MODE_SET => {
                let mode = cpu.register(4).unwrap_or(0);
                bus.write_u32(bios_field::MODE_FIELD, mode)?;
                bus.write_u32(bios_field::MODE_FIELD_2, 0)?;
                bus.write_u32(bios_field::MODE_FLAG, 0)?;
                cpu.set_register(4, 0)?;
                self.return_register(cpu, entry)
            }
            entry::VBLANK_REGISTER => {
                let handler = cpu.register(4).unwrap_or(0);
                bus.write_u32(bios_field::VBLANK_HANDLER, handler)?;
                self.return_register(cpu, entry)
            }
            entry::SPU_REGISTER => {
                let handler = cpu.register(4).unwrap_or(0);
                bus.write_u32(bios_field::SPU_HANDLER, handler)?;
                self.return_register(cpu, entry)
            }
            entry::TICKS_GET | entry::TICKS_GET2 => {
                let ticks = bus.read_u32(bios_field::TICKS)?;
                cpu.set_register(4, ticks)?;
                self.return_register(cpu, entry)
            }
            entry::FILE_OPEN => {
                let path_pointer = cpu.register(4).unwrap_or(0);
                let handle = self.open_file(bus, disc, path_pointer);
                cpu.set_register(4, handle)?;
                self.return_register(cpu, entry)
            }
            entry::FILE_READ => {
                let handle = cpu.register(4).unwrap_or(0);
                let buffer = cpu.register(5).unwrap_or(0);
                let length = cpu.register(6).unwrap_or(0);
                let read = self.read_file(bus, disc, entry, handle, buffer, length)?;
                cpu.set_register(4, read)?;
                self.return_register(cpu, entry)
            }
            entry::FILE_SEEK => {
                let handle = cpu.register(4).unwrap_or(0);
                let offset = cpu.register(5).unwrap_or(0);
                let origin = cpu.register(6).unwrap_or(0);
                let position = self.seek_file(handle, offset, origin);
                if let Some(position) = position {
                    bus.write_u32(0xa004_2bfc, position)?;
                }
                cpu.set_register(4, position.unwrap_or(u32::MAX))?;
                self.return_register(cpu, entry)
            }
            entry::FILE_CLOSE => {
                let handle = cpu.register(4).unwrap_or(0);
                let status = if self.close_file(handle) { 0 } else { u32::MAX };
                cpu.set_register(4, status)?;
                self.return_register(cpu, entry)
            }
            entry::CARD_READER_INIT => {
                let saved = bus.read_u32(DELAY_TICKS)?;
                let return_addr = cpu.register(3).unwrap_or(0);
                if return_addr < GAME_IMAGE_START {
                    return Err(EmulatorError::Resident(ResidentError::BadReturn {
                        entry,
                        target: return_addr,
                    }));
                }
                bus.reset_card_protocol();
                self.blocked = Some(BlockedDelay { saved, return_addr });
                if self.log {
                    eprintln!(
                        "[delay] parked saved={saved} ret={return_addr:08x} frames={} psr={:08x}",
                        self.irq_frames.len(),
                        cpu.control_register(crate::cpu::CR_PSR).unwrap_or(0)
                    );
                }
                cpu.set_pc(BLOCKED_MAGIC);
                Ok(())
            }
            entry::PAD_CONFIGURE => {
                let reports = (cpu.register(4).unwrap_or(0) as i32).clamp(1, 4) as u32;
                let ports = cpu.register(5).unwrap_or(0);
                bus.write_u32(PAD_REPORT_COUNT, reports)?;
                bus.write_u32(PAD_PORT_MASK, ports)?;
                cpu.set_register(4, 0)?;
                self.return_register(cpu, entry)
            }
            entry::PAD_RESET => {
                Self::reset_pad_configuration(bus)?;
                cpu.set_register(4, 0)?;
                self.return_register(cpu, entry)
            }
            entry::TIMER2_REGISTER => {
                let handler = cpu.register(4).unwrap_or(0);
                if handler == 0 {
                    bus.write_u32(TIMER2_CONTROL, 0)?;
                } else {
                    bus.write_u32(TIMER2_GATE, 0)?;
                    bus.write_u32(TIMER2_GATE, 3)?;
                    bus.write_u32(TIMER2_CONTROL + 8, cpu.register(5).unwrap_or(0))?;
                    bus.write_u32(TIMER2_CONTROL + 4, 0)?;
                    bus.write_u32(TIMER2_CONTROL, TIMER_ACK)?;
                }
                bus.write_u32(bios_field::TIMER2_HANDLER, handler)?;
                self.return_register(cpu, entry)
            }
            // Mode-field query: measured body returns 1 when the mode
            // field equals -1, else 0 (stack-convention return).
            entry::MODE_QUERY => {
                // The polled asynchronous operation completes instantly:
                // the firmware's deferred pump (counter increments plus a
                // completion write) has no native equivalent yet, so report
                // completion and let the title proceed.
                let _ = bus.write_u32(bios_field::MODE_FIELD_2, u32::MAX);
                let _ = bus.write_u32(bios_field::MODE_FIELD, u32::MAX);
                cpu.set_register(4, 1)?;
                self.return_auto(cpu, bus, entry)
            }
            // Critical-section pair: the measured bodies toggle a firmware
            // flag with waits; serving them immediately preserves the flag
            // semantics the games rely on.
            entry::CRITICAL_ENTER | entry::CRITICAL_LEAVE => {
                cpu.set_register(4, 0)?;
                self.return_register(cpu, entry)
            }
            // DMA setup: measured body writes the argument triple into the
            // MIU window plus a PPU control register.
            entry::DMA_SETUP => {
                let first = cpu.register(4).unwrap_or(0);
                let second = cpu.register(5).unwrap_or(0);
                let third = cpu.register(6).unwrap_or(0);
                bus.write_u32(0x0807_0044, first)?;
                bus.write_u32(0x0807_0048, second)?;
                bus.write_u32(0x0807_0064, third)?;
                bus.write_u32(0x0801_00c4, first)?;
                self.return_register(cpu, entry)
            }
            // Memory-control unlock: measured body pokes the system
            // configuration register and returns a status bit.
            entry::MEM_CONTROL => {
                let current = bus.read_u32(0x0820_0048)?;
                bus.write_u32(0x0820_0048, current & !0x0000_ffff | 0x0000_ff00)?;
                let current = bus.read_u32(0x0820_0048)?;
                bus.write_u32(0x0820_0048, current | 0x0000_00ff)?;
                let current = bus.read_u32(0x0820_0048)?;
                bus.write_u32(0x0820_0048, current & 0xffff_ff00)?;
                bus.write_u32(0x0820_0048, 0xff00_0000)?;
                let status = bus.read_u32(0x0820_0078)? & 1;
                cpu.set_register(4, status)?;
                self.return_register(cpu, entry)
            }
            entry::PAD_READ => {
                Self::write_pad_reports(bus)?;
                cpu.set_register(4, PAD_REPORTS)?;
                self.return_register(cpu, entry)
            }
            entry::PAD_READY => {
                cpu.set_register(4, 1)?;
                self.return_register(cpu, entry)
            }
            // Card reader cluster: transact against the card image directly
            // (the BIOS bit-bangs GPIO and parses responses into its context
            // area; the native path skips the wire format). The BIOS stores
            // received frames at 0xa0042a70 and the card UID at 0xa00413e0.
            entry::CARD_POWER_ON | entry::CARD_POWER_OFF => {
                cpu.set_register(4, 0)?;
                self.return_register(cpu, entry)
            }
            entry::CARD_PRESENCE => {
                let response = bus.card_transact(&[0x26]);
                for (index, byte) in response.iter().take(16).enumerate() {
                    bus.write_u8(0xa004_2a70 + index as u32, *byte)?;
                }
                let present = u32::from(bus.card_inserted() && response.len() >= 2);
                cpu.set_register(4, present * 0x8000_0080)?;
                self.return_register(cpu, entry)
            }
            entry::CARD_GET_UID => {
                let mut command = [0_u8; 9];
                command[0] = 0x78;
                let response = bus.card_transact(&command);
                let mut uid = 0_u32;
                for (index, byte) in response.iter().skip(2).take(4).enumerate() {
                    bus.write_u8(0xa004_13e0 + index as u32, *byte)?;
                    uid |= u32::from(*byte) << (index * 8);
                }
                cpu.set_register(4, uid)?;
                self.return_register(cpu, entry)
            }
            // Block read (a001aad4): r4 = start card address, r5 = byte
            // count. The BIOS sends the auto-incrementing address and stores
            // the received bytes in its context buffer at 0xa0042af0, then
            // returns that pointer; the game reads the data from DRAM.
            entry::CARD_READ => {
                const CARD_BLOCK_BUFFER: u32 = 0xa004_2af0;
                let address = cpu.register(4).unwrap_or(0) as u8;
                let count = (cpu.register(5).unwrap_or(0) as usize).min(CARD_SIZE);
                let mut command = [0_u8; 9];
                command[0] = 0x01;
                for index in 0..count {
                    command[1] = address.wrapping_add(index as u8);
                    let response = bus.card_transact(&command);
                    let value = response.get(1).copied().unwrap_or(0);
                    bus.write_u8(CARD_BLOCK_BUFFER + index as u32, value)?;
                }
                cpu.set_register(4, CARD_BLOCK_BUFFER)?;
                self.return_register(cpu, entry)
            }
            // Block write (a001ab88): r4 = source pointer in guest memory,
            // r5 = card address, r6 = length. A direct card transaction
            // provides its acknowledgment synchronously.
            entry::CARD_WRITE => {
                let source = cpu.register(4).unwrap_or(0);
                let address = cpu.register(5).unwrap_or(0) as u8;
                let count = (cpu.register(6).unwrap_or(0) as usize).min(CARD_SIZE);
                let mut command = [0_u8; 9];
                command[0] = 0x53;
                let mut complete = true;
                for index in 0..count {
                    let value = bus.read_u8(source.wrapping_add(index as u32))?;
                    command[1] = address.wrapping_add(index as u8);
                    command[2] = value;
                    let response = bus.card_transact(&command);
                    complete &= response.len() >= 2;
                }
                cpu.set_register(4, u32::from(complete))?;
                self.return_register(cpu, entry)
            }
            entry::CARD_PAUSE_INTERRUPTS | entry::CARD_RESUME_INTERRUPTS => {
                let pause = entry == entry::CARD_PAUSE_INTERRUPTS;
                Self::set_card_interrupt_pause(bus, pause)?;
                cpu.set_register(4, if pause { 0x8816_5000 } else { 0x8801_0080 })?;
                cpu.set_register(5, u32::from(!pause))?;
                self.return_register(cpu, entry)
            }
            entry::FRAME_TICK => {
                let ticks = bus.read_u32(bios_field::FRAME_TICKS)?;
                bus.write_u32(bios_field::FRAME_TICKS, ticks.wrapping_add(1))?;
                bus.write_u32(PPU_FRAME_SERVICE_REG, 1)?;
                self.return_via_stack(cpu, bus, entry)
            }
            other => Err(EmulatorError::Resident(
                ResidentError::UnhandledResidentEntry { pc: other },
            )),
        }
    }

    fn set_card_interrupt_pause(bus: &mut Bus, pause: bool) -> Result<(), EmulatorError> {
        for index in 0..6 {
            let control = TIMER0_CONTROL + index * 0x1000;
            let snapshot = CARD_TIMER_SNAPSHOT + index * 4;
            if pause {
                bus.write_u32(snapshot, bus.read_u32(control)?)?;
                bus.write_u32(control, 0)?;
            } else if bus.read_u32(snapshot)? & TIMER_IRQ_ENABLE != 0 {
                bus.write_u32(control, TIMER_ACK)?;
            }
        }
        bus.write_u32(PPU_IRQ_ENABLE, u32::from(!pause))
    }

    pub(crate) fn reset_pad_configuration(bus: &mut Bus) -> Result<(), EmulatorError> {
        bus.write_u32(PAD_REPORT_COUNT, 2)?;
        bus.write_u32(PAD_PORT_MASK, 3)
    }

    fn write_pad_reports(bus: &mut Bus) -> Result<(), EmulatorError> {
        let count = bus.read_u32(PAD_REPORT_COUNT)? as usize;
        let mask = bus.read_u32(PAD_PORT_MASK)?;
        let controllers = bus.input().controllers;
        let ports = (0..4).filter(|port| mask & (1 << port) != 0).take(count);
        for (index, port) in ports.enumerate() {
            // The high byte identifies the port, or 0xff for an absent pad.
            let (buttons, axes) = match controllers.get(port) {
                Some(controller) => {
                    let [first, second, y, x] = controller.packet();
                    (
                        u32::from_le_bytes([first, second, 0, port as u8]),
                        u32::from(u16::from_le_bytes([y, x])),
                    )
                }
                None => (0xff00_0000, 0x7f7f),
            };
            let report = PAD_REPORTS + index as u32 * 8;
            bus.write_u32(report, buttons)?;
            bus.write_u32(report + 4, axes)?;
        }
        Ok(())
    }

    /// Saved program counters of the in-flight delivery frames.
    pub fn irq_frame_pcs(&self) -> Vec<u32> {
        self.irq_frames.iter().map(|frame| frame.pc).collect()
    }

    /// Whether a blocking service call is parked.
    pub fn is_parked(&self, pc: u32) -> bool {
        self.blocked.is_some() && pc & crate::ADDRESS_MASK == BLOCKED_MAGIC
    }

    /// Wake check for a parked blocking delay: completed once ten delay
    /// ticks have passed since entry. Restores the return address and the
    /// measured return value.
    pub fn poll_blocked(&mut self, cpu: &mut Score7, bus: &mut Bus) -> bool {
        if !self.is_parked(cpu.pc()) {
            return false;
        }
        let Some(blocked) = self.blocked else {
            return false;
        };
        let now = bus.read_u32(DELAY_TICKS).unwrap_or(0);
        if self.log {
            static ONCE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let seen = ONCE.load(std::sync::atomic::Ordering::Relaxed);
            if now != seen {
                ONCE.store(now, std::sync::atomic::Ordering::Relaxed);
                eprintln!(
                    "[delay] parked poll: now={now} saved={} target=+{} carry={:x} psr={:08x}",
                    blocked.saved,
                    now.wrapping_sub(blocked.saved),
                    self.carry,
                    cpu.control_register(crate::cpu::CR_PSR).unwrap_or(0)
                );
            }
        }
        if now.wrapping_sub(blocked.saved) < DELAY_TICKS_PER_SLEEP {
            return false;
        }
        self.blocked = None;
        if self.log {
            eprintln!(
                "[delay] woke after {} ticks",
                now.wrapping_sub(blocked.saved)
            );
        }
        let _ = cpu.set_register(4, 0);
        let _ = cpu.set_register(28, FIRMWARE_CONTEXT);
        cpu.set_pc(blocked.return_addr);
        true
    }

    /// Interrupt sources deferred from earlier steps.
    pub fn carry(&self) -> u64 {
        self.carry
    }

    /// Store deferred interrupt sources for the next step.
    pub fn set_carry(&mut self, pending: u64) {
        self.carry = pending;
    }

    /// Whether native delivery may run now: the CPU only takes interrupts
    /// when the program-status word enables them, and the dispatcher keeps
    /// them disabled while a handler runs.
    pub fn delivery_allowed(&self, cpu: &Score7) -> bool {
        self.irq_frames.len() < IRQ_FRAME_SLOTS
            && cpu
                .control_register(crate::cpu::CR_PSR)
                .is_some_and(|psr| psr & 1 != 0)
    }

    /// Dispatch a device interrupt through its native BIOS continuation.
    pub fn deliver_irq(
        &mut self,
        cpu: &mut Score7,
        bus: &mut Bus,
        source: u8,
    ) -> Result<(), EmulatorError> {
        if self.log {
            let count = self.delivery_counts.entry(u32::from(source)).or_default();
            *count += 1;
            if *count <= 5 || *count % 5000 == 1 {
                eprintln!("[irq-count] source={source} n={count}");
            }
        }
        let (handler_slot, return_magic) = match source {
            PPU_INTERRUPT_SOURCE => (bios_field::VBLANK_HANDLER, VBLANK_CONTINUATION_MAGIC),
            SPU_INTERRUPT_SOURCE => (bios_field::SPU_HANDLER, IRQ_RETURN_MAGIC),
            TIMER_INTERRUPT_SOURCE => {
                if bus.read_u32(TIMER1_CONTROL)? & TIMER_OVERFLOW != 0 {
                    bus.write_u32(TIMER1_CONTROL, TIMER_ACK)?;
                }
                if bus.read_u32(TIMER0_CONTROL)? & TIMER_OVERFLOW != 0 {
                    bus.write_u32(TIMER0_CONTROL, TIMER_ACK)?;
                    let ticks = bus.read_u32(bios_field::TICKS)?;
                    bus.write_u32(bios_field::TICKS, ticks.wrapping_add(1))?;
                    let ticks = bus.read_u32(DELAY_TICKS)?;
                    bus.write_u32(DELAY_TICKS, ticks.wrapping_add(1))?;
                }
                if bus.read_u32(TIMER2_CONTROL)? & TIMER_OVERFLOW == 0 {
                    return Ok(());
                }
                (bios_field::TIMER2_HANDLER, TIMER2_CONTINUATION_MAGIC)
            }
            _ => return Ok(()),
        };
        let handler = bus.read_u32(handler_slot)?;
        if handler < GAME_IMAGE_START {
            return match source {
                PPU_INTERRUPT_SOURCE => Self::default_vblank(bus),
                SPU_INTERRUPT_SOURCE => bus.write_u32(crate::audio::DAC_INTERRUPT_STATUS, DAC_ACK),
                TIMER_INTERRUPT_SOURCE => bus.write_u32(TIMER2_CONTROL, TIMER_ACK),
                _ => unreachable!(),
            };
        }
        if self.log {
            let captured = cpu.register(0).unwrap_or(0);
            let stack_like = (0xa0f0_0000..0xa100_0000).contains(&captured)
                || captured == 0x2000_0000
                || captured == 0;
            if !stack_like {
                eprintln!(
                    "[irq-badr0] source={source} captured-r0={captured:08x} pc={:08x} depth={}",
                    cpu.pc(),
                    self.irq_frames.len()
                );
            }
        }
        self.irq_frames.push(IrqFrame::capture(cpu));
        if self.log {
            eprintln!(
                "[irq-frame] depth={} pc->{:08x} r3={:08x} psr={:08x}",
                self.irq_frames.len(),
                handler,
                return_magic,
                cpu.control_register(crate::cpu::CR_PSR).unwrap_or(0)
            );
        }
        let _ = cpu.set_register(3, return_magic);
        let _ = cpu.set_register(4, handler);
        let _ = cpu.set_register(28, FIRMWARE_CONTEXT);
        let stack = cpu.register(0).unwrap_or(0x00ff_fff0);
        let _ = cpu.set_register(0, stack.wrapping_sub(0x100));
        cpu.enter_resident_interrupt(source);
        cpu.set_pc(handler);
        if self.log {
            eprintln!("[irq-deliver] source={source} handler={handler:05x}");
        }
        Ok(())
    }

    fn default_vblank(bus: &mut Bus) -> Result<(), EmulatorError> {
        let ticks = bus.read_u16(bios_field::FRAME_TICKS)?;
        bus.write_u16(bios_field::FRAME_TICKS, ticks.wrapping_add(1))?;
        if bus.read_u32(VIDEO_UPDATE_LOCK)? == 0 && bus.read_u32(VIDEO_UPDATE_BUSY)? == 0 {
            Self::flush_palette(bus, CHARACTER_PALETTE_PENDING, 0xa004_6eb0, 0x0801_1000)?;
            Self::flush_palette(bus, SPRITE_PALETTE_PENDING, 0xa004_86b0, 0x0801_1800)?;
            if bus.read_u32(SPRITE_UPDATE_PENDING)? != 0 {
                let count = bus.read_u32(bios_field::SPRITE_LIST_LIMIT)?;
                let descriptors = (count as i32).clamp(0, MAX_SPRITE_DESCRIPTORS) as u32;
                Self::copy_video_words(bus, bios_field::SPRITE_LIST, 0x0801_4000, descriptors * 2)?;
                bus.write_u32(SPRITE_CONFIG, count)?;
                bus.write_u32(SPRITE_UPDATE_PENDING, 0)?;
            }
        }
        bus.write_u32(PPU_FRAME_SERVICE_REG, 1)
    }

    fn flush_palette(
        bus: &mut Bus,
        pending: u32,
        source: u32,
        destination: u32,
    ) -> Result<(), EmulatorError> {
        if bus.read_u32(pending)? != 0 {
            Self::copy_video_words(bus, source, destination, PALETTE_WORDS)?;
            bus.write_u32(pending, 0)?;
        }
        Ok(())
    }

    fn copy_video_words(
        bus: &mut Bus,
        source: u32,
        destination: u32,
        words: u32,
    ) -> Result<(), EmulatorError> {
        for offset in (0..words).map(|index| index * 4) {
            let word = bus.read_u32(source + offset)?;
            bus.write_u32(destination + offset, word)?;
        }
        Ok(())
    }

    /// Restore the interrupted state when a native handler returns. The
    /// VBlank continuation first performs the firmware's post-handler
    /// bookkeeping: the frame-tick increment and the PPU acknowledge.
    pub fn return_from_irq(
        &mut self,
        cpu: &mut Score7,
        bus: &mut Bus,
    ) -> Result<(), EmulatorError> {
        if self.log {
            eprintln!(
                "[irq-return] magic={:04x} depth={}",
                cpu.pc() & crate::ADDRESS_MASK,
                self.irq_frames.len()
            );
        }
        let pc = cpu.pc() & crate::ADDRESS_MASK;
        let invalid_return = EmulatorError::Resident(ResidentError::UnhandledResidentEntry { pc });
        let frame = self
            .irq_frames
            .last()
            .ok_or_else(|| invalid_return.clone())?;
        match pc {
            VBLANK_CONTINUATION_MAGIC => {
                let ticks = bus.read_u32(bios_field::FRAME_TICKS)?;
                bus.write_u32(bios_field::FRAME_TICKS, ticks.wrapping_add(1))?;
                bus.write_u32(PPU_FRAME_SERVICE_REG, 1)?;
            }
            TIMER2_CONTINUATION_MAGIC => bus.write_u32(TIMER2_CONTROL, TIMER_ACK)?,
            IRQ_RETURN_MAGIC => bus.write_u32(crate::audio::DAC_INTERRUPT_STATUS, DAC_ACK)?,
            _ => return Err(invalid_return),
        }
        frame.restore(cpu);
        self.irq_frames.pop();
        Ok(())
    }

    /// Return from a register-convention service: `r3` holds the address.
    fn return_register(&self, cpu: &mut Score7, entry: u32) -> Result<(), EmulatorError> {
        let target = cpu.register(3).unwrap_or(0);
        let _ = cpu.set_register(28, FIRMWARE_CONTEXT);
        if target >= GAME_IMAGE_START {
            cpu.set_pc(target);
            Ok(())
        } else {
            Err(EmulatorError::Resident(ResidentError::BadReturn {
                entry,
                target,
            }))
        }
    }

    /// Return using whichever convention the caller used: a valid `r3`
    /// wins, otherwise the return address is read from the caller's stack
    /// slots (services whose epilogue pops both `r2` and `r3`).
    fn return_auto(
        &self,
        cpu: &mut Score7,
        bus: &mut Bus,
        entry: u32,
    ) -> Result<(), EmulatorError> {
        let register_target = cpu.register(3).unwrap_or(0);
        if register_target >= GAME_IMAGE_START {
            return self.return_register(cpu, entry);
        }
        self.return_via_stack(cpu, bus, entry)
    }

    /// Return from a stack-convention service (frame tick): the caller
    /// pushed `r2` and the return address above the entry stack pointer.
    fn return_via_stack(
        &self,
        cpu: &mut Score7,
        bus: &mut Bus,
        entry: u32,
    ) -> Result<(), EmulatorError> {
        let stack = cpu.register(0).unwrap_or(0);
        let saved_r2 = bus.read_u32(stack)?;
        let target = bus.read_u32(stack.wrapping_add(4))?;
        let _ = cpu.set_register(2, saved_r2);
        let _ = cpu.set_register(3, target);
        let _ = cpu.set_register(0, stack.wrapping_add(8));
        let _ = cpu.set_register(28, FIRMWARE_CONTEXT);
        if target >= GAME_IMAGE_START {
            cpu.set_pc(target);
            Ok(())
        } else {
            Err(EmulatorError::Resident(ResidentError::BadReturn {
                entry,
                target,
            }))
        }
    }

    fn open_file(&mut self, bus: &mut Bus, disc: Option<&DiscImage>, path_pointer: u32) -> u32 {
        let mut path = String::new();
        for offset in 0..260u32 {
            let Ok(byte) = bus.read_u8(path_pointer.wrapping_add(offset)) else {
                break;
            };
            if byte == 0 {
                break;
            }
            path.push(byte as char);
        }
        let normalized: String = path
            .chars()
            .map(|character| if character == '\\' { '/' } else { character })
            .collect();
        let opened = match disc {
            Some(disc) => match iso9660::find_file(disc, &normalized) {
                Ok(file) => Some(OpenFile {
                    lba: file.lba,
                    size: file.size,
                    pos: 0,
                }),
                Err(error) => {
                    if self.log {
                        eprintln!("[svc-file] find '{normalized}' error: {error}");
                    }
                    None
                }
            },
            None => None,
        };
        match opened {
            Some(file) => {
                let Some(index) = self.files.iter().position(Option::is_none) else {
                    return u32::MAX;
                };
                let handle = (index + 1) as u32;
                self.files[index] = Some(file);
                if self.log {
                    eprintln!("[svc-file] open \"{path}\" -> {handle:04x}");
                }
                handle
            }
            None => {
                if self.log {
                    eprintln!("[svc-file] open \"{path}\" failed");
                }
                u32::MAX
            }
        }
    }

    fn read_file(
        &mut self,
        bus: &mut Bus,
        disc: Option<&DiscImage>,
        entry: u32,
        handle: u32,
        buffer: u32,
        length: u32,
    ) -> Result<u32, EmulatorError> {
        let Some(slot) = self.files.get_mut(handle.wrapping_sub(1) as usize) else {
            return Err(EmulatorError::Resident(ResidentError::BadFileHandle {
                entry,
                handle,
            }));
        };
        let Some(file) = slot.as_mut() else {
            return Err(EmulatorError::Resident(ResidentError::BadFileHandle {
                entry,
                handle,
            }));
        };
        let Some(disc) = disc else {
            return Ok(0);
        };
        let remaining = file.size - file.pos.min(file.size);
        let count = length.min(remaining);
        let mut copied = 0_u32;
        let mut chunk = Vec::new();
        while copied < count {
            let sector_offset = (file.pos + copied) % crate::USER_DATA_SIZE as u32;
            let space = crate::USER_DATA_SIZE as u32 - sector_offset;
            let take = space.min(count - copied);
            let lba = file.lba + (file.pos + copied) / crate::USER_DATA_SIZE as u32;
            let sector = disc.read_sector(lba)?;
            let start = sector_offset as usize;
            chunk.extend_from_slice(&sector[start..start + take as usize]);
            copied += take;
        }
        if !chunk.is_empty() {
            bus.load_dram(buffer, &chunk)?;
        }
        file.pos += copied;
        if self.log && copied > 0 {
            eprintln!(
                "[svc-file] read {handle:04x} {buffer:08x} {copied}/{length} (pos {} of {})",
                file.pos, file.size
            );
        }
        Ok(copied)
    }

    fn seek_file(&mut self, handle: u32, offset: u32, origin: u32) -> Option<u32> {
        let file = self
            .files
            .get_mut(handle.checked_sub(1)? as usize)?
            .as_mut()?;
        let position = match origin {
            0 if offset <= file.size => offset,
            // The firmware rejects relative seeks.
            0 | 1 => return None,
            _ => file.size.checked_sub(offset)?,
        };
        file.pos = position;
        Some(position)
    }

    fn close_file(&mut self, handle: u32) -> bool {
        self.files
            .get_mut(handle.wrapping_sub(1) as usize)
            .and_then(Option::take)
            .is_some()
    }
}

/// What the emulator should do with a fetch inside the resident region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResidentFetch {
    /// A native service call.
    Service(u32),
    /// A native interrupt handler returning to the interrupted state.
    IrqReturn,
    /// A resident address with no native replacement (structured stop).
    Unhandled(u32),
}

impl std::fmt::Display for ResidentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnhandledResidentEntry { pc } => {
                write!(
                    formatter,
                    "no native replacement for resident entry 0x{pc:04x}"
                )
            }
            Self::BadReturn { entry, target } => {
                write!(
                    formatter,
                    "service 0x{entry:04x} returned to invalid 0x{target:08x}"
                )
            }
            Self::BadFileHandle { entry, handle } => {
                write!(
                    formatter,
                    "service 0x{entry:04x} used closed handle {handle:04x}"
                )
            }
        }
    }
}

impl std::error::Error for ResidentError {}
