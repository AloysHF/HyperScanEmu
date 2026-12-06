use crate::{CPU_CLOCK_HZ, PERIPHERAL_CLOCK_HZ};

pub(crate) const PPU_BASE: u32 = 0x0801_0000;
pub(crate) const PPU_END: u32 = 0x0801_ffff;
pub(crate) const TVE_CONTROL: u32 = 0x0803_0000;
pub(crate) const TVE_FADE: u32 = 0x0803_000c;
pub(crate) const TV_BUFFER_START: u32 = 0x0807_0000;
pub(crate) const MIU_STATUS: u32 = 0x0807_006c;
pub(crate) const TV_BUFFER_CONTROL: u32 = 0x0809_0020;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectFrameState {
    pub width: usize,
    pub height: usize,
    pub interlaced: bool,
    pub enabled: bool,
    pub start_address: u32,
    pub fade: u8,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PpuLayerState {
    pub position_x: u32,
    pub position_y: u32,
    pub attribute: u32,
    pub control: u32,
    pub number_pointer: u32,
    pub blend: u8,
    pub buffer_start: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PpuRenderState {
    pub enabled: bool,
    pub sprite_enabled: bool,
    pub sprite_max: usize,
    pub sprite_buffer_start: u32,
    pub blend_subtract: bool,
    pub transparent_rgb: u32,
    pub layers: [PpuLayerState; 3],
    pub character_palette: Vec<u16>,
    pub sprite_palette: Vec<u16>,
    pub sprites: Vec<u32>,
}

#[derive(Debug, Clone)]
pub(crate) struct VideoController {
    ppu_registers: [u32; 64],
    ppu_memory: Box<[u8]>,
    irq_control: u32,
    irq_status: u32,
    tve_control: u32,
    tve_registers: [u32; 21],
    fade: u8,
    buffer_start: [u32; 3],
    buffer_control: u8,
    frame_cycle: u64,
    frame_cycles: u64,
    vblank_start_cycle: u64,
}

impl Default for VideoController {
    fn default() -> Self {
        let mut video = Self {
            ppu_registers: [0; 64],
            ppu_memory: vec![0; 0x5_000].into_boxed_slice(),
            irq_control: 0,
            irq_status: 0,
            tve_control: 0,
            tve_registers: [0; 21],
            fade: 0,
            buffer_start: [0; 3],
            buffer_control: 3,
            frame_cycle: 0,
            frame_cycles: 0,
            vblank_start_cycle: 0,
        };
        video.update_timing();
        video
    }
}

impl VideoController {
    pub(crate) fn read(&self, address: u32) -> Option<u32> {
        match address {
            PPU_BASE..=PPU_END => self.read_ppu(address - PPU_BASE),
            TVE_CONTROL => Some(self.tve_control),
            TVE_FADE => Some(u32::from(self.fade)),
            TV_BUFFER_START..=0x0807_000b => {
                Some(self.buffer_start[((address - TV_BUFFER_START) / 4) as usize])
            }
            MIU_STATUS => Some(1),
            TV_BUFFER_CONTROL => Some(u32::from(self.buffer_control)),
            0x0803_0000..=0x0803_0050 if address & 3 == 0 => {
                Some(self.tve_registers[((address - TVE_CONTROL) / 4) as usize])
            }
            _ => None,
        }
    }

    pub(crate) fn write(&mut self, address: u32, value: u32) -> Option<()> {
        match address {
            PPU_BASE..=PPU_END => return self.write_ppu(address - PPU_BASE, value),
            TVE_CONTROL => {
                self.tve_control = value;
                self.update_timing();
            }
            TVE_FADE => self.fade = value as u8,
            TV_BUFFER_START..=0x0807_000b => {
                self.buffer_start[((address - TV_BUFFER_START) / 4) as usize] = value;
            }
            TV_BUFFER_CONTROL => self.buffer_control = (value & 3) as u8,
            0x0803_0000..=0x0803_0050 if address & 3 == 0 => {
                self.tve_registers[((address - TVE_CONTROL) / 4) as usize] = value;
            }
            _ => return None,
        }
        Some(())
    }

    pub(crate) fn tick(&mut self, mut cycles: u64) -> bool {
        let mut raised = false;
        while cycles > 0 {
            let consumed = cycles.min(self.cycles_until_frame_end());
            let next = self.frame_cycle.saturating_add(consumed);
            if self.frame_cycle < self.vblank_start_cycle && next >= self.vblank_start_cycle {
                self.irq_status |= 1;
                raised |= self.irq_control & 1 != 0;
            }
            self.frame_cycle = next;
            cycles -= consumed;
            if self.frame_cycle >= self.frame_cycles {
                self.irq_status |= 2;
                raised |= self.irq_control & 2 != 0;
                self.frame_cycle = 0;
            }
        }
        raised
    }

    pub(crate) fn interrupt_pending(&self) -> bool {
        self.irq_status & self.irq_control & 7 != 0
    }

    pub(crate) fn cycles_until_frame_end(&self) -> u64 {
        self.frame_cycles.saturating_sub(self.frame_cycle).max(1)
    }

    /// Cycles until the next vblank-start crossing and the next frame-end
    /// crossing, for the event scheduler's registrations.
    pub(crate) fn event_boundaries(&self) -> (u64, u64) {
        let blank = self.vblank_start_cycle;
        let cycle = self.frame_cycle;
        let to_end = self.cycles_until_frame_end();
        let to_blank = if cycle < blank && blank - cycle < to_end {
            blank - cycle
        } else {
            to_end + blank
        };
        (to_blank, to_end)
    }

    pub(crate) fn direct_frame_state(&self) -> DirectFrameState {
        let (width, height) = self.dimensions();
        DirectFrameState {
            width,
            height,
            interlaced: self.tve_control & 1 != 0,
            enabled: self.buffer_control < 3,
            start_address: self
                .buffer_start
                .get(usize::from(self.buffer_control))
                .copied()
                .unwrap_or(0),
            fade: self.fade,
        }
    }

    pub(crate) const STATE_SIZE: usize = 64 * 4 + 0x5_000 + 4 + 4 + 4 + 21 * 4 + 1 + 3 * 4 + 1 + 8;

    pub(crate) fn save_state(&self, writer: &mut crate::state::StateWriter) {
        writer.u32_slots(&self.ppu_registers, 64);
        writer.byte_slot(&self.ppu_memory, 0x5_000);
        writer.u32(self.irq_control);
        writer.u32(self.irq_status);
        writer.u32(self.tve_control);
        writer.u32_slots(&self.tve_registers, 21);
        writer.u8(self.fade);
        writer.u32_slots(&self.buffer_start, 3);
        writer.u8(self.buffer_control);
        writer.u64(self.frame_cycle);
    }

    pub(crate) fn load_state(
        &mut self,
        reader: &mut crate::state::StateReader,
    ) -> Result<(), crate::EmulatorError> {
        for (value, stored) in self.ppu_registers.iter_mut().zip(reader.u32_slots(64)?) {
            *value = stored;
        }
        self.ppu_memory.copy_from_slice(reader.byte_slot(0x5_000)?);
        self.irq_control = reader.u32()?;
        self.irq_status = reader.u32()?;
        self.tve_control = reader.u32()?;
        for (value, stored) in self.tve_registers.iter_mut().zip(reader.u32_slots(21)?) {
            *value = stored;
        }
        self.fade = reader.u8()?;
        for (value, stored) in self.buffer_start.iter_mut().zip(reader.u32_slots(3)?) {
            *value = stored;
        }
        self.buffer_control = reader.u8()?;
        self.frame_cycle = reader.u64()?;
        self.update_timing();
        Ok(())
    }

    pub(crate) fn ppu_render_state(&self) -> PpuRenderState {
        let layer = |index: usize| {
            let base = [0x20, 0x3c, 0x58][index];
            let buffer = [0xa0, 0xac, 0xb8][index];
            PpuLayerState {
                position_x: self.ppu_registers[base / 4],
                position_y: self.ppu_registers[(base + 4) / 4],
                attribute: self.ppu_registers[(base + 8) / 4],
                control: self.ppu_registers[(base + 12) / 4],
                number_pointer: self.ppu_registers[(base + 16) / 4],
                blend: self.ppu_registers[(base + 24) / 4] as u8,
                buffer_start: self.ppu_registers[buffer / 4],
            }
        };
        PpuRenderState {
            enabled: self.ppu_registers[0] & 0x1000 != 0,
            sprite_enabled: self.ppu_registers[1] & 1 != 0,
            sprite_max: (self.ppu_registers[2] & 0x1ff) as usize,
            sprite_buffer_start: self.ppu_registers[0xd0 / 4],
            blend_subtract: self.ppu_registers[0x0c / 4] & 1 != 0,
            transparent_rgb: self.ppu_registers[0x10 / 4],
            layers: [layer(0), layer(1), layer(2)],
            character_palette: self.ppu_words(0x1000, 0x800),
            sprite_palette: self.ppu_words(0x1800, 0x800),
            sprites: self.ppu_dwords(0x4000, 0x1000),
        }
    }

    fn ppu_words(&self, start: usize, length: usize) -> Vec<u16> {
        self.ppu_memory[start..start + length]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
            .collect()
    }

    fn ppu_dwords(&self, start: usize, length: usize) -> Vec<u32> {
        self.ppu_memory[start..start + length]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| u32::from_le_bytes(*bytes))
            .collect()
    }

    fn dimensions(&self) -> (usize, usize) {
        match self.tve_control & 0x0c {
            0 => (320, 240),
            4 => (640, 480),
            8 => (640, 240),
            _ => (640, 480),
        }
    }

    fn timing(&self) -> (u64, u64) {
        if self.tve_control & 2 != 0 {
            (864, 625)
        } else {
            (858, 525)
        }
    }

    // Derive the event boundaries from register writes instead of recalculating
    // the same mode and layer cost on every CPU step.
    fn update_timing(&mut self) {
        let (horizontal, vertical) = self.timing();
        let fields = if self.tve_control & 1 != 0 { 2 } else { 1 };
        let line_cycles = horizontal * (CPU_CLOCK_HZ / PERIPHERAL_CLOCK_HZ);
        let base = line_cycles * vertical * fields;
        self.frame_cycles = base + self.composition_overhead(base);
        self.vblank_start_cycle = line_cycles * self.dimensions().1 as u64;
    }

    /// First-order composition time model: the PPU stretches the frame
    /// period while it is compositing, so the frame-end IRQ interval grows
    /// with the active scene complexity. Flick measured up to 2x on the
    /// heaviest scenes; the load here counts enabled layers plus the sprite
    /// budget, capped at doubling.
    fn composition_overhead(&self, base: u64) -> u64 {
        // Layer controls sit at register offsets 0x2c, 0x48, 0x64 with the
        // enable in bit 3, matching the renderer's gating; the sprite budget
        // lives in register 2 with its enable in register 1 bit 0.
        const LOAD_SCALE: u64 = 5 * 512;
        let layers = [0x2c / 4, 0x48 / 4, 0x64 / 4]
            .into_iter()
            .filter(|&slot| self.ppu_registers[slot] & 8 != 0)
            .count() as u64;
        let sprite_load = if self.ppu_registers[1] & 1 != 0 {
            (u64::from(self.ppu_registers[2] & 0x1ff) * 5).min(2 * 512)
        } else {
            0
        };
        base * (layers * 512 + sprite_load) / LOAD_SCALE
    }

    fn read_ppu(&self, offset: u32) -> Option<u32> {
        match offset {
            0x84 => Some(self.irq_status),
            0x94 => {
                let (horizontal, _) = self.timing();
                let line_cycles = horizontal * (CPU_CLOCK_HZ / PERIPHERAL_CLOCK_HZ);
                let line = self.frame_cycle / line_cycles;
                Some(self.ppu_registers[0x90 / 4] + line as u32)
            }
            0x00..=0xff if offset.is_multiple_of(4) => {
                Some(self.ppu_registers[(offset / 4) as usize])
            }
            _ if ppu_memory_offset(offset).is_some() => {
                let index = ppu_memory_offset(offset).unwrap();
                Some(u32::from_le_bytes(
                    self.ppu_memory[index..index + 4].try_into().unwrap(),
                ))
            }
            _ => None,
        }
    }

    fn write_ppu(&mut self, offset: u32, value: u32) -> Option<()> {
        match offset {
            0x80 => {
                self.irq_control = value;
                self.irq_status &= value;
                self.ppu_registers[0x80 / 4] = value;
            }
            0x84 => self.irq_status &= !value,
            0x00..=0xff if offset.is_multiple_of(4) => {
                self.ppu_registers[(offset / 4) as usize] = value;
                if matches!(offset, 0x04 | 0x08 | 0x2c | 0x48 | 0x64) {
                    self.update_timing();
                }
            }
            _ if ppu_memory_offset(offset).is_some() => {
                let index = ppu_memory_offset(offset).unwrap();
                self.ppu_memory[index..index + 4].copy_from_slice(&value.to_le_bytes());
            }
            _ => return None,
        }
        Some(())
    }
}

fn ppu_memory_offset(offset: u32) -> Option<usize> {
    let valid = matches!(
        offset,
        0x1000..=0x17ff
            | 0x1800..=0x1fff
            | 0x2000..=0x27ff
            | 0x3000..=0x37ff
            | 0x4000..=0x4fff
    );
    if valid && offset.is_multiple_of(4) {
        Some(offset as usize)
    } else {
        None
    }
}

pub(crate) fn rgb565_to_xrgb8888(value: u16, fade: u8) -> u32 {
    let red = u32::from((value >> 11) & 0x1f) * 255 / 31;
    let green = u32::from((value >> 5) & 0x3f) * 255 / 63;
    let blue = u32::from(value & 0x1f) * 255 / 31;
    let scale = u32::from(255 - fade);
    0xff00_0000 | ((red * scale / 255) << 16) | ((green * scale / 255) << 8) | (blue * scale / 255)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composition_load_stretches_the_frame_period_and_caps_at_doubling() {
        let mut video = VideoController::default();
        video.write(TVE_CONTROL, 4).unwrap();
        let idle = video.frame_cycles;
        assert_eq!(idle, 858 * 525 * 4, "no active layers means no stretch");

        // One enabled layer control (bit 3) stretches the frame period.
        video.write(0x0801_002c, 8).unwrap();
        let one_layer = video.frame_cycles;
        assert_eq!(one_layer, idle + idle * 20 / 100);

        // Every layer plus an enabled full sprite budget caps the stretch
        // at 2x (register 1 bit 0 enables sprites, register 2 is the count).
        video.write(0x0801_0048, 8).unwrap();
        video.write(0x0801_0064, 8).unwrap();
        video.write(0x0801_0008, 0x7fff).unwrap();
        video.write(0x0801_0004, 1).unwrap();
        assert_eq!(video.frame_cycles, idle * 2);
    }

    #[test]
    fn video_modes_select_expected_geometry_and_timing() {
        let mut video = VideoController::default();
        assert_eq!(
            (
                video.direct_frame_state().width,
                video.direct_frame_state().height
            ),
            (320, 240)
        );
        video.write(TVE_CONTROL, 4).unwrap();
        assert_eq!(
            (
                video.direct_frame_state().width,
                video.direct_frame_state().height
            ),
            (640, 480)
        );
        assert_eq!(video.frame_cycles, 858 * 525 * 4);
        video.write(TVE_CONTROL, 0x0b).unwrap();
        assert_eq!(
            (
                video.direct_frame_state().width,
                video.direct_frame_state().height
            ),
            (640, 240)
        );
        assert_eq!(video.frame_cycles, 864 * 625 * 2 * 4);
    }

    #[test]
    fn restored_video_rebuilds_timing_from_its_registers() {
        let mut video = VideoController::default();
        video.write(TVE_CONTROL, 7).unwrap();
        video.write(PPU_BASE + 0x2c, 8).unwrap();
        video.tick(1234);

        let mut writer = crate::state::StateWriter::with_capacity(VideoController::STATE_SIZE);
        video.save_state(&mut writer);
        let state = writer.into_bytes();
        let mut restored = VideoController::default();
        restored
            .load_state(&mut crate::state::StateReader::new(&state))
            .unwrap();

        let (blank, frame_end) = restored.event_boundaries();
        assert_eq!(blank, 864 * 480 * 4 - 1234);
        let base = 864 * 625 * 2 * 4;
        assert_eq!(frame_end, base + base / 5 - 1234);
    }

    #[test]
    fn shrinking_the_frame_period_ends_an_overdue_frame() {
        let mut video = VideoController::default();
        let short_period = video.cycles_until_frame_end();
        video.write(TVE_CONTROL, 1).unwrap();
        video.write(PPU_BASE + 0x80, 2).unwrap();
        assert!(!video.tick(short_period + 1));
        video.write(TVE_CONTROL, 0).unwrap();

        assert_eq!(video.event_boundaries().1, 1);
        assert!(video.tick(1));
        assert_eq!(video.cycles_until_frame_end(), short_period);
    }

    #[test]
    fn vblank_status_and_acknowledge_are_cycle_driven() {
        let mut video = VideoController::default();
        video.write(PPU_BASE + 0x80, 3).unwrap();
        let blank_start = video.vblank_start_cycle;
        assert!(!video.tick(blank_start - 1));
        assert!(video.tick(1));
        assert_eq!(video.read(PPU_BASE + 0x84).unwrap(), 1);
        video.write(PPU_BASE + 0x84, 1).unwrap();
        assert!(!video.interrupt_pending());
        assert!(video.tick(video.cycles_until_frame_end()));
        assert_eq!(video.read(PPU_BASE + 0x84).unwrap(), 2);
    }

    #[test]
    fn rgb565_conversion_applies_fade() {
        assert_eq!(rgb565_to_xrgb8888(0xf800, 0), 0xffff_0000);
        assert_eq!(rgb565_to_xrgb8888(0x07e0, 255), 0xff00_0000);
    }
}
