use crate::{
    cycles_per_instruction,
    resident_services::{ResidentError, ResidentFetch, ResidentServices},
    Bus, CardImage, DiscImage, EmulatorError, Firmware, InputState, Score7, StepOutcome,
};

pub const DISPLAY_WIDTH: usize = 640;
pub const DISPLAY_HEIGHT: usize = 480;
pub const EMULATION_STRATEGY: &str = "lle";
const INITIAL_DISPLAY_WIDTH: usize = 320;
const INITIAL_DISPLAY_HEIGHT: usize = 240;

/// How the machine enters the game: through the real firmware (LLE) or
/// through the HLE boot path without firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BootMode {
    /// Boot through the real firmware ROMs.
    #[default]
    Firmware,
    /// Boot the game directly with the measured handoff state.
    Hle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionReport {
    pub instructions: u64,
    pub cycles: u64,
    pub start_pc: u32,
    pub end_pc: u32,
    pub exceptions: u64,
}

#[derive(Debug)]
pub struct Emulator {
    cpu: Score7,
    bus: Bus,
    disc: Option<DiscImage>,
    boot_mode: BootMode,
    resident: ResidentServices,
    profile_pcs: bool,
    pc_profile: std::collections::HashMap<u32, u64>,
    state_dump_pc: std::sync::OnceLock<Option<u32>>,
    state_dumped: bool,
    state_occurrence: u64,
    state_dump_occurrence: std::sync::OnceLock<u64>,
    stack_probe: std::sync::OnceLock<bool>,
    /// Idle-loop fast-forward tracker: consecutive steps at the same PC
    /// without a device-register write.
    idle_pc: u32,
    idle_steps: u32,
    framebuffer: Vec<u32>,
    audio_samples: Vec<i16>,
    uart_output: Vec<u8>,
    input: InputState,
    frame_index: u64,
    display_width: usize,
    display_height: usize,
}
/// Same-PC iterations before the idle fast-forward engages; 4096 spins at
/// six cycles each are ~0.2 ms of emulated time, far below any real work.
const IDLE_FAST_FORWARD_STEPS: u32 = 4096;

impl Emulator {
    pub fn new(firmware: Firmware) -> Self {
        Self::with_bus(Bus::new(firmware), BootMode::Firmware)
    }

    /// Machine without firmware; call [`Emulator::boot_hle`] after attaching
    /// a disc.
    pub fn new_hle() -> Self {
        Self::with_bus(Bus::new_hle(), BootMode::Hle)
    }

    fn with_bus(bus: Bus, boot_mode: BootMode) -> Self {
        Self {
            cpu: Score7::new(),
            bus,
            disc: None,
            boot_mode,
            resident: ResidentServices::new(),
            profile_pcs: std::env::var_os("HYPERSCANEMU_PC_PROFILE").is_some(),
            pc_profile: std::collections::HashMap::new(),
            state_dump_pc: std::sync::OnceLock::new(),
            state_dumped: false,
            state_occurrence: 0,
            idle_pc: 0,
            idle_steps: 0,
            state_dump_occurrence: std::sync::OnceLock::new(),
            stack_probe: std::sync::OnceLock::new(),
            framebuffer: vec![0; INITIAL_DISPLAY_WIDTH * INITIAL_DISPLAY_HEIGHT],
            audio_samples: Vec::new(),
            uart_output: Vec::new(),
            input: InputState::default(),
            frame_index: 0,
            display_width: INITIAL_DISPLAY_WIDTH,
            display_height: INITIAL_DISPLAY_HEIGHT,
        }
    }

    /// Boot mode selected for this machine.
    pub fn boot_mode(&self) -> BootMode {
        self.boot_mode
    }

    /// Emulation strategy in effect: `lle` with firmware, `hle` without.
    pub fn emulation_strategy(&self) -> &'static str {
        match self.boot_mode {
            BootMode::Firmware => EMULATION_STRATEGY,
            BootMode::Hle => "hle",
        }
    }

    pub fn reset(&mut self) -> Result<(), EmulatorError> {
        self.cpu.reset();
        self.bus.reset();
        self.resident = ResidentServices::new();
        self.idle_pc = 0;
        self.idle_steps = 0;
        self.bus.set_disc(self.disc.as_ref());
        self.framebuffer
            .resize(INITIAL_DISPLAY_WIDTH * INITIAL_DISPLAY_HEIGHT, 0);
        self.framebuffer.fill(0);
        self.audio_samples.clear();
        self.uart_output.clear();
        self.input = InputState::default();
        self.frame_index = 0;
        self.display_width = INITIAL_DISPLAY_WIDTH;
        self.display_height = INITIAL_DISPLAY_HEIGHT;
        if self.boot_mode == BootMode::Hle {
            let disc = self.disc.as_ref().ok_or(EmulatorError::InvalidDisc(
                "HLE boot requires an attached game disc",
            ))?;
            crate::hle_boot::boot(&mut self.cpu, &mut self.bus, disc)?;
        }
        Ok(())
    }

    /// Boot the attached disc through the HLE path without firmware.
    pub fn boot_hle(&mut self) -> Result<(), EmulatorError> {
        self.boot_mode = BootMode::Hle;
        self.reset()
    }

    pub fn set_input(&mut self, input: InputState) {
        self.input = input;
        self.bus.set_input(input);
    }

    pub fn attach_disc(&mut self, disc: DiscImage) {
        self.disc = Some(disc);
        self.bus.set_disc(self.disc.as_ref());
    }

    pub fn eject_disc(&mut self) -> Option<DiscImage> {
        let disc = self.disc.take();
        self.bus.set_disc(None);
        disc
    }

    pub fn insert_card(&mut self, card: CardImage) -> Option<CardImage> {
        self.bus.insert_card(card)
    }

    /// Read the inserted RFID image without changing the reader state.
    pub fn card(&self) -> Option<&CardImage> {
        self.bus.card()
    }

    pub fn eject_card(&mut self) -> Option<CardImage> {
        self.bus.eject_card()
    }

    pub fn disc(&self) -> Option<&DiscImage> {
        self.disc.as_ref()
    }

    pub fn cd_command_trace(&self) -> Vec<crate::CdCommandTrace> {
        self.bus.cd_command_trace()
    }

    pub fn cd_servo_state(&self) -> crate::CdServoState {
        self.bus.cd_servo_state()
    }

    /// End-of-run firmware activity summary, `None` while the
    /// `HYPERSCANEMU_TRACE_BIOS_FETCH` trace is disabled.
    pub fn bios_activity_summary(&self) -> Option<String> {
        self.bus.bios_activity_summary()
    }

    /// Take the DRAM image captured at the BIOS-to-game handoff, if the
    /// trace captured one.
    pub fn take_handoff_dram(&mut self) -> Option<Vec<u8>> {
        self.bus.take_handoff_dram()
    }

    /// First-read samples of the firmware-resident data area (diff oracle).
    pub fn resident_data_samples(&self) -> Vec<((u32, u32), u8)> {
        self.bus.resident_data_samples()
    }

    /// Occurrence count of the state-dump target PC.
    pub fn state_occurrence(&self) -> u64 {
        self.state_occurrence
    }

    /// Saved PCs of the in-flight native delivery frames.
    pub fn irq_frame_pcs(&self) -> Vec<u32> {
        self.resident.irq_frame_pcs()
    }

    /// Top executed PCs when `HYPERSCANEMU_PC_PROFILE` is set.
    pub fn pc_profile_summary(&self) -> Vec<(u32, u64)> {
        let mut entries: Vec<(u32, u64)> =
            self.pc_profile.iter().map(|(pc, n)| (*pc, *n)).collect();
        entries.sort_unstable_by_key(|(_, count)| std::cmp::Reverse(*count));
        entries.truncate(24);
        entries
    }

    pub fn cpu(&self) -> &Score7 {
        &self.cpu
    }

    pub fn bus(&self) -> &Bus {
        &self.bus
    }

    pub fn step(&mut self) -> Result<StepOutcome, EmulatorError> {
        self.step_until(u64::MAX)
    }

    fn step_until(&mut self, cycle_limit: u64) -> Result<StepOutcome, EmulatorError> {
        let frame = self.bus.frame_sequence();
        self.trace_step();
        self.bus
            .set_execution_context(self.cpu.pc(), self.cpu.register(3).unwrap_or(0));
        let hle = self.boot_mode == BootMode::Hle;
        let outcome = if hle && self.resident.is_parked(self.cpu.pc()) {
            // Time passes while the service sleeps.
            StepOutcome::Advanced { width: 4 }
        } else if hle && self.dispatch_resident_fetch()? {
            // The resulting PC needs its own resident check before fetching.
            StepOutcome::Advanced { width: 0 }
        } else {
            self.cpu.step(&mut self.bus)?
        };
        if !matches!(outcome, StepOutcome::Exception { width: 0, .. }) {
            let elapsed = self.bus.elapsed_cycles();
            self.bus
                .tick(cycles_per_instruction().min(cycle_limit - elapsed))?;
        }
        if let Some(disc) = &self.disc {
            self.bus.service_cd(disc)?;
        }
        self.deliver_interrupts()?;
        self.fast_forward_idle(frame, cycle_limit)?;
        Ok(outcome)
    }

    fn trace_step(&mut self) {
        if self
            .stack_probe
            .get_or_init(|| std::env::var_os("HYPERSCANEMU_STACK_PROBE").is_some())
            == &true
            && !self.state_dumped
            && self.boot_mode == BootMode::Hle
        {
            let sp = self.cpu.register(0).unwrap_or(0);
            if sp != 0 && sp < 0x0100_0000 {
                let registers = (0..32)
                    .filter_map(|index| {
                        let value = self.cpu.register(index)?;
                        Some(format!("r{index}={value:08x}"))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                eprintln!(
                    "[stack-probe] r0 broken: sp={sp:08x} pc={:08x} cr3={:08x}",
                    self.cpu.pc(),
                    self.cpu
                        .control_register(crate::cpu::CR_EXCEPTION_VECTOR)
                        .unwrap_or(0)
                );
                eprintln!("registers: {registers}");
                self.state_dumped = true;
            }
        }
        let target = *self.state_dump_pc.get_or_init(|| {
            std::env::var("HYPERSCANEMU_STATE_DUMP_AT_PC")
                .ok()
                .and_then(|value| u32::from_str_radix(value.trim_start_matches("0x"), 16).ok())
        });
        if let Some(target) = target {
            if self.cpu.pc() & crate::ADDRESS_MASK == target {
                self.state_occurrence += 1;
                let wanted = *self.state_dump_occurrence.get_or_init(|| {
                    std::env::var("HYPERSCANEMU_STATE_DUMP_OCCURRENCE")
                        .ok()
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or(1)
                });
                if self.state_occurrence == wanted {
                    if let Ok(path) = std::env::var("HYPERSCANEMU_STATE_DUMP_PATH") {
                        let _ = std::fs::write(path, self.serialize());
                        eprintln!("[state-dump] wrote state at PC {target:08x}");
                    }
                }
            }
        }
        if self.profile_pcs {
            let count = self.pc_profile.entry(self.cpu.pc() & !1).or_insert(0);
            *count += 1;
        }
    }

    fn dispatch_resident_fetch(&mut self) -> Result<bool, EmulatorError> {
        match ResidentServices::classify(self.cpu.pc() & crate::ADDRESS_MASK) {
            Some(ResidentFetch::IrqReturn) => {
                self.resident
                    .return_from_irq(&mut self.cpu, &mut self.bus)?;
                Ok(true)
            }
            Some(ResidentFetch::Service(entry)) => {
                self.resident.handle_service(
                    &mut self.cpu,
                    &mut self.bus,
                    self.disc.as_ref(),
                    entry,
                )?;
                Ok(true)
            }
            Some(ResidentFetch::Unhandled(pc)) => Err(EmulatorError::Resident(
                ResidentError::UnhandledResidentEntry { pc },
            )),
            None => Ok(false),
        }
    }

    fn deliver_interrupts(&mut self) -> Result<(), EmulatorError> {
        let mut pending = self.bus.take_pending_interrupts();
        if self.boot_mode == BootMode::Hle {
            pending |= self.resident.carry();
            let delivery_allowed = pending != 0 && self.resident.delivery_allowed(&self.cpu);
            if delivery_allowed {
                // A native callback can acknowledge an interrupt that
                // raised the same source again while delivery was deferred.
                pending &= self.bus.active_interrupts();
            }
            // Deliver at most one source per step, highest vector first like
            // the CPU's arbitration, and only while interrupts are enabled;
            // everything else stays pending until the handler returns.
            if pending != 0 && delivery_allowed {
                let source = 63 - pending.leading_zeros();
                let source = u8::try_from(source).unwrap_or(0);
                // Delivered or dropped (no handler): the source leaves the
                // pending set either way.
                self.resident
                    .deliver_irq(&mut self.cpu, &mut self.bus, source)?;
                pending &= !(1_u64 << source);
            }
            self.resident.set_carry(pending);
            // Allow the interrupted delay to wake once the IRQ callback returns.
            self.resident.poll_blocked(&mut self.cpu, &mut self.bus);
        } else {
            for source in 1..64 {
                if pending & (1_u64 << source) != 0 {
                    self.cpu.request_interrupt(source)?;
                }
            }
        }
        Ok(())
    }

    fn fast_forward_idle(&mut self, frame: u64, cycle_limit: u64) -> Result<(), EmulatorError> {
        // Idle-loop fast-forward: a spin parked at one PC that only reads
        // devices makes no progress until the next peripheral event, so
        // advancing the bus by that wait is equivalent to stepping every
        // iteration. Any device-register write disqualifies the loop.
        let wrote_mmio = self.bus.take_mmio_write_activity();
        let pc = self.cpu.pc() & crate::ADDRESS_MASK;
        if pc == self.idle_pc && !wrote_mmio {
            self.idle_steps += 1;
        } else {
            self.idle_pc = pc;
            self.idle_steps = 0;
        }
        if self.idle_steps >= IDLE_FAST_FORWARD_STEPS {
            self.idle_steps = 0;
            let remaining = cycle_limit - self.bus.elapsed_cycles();
            if remaining != 0 && self.bus.frame_sequence() == frame && !self.cpu.interrupt_ready() {
                if let Some(cycles) = self.bus.cycles_until_next_event() {
                    self.bus.tick(cycles.min(remaining))?;
                    if let Some(disc) = &self.disc {
                        self.bus.service_cd(disc)?;
                    }
                    self.deliver_interrupts()?;
                }
            }
        }
        Ok(())
    }

    pub fn run_instructions(&mut self, budget: u64) -> Result<ExecutionReport, EmulatorError> {
        let start_pc = self.cpu.pc();
        let start_cycles = self.cpu.cycles();
        let mut exceptions = 0;
        for _ in 0..budget {
            if matches!(self.step()?, StepOutcome::Exception { .. }) {
                exceptions += 1;
            }
        }
        Ok(ExecutionReport {
            instructions: budget,
            cycles: self.cpu.cycles().wrapping_sub(start_cycles),
            start_pc,
            end_pc: self.cpu.pc(),
            exceptions,
        })
    }

    pub fn run_frame(&mut self) -> Result<(), EmulatorError> {
        let frame = self.bus.frame_sequence();
        while self.bus.frame_sequence() == frame {
            self.step()?;
        }
        self.update_video()?;
        self.bus.drain_audio_samples(&mut self.audio_samples);
        Ok(())
    }

    /// Advance one 60 Hz frontend tick and deliver 1/60 second of PCM.
    /// Keep displaying the latest completed hardware frame between refreshes.
    pub fn run_frontend_frame(&mut self) -> Result<(), EmulatorError> {
        let deadline = self.bus.elapsed_cycles() + crate::CPU_CLOCK_HZ / 60;
        while self.bus.elapsed_cycles() < deadline {
            let frame = self.bus.frame_sequence();
            self.step_until(deadline)?;
            if self.bus.frame_sequence() != frame {
                self.update_video()?;
            }
        }
        self.bus.drain_audio_samples(&mut self.audio_samples);
        Ok(())
    }

    fn update_video(&mut self) -> Result<(), EmulatorError> {
        let (width, height) = self.bus.render_frame(&mut self.framebuffer)?;
        self.display_width = width;
        self.display_height = height;
        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(())
    }

    pub fn framebuffer(&self) -> &[u32] {
        &self.framebuffer
    }

    pub fn audio_samples(&self) -> &[i16] {
        &self.audio_samples
    }

    pub fn drain_uart_output(&mut self) -> Vec<u8> {
        self.bus.drain_uart_output(&mut self.uart_output);
        std::mem::take(&mut self.uart_output)
    }

    pub fn frame_index(&self) -> u64 {
        self.frame_index
    }

    pub fn display_size(&self) -> (usize, usize) {
        (self.display_width, self.display_height)
    }

    pub fn firmware_fingerprint(&self) -> u64 {
        match self.boot_mode {
            BootMode::Firmware => self.bus.firmware_fingerprint(),
            BootMode::Hle => crate::bus::HLE_FIRMWARE_FINGERPRINT,
        }
    }

    /// Size of the payload written by [`Emulator::serialize`], in bytes. The
    /// layout is fixed, so the value is stable while the content is loaded and
    /// can be reported to the frontend once (libretro reads it before saving).
    pub fn state_size(&self) -> usize {
        match self.boot_mode {
            BootMode::Firmware => Self::STATE_SIZE,
            BootMode::Hle => Self::STATE_SIZE + ResidentServices::STATE_SIZE,
        }
    }

    const STATE_PREFIX_SIZE: usize = 8
        + 8
        + 4
        + 4
        + 8
        + DISPLAY_WIDTH * DISPLAY_HEIGHT * 4
        + InputState::STATE_SIZE
        + Score7::STATE_SIZE;
    pub const STATE_SIZE: usize = Self::STATE_PREFIX_SIZE + Bus::STATE_SIZE + 4 + 4;
    /// Fixed payload length used by version 1 firmware-boot states.
    pub const LEGACY_LLE_STATE_SIZE: usize = Self::STATE_PREFIX_SIZE + Bus::LEGACY_STATE_SIZE;
    /// Payload length used by the first HLE resident-state layout.
    pub const LEGACY_HLE_STATE_SIZE: usize = Self::STATE_SIZE + ResidentServices::LEGACY_STATE_SIZE;

    /// Serialize the complete machine state (CPU, memory, peripherals, video
    /// output). Transient output buffers such as the audio queue are rebuilt by
    /// the next frame and are therefore not stored.
    pub fn serialize(&self) -> Vec<u8> {
        let mut writer = crate::state::StateWriter::with_capacity(self.state_size());
        writer.u64(self.disc.as_ref().map_or(0, crate::DiscImage::fingerprint));
        writer.u64(self.firmware_fingerprint());
        writer.u32(self.display_width as u32);
        writer.u32(self.display_height as u32);
        writer.u64(self.frame_index);
        writer.u32_slots(&self.framebuffer, DISPLAY_WIDTH * DISPLAY_HEIGHT);
        self.input.save_state(&mut writer);
        self.cpu.save_state(&mut writer);
        self.bus.save_state(&mut writer);
        writer.u32(self.idle_pc);
        writer.u32(self.idle_steps);
        if self.boot_mode == BootMode::Hle {
            self.resident.save_state(&mut writer);
        }
        writer.into_bytes()
    }

    /// Restore a state produced by [`Emulator::serialize`]. The state is parsed
    /// into scratch copies first, so a rejected state leaves the running
    /// machine untouched.
    pub fn deserialize(&mut self, bytes: &[u8]) -> Result<(), EmulatorError> {
        let legacy =
            self.boot_mode == BootMode::Firmware && bytes.len() == Self::LEGACY_LLE_STATE_SIZE;
        let legacy_hle =
            self.boot_mode == BootMode::Hle && bytes.len() == Self::LEGACY_HLE_STATE_SIZE;
        if !legacy && !legacy_hle && bytes.len() != self.state_size() {
            return Err(EmulatorError::InvalidSaveState(
                if bytes.len() < self.state_size() {
                    "the state buffer is truncated"
                } else {
                    "the state buffer has unexpected trailing data"
                },
            ));
        }
        let mut reader = crate::state::StateReader::new(bytes);
        let disc = reader.u64()?;
        let firmware = reader.u64()?;
        if firmware != self.firmware_fingerprint() {
            return Err(EmulatorError::InvalidSaveState(
                "the state was written with different firmware",
            ));
        }
        if disc != self.disc.as_ref().map_or(0, crate::DiscImage::fingerprint) {
            return Err(EmulatorError::InvalidSaveState(
                "the state was written for different content",
            ));
        }
        let display_width = reader.u32()? as usize;
        let display_height = reader.u32()? as usize;
        if display_width == 0
            || display_height == 0
            || display_width > DISPLAY_WIDTH
            || display_height > DISPLAY_HEIGHT
            || !display_width.is_multiple_of(2)
        {
            return Err(EmulatorError::InvalidSaveState(
                "the stored frame geometry is not supported",
            ));
        }
        let frame_index = reader.u64()?;
        let mut framebuffer: Vec<u32> = reader.u32_slots(DISPLAY_WIDTH * DISPLAY_HEIGHT)?;
        framebuffer.truncate(display_width * display_height);
        let mut input = self.input;
        input.load_state(&mut reader)?;
        let mut cpu = self.cpu.clone();
        cpu.load_state(&mut reader)?;
        let mut bus = self.bus.clone();
        bus.load_state(&mut reader, legacy)?;
        let (idle_pc, idle_steps) = if legacy {
            (0, 0)
        } else {
            let pc = reader.u32()?;
            let steps = reader.u32()?;
            if steps >= IDLE_FAST_FORWARD_STEPS {
                return Err(EmulatorError::InvalidSaveState("invalid idle-loop counter"));
            }
            (pc, steps)
        };
        if self.boot_mode == BootMode::Hle {
            self.resident = ResidentServices::read_state(&mut reader, legacy_hle)?;
        }

        self.cpu = cpu;
        self.bus = bus;
        self.idle_pc = idle_pc;
        self.idle_steps = idle_steps;
        self.framebuffer = framebuffer;
        self.audio_samples.clear();
        self.uart_output.clear();
        self.input = input;
        self.frame_index = frame_index;
        self.display_width = display_width;
        self.display_height = display_height;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        hle_boot::GAME_ENTRY,
        iso9660::test_fixtures::synthetic_disc,
        resident_services::{
            bios_field, entry, BLOCKED_MAGIC, DELAY_TICKS, IRQ_RETURN_MAGIC,
            TIMER2_CONTINUATION_MAGIC,
        },
        BIOS_ROM_SIZE, INTERNAL_ROM_SIZE, SPU_INTERRUPT_SOURCE, TIMER_INTERRUPT_SOURCE,
    };

    const ASSET_PATH: u32 = 0x0020_0000;
    const ASSET_BUFFER: u32 = 0x0020_0100;
    const TIMER_HANDLER: u32 = GAME_ENTRY + 0x100;

    fn test_firmware() -> Firmware {
        let mut internal = vec![0; INTERNAL_ROM_SIZE];
        let mut bios = vec![0; BIOS_ROM_SIZE];
        internal[INTERNAL_ROM_SIZE - 1] = 1;
        bios[BIOS_ROM_SIZE - 1] = 1;
        Firmware::from_parts(&internal, &bios).unwrap()
    }

    fn pack32(instruction: u32) -> u32 {
        0x8000_8000 | (instruction & 0x7fff) | ((instruction & 0x3fff_8000) << 1)
    }

    fn test_hle() -> Emulator {
        let mut emulator = Emulator::new_hle();
        emulator.attach_disc(synthetic_disc(&[
            ("HYPER.EXE;1", &[0; 16]),
            ("ASSET.BIN;1", b"AB"),
        ]));
        emulator.boot_hle().unwrap();
        emulator
    }

    fn call_service(emulator: &mut Emulator, entry: u32, arguments: [u32; 3]) -> u32 {
        emulator.cpu.set_register(3, GAME_ENTRY).unwrap();
        for (index, value) in arguments.into_iter().enumerate() {
            emulator.cpu.set_register(4 + index, value).unwrap();
        }
        emulator.cpu.set_pc(entry);
        emulator.step().unwrap();
        emulator.cpu.register(4).unwrap()
    }

    fn open_asset(emulator: &mut Emulator) -> u32 {
        emulator.bus.load_dram(ASSET_PATH, b"ASSET.BIN\0").unwrap();
        call_service(emulator, entry::FILE_OPEN, [ASSET_PATH, 0, 0])
    }

    #[test]
    fn hle_reset_clears_resident_state() {
        let mut emulator = test_hle();
        assert_eq!(open_asset(&mut emulator), 1);
        call_service(&mut emulator, entry::CARD_READER_INIT, [0, 0, 0]);
        assert_eq!(emulator.cpu.pc(), BLOCKED_MAGIC);

        emulator.reset().unwrap();

        assert_eq!(emulator.cpu.pc(), GAME_ENTRY);
        assert_eq!(open_asset(&mut emulator), 1);
    }

    #[test]
    fn hle_save_state_restores_open_file_and_offset() {
        let mut emulator = test_hle();
        let handle = open_asset(&mut emulator);
        assert_eq!(handle, 1);
        let saved = emulator.serialize();
        assert_eq!(saved.len(), emulator.state_size());
        assert_eq!(
            call_service(&mut emulator, entry::FILE_READ, [handle, ASSET_BUFFER, 1]),
            1
        );
        assert_eq!(emulator.bus.read_u8(ASSET_BUFFER).unwrap(), b'A');

        emulator.deserialize(&saved).unwrap();
        assert_eq!(
            call_service(&mut emulator, entry::FILE_READ, [handle, ASSET_BUFFER, 1]),
            1
        );
        assert_eq!(emulator.bus.read_u8(ASSET_BUFFER).unwrap(), b'A');
        assert_eq!(
            call_service(&mut emulator, entry::FILE_CLOSE, [handle, 0, 0]),
            0
        );
        assert_eq!(
            call_service(&mut emulator, entry::FILE_CLOSE, [handle, 0, 0]),
            u32::MAX
        );

        let mut fresh = test_hle();
        fresh.deserialize(&saved).unwrap();
        assert_eq!(
            call_service(&mut fresh, entry::FILE_READ, [handle, ASSET_BUFFER, 1]),
            1
        );
        assert_eq!(fresh.bus.read_u8(ASSET_BUFFER).unwrap(), b'A');
    }

    #[test]
    fn hle_can_restore_legacy_state_without_an_active_interrupt() {
        let mut emulator = test_hle();
        let handle = open_asset(&mut emulator);
        let mut state = emulator.serialize();
        state[Emulator::STATE_SIZE..Emulator::STATE_SIZE + 4].copy_from_slice(&1_u32.to_le_bytes());
        state.truncate(Emulator::LEGACY_HLE_STATE_SIZE);

        let mut restored = test_hle();
        restored.deserialize(&state).unwrap();
        assert_eq!(
            call_service(&mut restored, entry::FILE_READ, [handle, ASSET_BUFFER, 1]),
            1
        );
        assert_eq!(restored.bus.read_u8(ASSET_BUFFER).unwrap(), b'A');
    }

    #[test]
    fn hle_delay_wakes_only_after_the_timer_callback_returns() {
        let mut emulator = test_hle();
        call_service(
            &mut emulator,
            entry::TIMER2_REGISTER,
            [TIMER_HANDLER, 0xffff, 0],
        );
        let ldi_r7_1 = (1 << 25) | (7 << 20) | (6 << 17) | (1 << 1);
        emulator
            .bus
            .write_u32(TIMER_HANDLER, pack32(ldi_r7_1))
            .unwrap();
        emulator
            .cpu
            .set_control_register(crate::cpu::CR_PSR, 0)
            .unwrap();
        call_service(&mut emulator, entry::CARD_READER_INIT, [0, 0, 0]);
        let ticks = emulator.bus.read_u32(DELAY_TICKS).unwrap();
        emulator.bus.write_u32(DELAY_TICKS, ticks + 9).unwrap();
        emulator.bus.write_u32(0x0816_0008, 0xffff).unwrap();
        emulator.bus.write_u32(0x0821_006c, 3).unwrap();
        emulator.bus.write_u32(0x0821_0074, 3).unwrap();
        emulator.bus.tick(1024).unwrap();
        emulator
            .cpu
            .set_control_register(crate::cpu::CR_PSR, 1)
            .unwrap();
        emulator.cpu.set_ce_registers([0x1234_abcd, 0x0bad_f00d]);

        emulator.step().unwrap();

        assert_eq!(emulator.cpu.pc(), TIMER_HANDLER);
        assert_eq!(emulator.irq_frame_pcs(), [BLOCKED_MAGIC]);
        assert_eq!(
            emulator.cpu.control_register(crate::cpu::CR_EPC),
            Some(BLOCKED_MAGIC)
        );
        assert_eq!(
            emulator.cpu.control_register(crate::cpu::CR_ECR).unwrap() & 0x1f,
            crate::CpuException::Interrupt as u32
        );
        let state = emulator.serialize();
        let mut restored = test_hle();
        restored.deserialize(&state).unwrap();
        restored.step().unwrap();
        assert_eq!(restored.cpu.register(7), Some(1));
        restored.cpu.set_ce_registers([0, u32::MAX]);
        restored.cpu.set_pc(TIMER2_CONTINUATION_MAGIC);
        restored.step().unwrap();
        assert_eq!(restored.cpu.pc(), GAME_ENTRY);
        assert!(restored.irq_frame_pcs().is_empty());
        assert_eq!(restored.cpu.control_register(crate::cpu::CR_PSR), Some(1));
        assert_eq!(restored.cpu.ce_registers(), [0x1234_abcd, 0x0bad_f00d]);
    }

    #[test]
    fn hle_unimplemented_trampoline_stops_with_its_address() {
        let mut emulator = test_hle();
        emulator.cpu.set_register(3, GAME_ENTRY).unwrap();
        emulator.cpu.set_pc(0x0800);
        assert_eq!(
            emulator.step(),
            Err(EmulatorError::Resident(
                ResidentError::UnhandledResidentEntry { pc: 0x0800 }
            ))
        );
    }

    #[test]
    fn hle_irq_return_resumes_at_the_interrupted_trampoline() {
        let mut emulator = test_hle();
        call_service(&mut emulator, entry::SPU_REGISTER, [TIMER_HANDLER, 0, 0]);
        emulator.bus.write_u32(bios_field::TICKS, 41).unwrap();
        emulator.cpu.set_register(3, GAME_ENTRY).unwrap();
        emulator.cpu.set_pc(entry::TICKS_GET);
        emulator
            .resident
            .deliver_irq(&mut emulator.cpu, &mut emulator.bus, SPU_INTERRUPT_SOURCE)
            .unwrap();
        emulator.resident.set_carry(1_u64 << SPU_INTERRUPT_SOURCE);
        emulator.cpu.set_pc(IRQ_RETURN_MAGIC);

        emulator.step().unwrap();
        assert_eq!(emulator.cpu.pc(), entry::TICKS_GET);
        emulator.step().unwrap();
        assert_eq!(emulator.cpu.register(4), Some(41));
        assert_eq!(emulator.cpu.pc(), GAME_ENTRY);
    }

    #[test]
    fn hle_timer2_service_routes_and_acknowledges_its_own_callback() {
        const CONTROL: u32 = 0x0816_2000;
        const OVERFLOW: u32 = 1 << 26;
        let mut emulator = test_hle();
        call_service(
            &mut emulator,
            entry::SPU_REGISTER,
            [GAME_ENTRY + 0x200, 0, 0],
        );
        assert_eq!(
            call_service(&mut emulator, 0x0a58, [TIMER_HANDLER, 0xfff8, 0]),
            TIMER_HANDLER
        );
        assert_eq!(emulator.bus.read_u32(CONTROL + 8).unwrap(), 0xfff8);
        assert_eq!(
            emulator.bus.read_u32(bios_field::TIMER2_HANDLER).unwrap(),
            TIMER_HANDLER
        );
        emulator.bus.write_u32(0x0821_0074, 3).unwrap();
        emulator.bus.tick(1024).unwrap();
        assert_ne!(emulator.bus.read_u32(CONTROL).unwrap() & OVERFLOW, 0);

        emulator
            .resident
            .deliver_irq(&mut emulator.cpu, &mut emulator.bus, TIMER_INTERRUPT_SOURCE)
            .unwrap();
        assert_eq!(emulator.cpu.pc(), TIMER_HANDLER);
        assert_eq!(emulator.cpu.register(3), Some(TIMER2_CONTINUATION_MAGIC));
        assert_ne!(emulator.bus.read_u32(CONTROL).unwrap() & OVERFLOW, 0);

        emulator.cpu.set_pc(TIMER2_CONTINUATION_MAGIC);
        emulator
            .resident
            .return_from_irq(&mut emulator.cpu, &mut emulator.bus)
            .unwrap();
        assert_eq!(emulator.cpu.pc(), GAME_ENTRY);
        assert_eq!(emulator.bus.read_u32(CONTROL).unwrap() & OVERFLOW, 0);
        call_service(&mut emulator, entry::TIMER2_REGISTER, [0, 0, 0]);
        assert_eq!(emulator.bus.read_u32(CONTROL).unwrap() >> 16, 0);
        assert_eq!(
            emulator.bus.read_u32(bios_field::TIMER2_HANDLER).unwrap(),
            0
        );
    }

    #[test]
    fn hle_default_vblank_flushes_pending_video_updates() {
        let mut emulator = test_hle();
        emulator.bus.write_u32(0x0801_0080, 1).unwrap();
        emulator
            .bus
            .tick(emulator.bus.cycles_until_frame_end())
            .unwrap();
        assert_ne!(emulator.bus.read_u32(0x0801_0084).unwrap() & 1, 0);
        emulator.bus.write_u32(0xa004_14d4, 0x1234_ffff).unwrap();
        emulator.bus.write_u32(0xa004_14d0, 1).unwrap();
        emulator.bus.write_u32(0xa004_14dc, 2).unwrap();
        emulator.bus.write_u32(0xa004_14e0, 1).unwrap();
        emulator.bus.write_u32(0xa004_14e4, 1).unwrap();
        emulator.bus.write_u32(0xa004_6eb0, 0x0011_0022).unwrap();
        emulator.bus.write_u32(0xa004_86b0, 0x0033_0044).unwrap();
        for index in 0..4 {
            emulator
                .bus
                .write_u32(0xa004_76b0 + index * 4, index + 1)
                .unwrap();
        }

        emulator
            .resident
            .deliver_irq(
                &mut emulator.cpu,
                &mut emulator.bus,
                crate::PPU_INTERRUPT_SOURCE,
            )
            .unwrap();

        assert_eq!(emulator.bus.read_u32(0x0801_0084).unwrap() & 1, 0);
        assert_eq!(emulator.bus.read_u32(0xa004_14d4).unwrap(), 0x1234_0000);
        assert_eq!(emulator.bus.read_u32(0x0801_0008).unwrap(), 2);
        assert_eq!(emulator.bus.read_u32(0x0801_1000).unwrap(), 0x0011_0022);
        assert_eq!(emulator.bus.read_u32(0x0801_1800).unwrap(), 0x0033_0044);
        for index in 0..4 {
            assert_eq!(
                emulator.bus.read_u32(0x0801_4000 + index * 4).unwrap(),
                index + 1
            );
        }
        assert_eq!(emulator.bus.read_u32(0xa004_14d0).unwrap(), 0);
        assert_eq!(emulator.bus.read_u32(0xa004_14e0).unwrap(), 0);
        assert_eq!(emulator.bus.read_u32(0xa004_14e4).unwrap(), 0);
    }

    #[test]
    fn hle_vblank_callback_keeps_game_sprite_configuration() {
        use crate::resident_services::VBLANK_CONTINUATION_MAGIC;

        let mut emulator = test_hle();
        call_service(&mut emulator, entry::VBLANK_REGISTER, [TIMER_HANDLER, 0, 0]);
        emulator.bus.write_u32(0x0801_0008, 7).unwrap();
        emulator.bus.write_u32(0xa004_14d4, 0x1234_ffff).unwrap();
        emulator.bus.write_u32(0xa004_14d0, 1).unwrap();
        emulator.bus.write_u32(0xa004_14dc, 2).unwrap();
        emulator
            .resident
            .deliver_irq(
                &mut emulator.cpu,
                &mut emulator.bus,
                crate::PPU_INTERRUPT_SOURCE,
            )
            .unwrap();
        assert_eq!(emulator.cpu.pc(), TIMER_HANDLER);
        emulator.cpu.set_pc(VBLANK_CONTINUATION_MAGIC);

        emulator.step().unwrap();
        assert_eq!(emulator.bus.read_u32(0x0801_0008).unwrap(), 7);
        assert_eq!(emulator.bus.read_u32(0xa004_14d4).unwrap(), 0x1235_0000);
        assert_eq!(emulator.bus.read_u32(0xa004_14d0).unwrap(), 1);
    }

    #[test]
    fn hle_card_block_services_read_back_written_bytes() {
        let mut emulator = test_hle();
        emulator.insert_card(CardImage::from_bytes(&[0; crate::CARD_SIZE]).unwrap());
        emulator.bus.load_dram(ASSET_BUFFER, &[0xa5, 0x5a]).unwrap();
        assert_eq!(
            call_service(&mut emulator, 0x0854, [ASSET_BUFFER, 10, 2]),
            1
        );
        let buffer = call_service(&mut emulator, 0x0848, [10, 2, 0]);
        assert_eq!(emulator.bus.read_u8(buffer).unwrap(), 0xa5);
        assert_eq!(emulator.bus.read_u8(buffer + 1).unwrap(), 0x5a);

        let ejected = emulator.eject_card().unwrap();
        assert!(ejected.is_dirty());
        let mut reloaded = test_hle();
        reloaded.insert_card(CardImage::from_bytes(ejected.bytes()).unwrap());
        let buffer = call_service(&mut reloaded, 0x0848, [10, 2, 0]);
        assert_eq!(reloaded.bus.read_u16(buffer).unwrap(), 0x5aa5);
        assert!(!reloaded.eject_card().unwrap().is_dirty());
    }

    #[test]
    fn hle_file_seek_updates_offset_and_preserves_it_on_failure() {
        let mut emulator = test_hle();
        let handle = open_asset(&mut emulator);
        assert_eq!(call_service(&mut emulator, 0x08b4, [handle, 1, 2]), 1);
        assert_eq!(
            call_service(&mut emulator, 0x08b4, [handle, 0, 1]),
            u32::MAX
        );
        assert_eq!(
            call_service(&mut emulator, 0x08b4, [handle, 3, 0]),
            u32::MAX
        );
        assert_eq!(
            call_service(&mut emulator, 0x08b4, [handle, 3, 2]),
            u32::MAX
        );
        let read = call_service(&mut emulator, 0x08a8, [handle, ASSET_BUFFER, 1]);
        assert_eq!(read, 1);
        assert_eq!(emulator.bus.read_u8(ASSET_BUFFER).unwrap(), b'B');
        assert_eq!(call_service(&mut emulator, 0x08b4, [handle, 0, 0]), 0);
        assert_eq!(emulator.bus.read_u32(0xa004_2bfc).unwrap(), 0);
        assert_eq!(call_service(&mut emulator, 0x08b4, [0, 0, 0]), u32::MAX);
    }

    #[test]
    fn hle_card_interrupt_pause_preserves_timer_selection_across_save_state() {
        let mut emulator = test_hle();
        emulator.bus.write_u32(0x0816_0000, 0x8800_0000).unwrap();
        emulator.bus.write_u32(0x0816_1000, 0x8000_0000).unwrap();
        emulator.bus.write_u32(0x0816_5000, 0x8800_0000).unwrap();
        emulator.bus.write_u32(0x0801_0080, 1).unwrap();
        call_service(&mut emulator, 0x0860, [0; 3]);

        for index in 0..6 {
            assert_eq!(
                emulator.bus.read_u32(0x0816_0000 + index * 0x1000).unwrap() >> 27,
                0
            );
        }
        assert_eq!(emulator.bus.read_u32(0x0801_0080).unwrap(), 0);

        let state = emulator.serialize();
        let mut restored = test_hle();
        restored.deserialize(&state).unwrap();
        call_service(&mut restored, 0x086c, [0; 3]);
        let timer_control = |address| restored.bus.read_u32(address).unwrap() & 0x8800_0000;
        assert_eq!(timer_control(0x0816_0000), 0x8800_0000);
        assert_eq!(timer_control(0x0816_1000), 0);
        assert_eq!(timer_control(0x0816_5000), 0x8800_0000);
        assert_eq!(restored.bus.read_u32(0x0801_0080).unwrap(), 1);
    }

    #[test]
    fn hle_pad_services_report_live_buttons_and_axes_in_port_order() {
        let mut emulator = test_hle();
        let mut input = InputState::default();
        input.controllers[0].set_button(crate::ControllerButton::Start, true);
        input.controllers[0].analog_x = 0x55;
        input.controllers[1].set_button(crate::ControllerButton::Green, true);
        input.controllers[1].analog_y = 0xf2;
        emulator.set_input(input);

        assert_eq!(call_service(&mut emulator, 0x0914, [0; 3]), 1);
        let reports = call_service(&mut emulator, 0x08fc, [0; 3]);
        assert_eq!(reports, 0xa004_903c);
        assert_eq!(emulator.bus.read_u32(reports).unwrap(), 0x0000_0002);
        assert_eq!(emulator.bus.read_u32(reports + 4).unwrap(), 0x557f);
        assert_eq!(emulator.bus.read_u32(reports + 8).unwrap(), 0x0100_8000);
        assert_eq!(emulator.bus.read_u32(reports + 12).unwrap(), 0x7ff2);

        call_service(&mut emulator, 0x08f0, [1, 2, 0]);
        call_service(&mut emulator, 0x08fc, [0; 3]);
        assert_eq!(emulator.bus.read_u32(reports).unwrap(), 0x0100_8000);
        emulator.set_input(InputState::default());
        call_service(&mut emulator, 0x0908, [0; 3]);
        call_service(&mut emulator, 0x08fc, [0; 3]);
        assert_eq!(emulator.bus.read_u32(reports).unwrap(), 0);
        assert_eq!(emulator.bus.read_u32(reports + 8).unwrap(), 0x0100_0000);
    }

    #[test]
    fn frame_advance_counts_time_skipped_by_idle_fast_forward() {
        let mut emulator = test_hle();
        emulator
            .cpu
            .set_control_register(crate::cpu::CR_PSR, 0)
            .unwrap();
        call_service(&mut emulator, entry::CARD_READER_INIT, [0, 0, 0]);
        let remaining = emulator.bus.cycles_until_frame_end();
        let before = emulator.bus.frame_sequence();

        emulator.run_frame().unwrap();

        assert_eq!(emulator.bus.frame_sequence(), before + 1);
        assert!(emulator.bus.cycles_until_frame_end() >= remaining);
        assert_eq!(emulator.cpu.pc(), BLOCKED_MAGIC);
    }

    #[test]
    fn reset_restores_frontend_visible_state() {
        let mut emulator = Emulator::new(test_firmware());
        emulator.set_input(InputState {
            controllers: [
                crate::ControllerState {
                    buttons: 1,
                    analog_x: 10,
                    analog_y: 20,
                },
                crate::ControllerState::default(),
            ],
        });
        emulator.reset().unwrap();

        assert_eq!(emulator.frame_index(), 0);
        assert_eq!(emulator.framebuffer().len(), 320 * 240);
        assert!(emulator.framebuffer().iter().all(|pixel| *pixel == 0));
        assert!(emulator.audio_samples().is_empty());
    }

    #[test]
    fn serialized_state_has_the_reported_size() {
        let emulator = Emulator::new(test_firmware());
        let state = emulator.serialize();

        assert_eq!(state.len(), emulator.state_size());
    }

    #[test]
    fn save_state_round_trips_the_machine() {
        let mut emulator = Emulator::new(test_firmware());
        emulator.run_instructions(4).unwrap();
        let saved = emulator.serialize();

        emulator.run_instructions(4).unwrap();
        assert_ne!(emulator.serialize(), saved);

        emulator.deserialize(&saved).unwrap();
        assert_eq!(emulator.serialize(), saved);
    }

    #[test]
    fn state_from_other_firmware_is_rejected() {
        let mut emulator = Emulator::new(test_firmware());
        let mut saved = emulator.serialize();
        saved[8] ^= 0xff;

        assert_eq!(
            emulator.deserialize(&saved),
            Err(EmulatorError::InvalidSaveState(
                "the state was written with different firmware"
            ))
        );
    }

    #[test]
    fn truncated_state_is_rejected() {
        let mut emulator = Emulator::new(test_firmware());
        let saved = emulator.serialize();

        assert_eq!(
            emulator.deserialize(&saved[..saved.len() - 1]),
            Err(EmulatorError::InvalidSaveState(
                "the state buffer is truncated"
            ))
        );
    }

    #[test]
    fn frontend_audio_uses_a_fixed_time_base_during_interlaced_video() {
        let mut emulator = Emulator::new(test_firmware());
        emulator.bus.write_u32(0x0820_0000, 1).unwrap();

        emulator.run_frontend_frame().unwrap();
        assert_eq!(emulator.audio_samples().len(), 735 * 2);
        assert_eq!(emulator.frame_index(), 0);

        for _ in 0..4 {
            emulator.run_frontend_frame().unwrap();
            assert_eq!(emulator.audio_samples().len(), 735 * 2);
        }
        assert!(emulator.frame_index() > 0);
    }

    #[test]
    fn run_frame_advances_video_timing() {
        let mut emulator = Emulator::new(test_firmware());
        emulator.run_frame().unwrap();

        assert_eq!(emulator.frame_index(), 1);
        assert_eq!(emulator.display_size(), (320, 240));
        assert_eq!(emulator.framebuffer().len(), 320 * 240);
    }

    #[test]
    fn runs_a_deterministic_instruction_budget() {
        let ldi_r4_7 = (1 << 25) | (4 << 20) | (6 << 17) | (7 << 1);
        let addi_r4_1 = (1 << 25) | (4 << 20) | (1 << 1);
        let mut internal = vec![0; INTERNAL_ROM_SIZE];
        let mut bios = vec![0; BIOS_ROM_SIZE];
        internal[INTERNAL_ROM_SIZE - 1] = 1;
        bios[0..4].copy_from_slice(&pack32(ldi_r4_7).to_le_bytes());
        bios[4..8].copy_from_slice(&pack32(addi_r4_1).to_le_bytes());
        let firmware = Firmware::from_parts(&internal, &bios).unwrap();
        let mut emulator = Emulator::new(firmware);

        let report = emulator.run_instructions(2).unwrap();

        assert_eq!(report.instructions, 2);
        assert_eq!(report.start_pc, 0x9f00_0000);
        assert_eq!(report.end_pc, 0x9f00_0008);
        assert_eq!(report.cycles, 12);
        assert_eq!(report.exceptions, 0);
        assert_eq!(emulator.cpu().register(4), Some(8));
    }
}
