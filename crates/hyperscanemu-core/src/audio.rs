use std::collections::VecDeque;

use crate::CPU_CLOCK_HZ;

/// SPU hardware voice channels: 4-bit IMA ADPCM, ADPCM36 or 8/16-bit PCM
/// with end codes, mixed against the DAC FIFO at the 44100 Hz output rate.
pub(crate) const SPU_CHANNEL_COUNT: usize = 24;
pub(crate) const SPU_OUTPUT_RATE_HZ: u64 = 44_100;

/// Register offsets from the SPU base (0x0805_0000) that the voice engine
/// decodes. Attribute SRAM (24 channels x 0x40) and phase SRAM (24 x 0x40)
/// are also decoded; everything else keeps the raw register store.
pub(crate) mod spu_voice_reg {
    pub const MAIN_VOL: u32 = 0x1004;
    pub const CH_ENABLE: u32 = 0x1000;
    pub const CH_ENABLE_HI: u32 = 0x1400;
    pub const CH_STOP: u32 = 0x102c;
    pub const CH_STATUS: u32 = 0x103c;
    pub const CH_STOP_HI: u32 = 0x142c;
    pub const CH_STATUS_HI: u32 = 0x143c;
    pub const ATTR_START: u32 = 0x0000;
    pub const ATTR_END: u32 = 0x0600;
    pub const PHASE_START: u32 = 0x0800;
    pub const PHASE_END: u32 = 0x0e00;
}

const IMA_INDEX_SHIFT: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// MAME's IMA ADPCM difference table: rows hold IMA steps -8..80, so a
/// stored step index s reads the row for the IMA step s - 8 (Flick stores
/// the row index in the state and clamps it to 0..=88).
fn ima_diff_lookup() -> &'static [i32; 89 * 16] {
    static TABLE: std::sync::OnceLock<[i32; 89 * 16]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0_i32; 89 * 16];
        for step in -8_i32..=80 {
            let mut stepval = (16.0 * (11.0_f64 / 10.0).powi(step)).floor() as i32;
            stepval = stepval.min(32_767);
            if step == -5 || step == -4 {
                stepval += 1;
            }
            for nibble in 0..16_u32 {
                // Sign in bit 3; magnitude bits 0-2 weight the step value.
                let sign = if nibble < 8 { 1 } else { -1 };
                let b1 = (nibble & 1) as i32;
                let b2 = ((nibble >> 1) & 1) as i32;
                let b3 = ((nibble >> 2) & 1) as i32;
                table[((step + 8) * 16 + nibble as i32) as usize] =
                    sign * (stepval * b1 + stepval / 2 * b2 + stepval / 4 * b3 + stepval / 8);
            }
        }
        table
    })
}

fn ima_clock(signal: &mut i32, step: &mut i32, nibble: u8) -> i16 {
    let index = (*step * 16 + i32::from(nibble & 15)) as usize;
    *signal += ima_diff_lookup()[index];
    *signal = (*signal).clamp(-32_768, 32_767);
    *step += IMA_INDEX_SHIFT[usize::from(nibble & 7)];
    *step = (*step).clamp(0, 88);
    *signal as i16
}

/// One hardware voice: attribute registers plus live decode state.
#[derive(Debug, Clone)]
pub(crate) struct SpuVoice {
    pub(crate) waddr: u32,
    pub(crate) loop_addr: u32,
    /// bit 15: ADPCM, bit 14: 16-bit PCM, otherwise 8-bit PCM.
    pub(crate) mode: u16,
    pub(crate) ch_volume: u8,
    pub(crate) pan: u8,
    pub(crate) edd: u8,
    pub(crate) wdd: u16,
    /// bit 15 selects the ADPCM36 codec for ADPCM channels.
    pub(crate) adpcm_sel: u16,
    pub(crate) phase: u32,
    pub(crate) phase_acc: u32,
    /// Phase increment per 44100 Hz output sample in 16.16 fixed point.
    step_q16: u64,
    pub(crate) active: bool,
    cur_waddr: u32,
    cur_word: u16,
    needs_word: bool,
    sample_shift: u32,
    last_sample: i16,
    started_waddr: u32,
    ima_signal: i32,
    ima_step: i32,
    a36_header: u16,
    a36_remaining: u16,
    a36_prev: i16,
    sample_count: u32,
}

impl Default for SpuVoice {
    fn default() -> Self {
        Self {
            waddr: 0,
            loop_addr: 0,
            mode: 0,
            ch_volume: 0,
            pan: 0x40,
            edd: 0x7f,
            wdd: 0x8000,
            adpcm_sel: 0,
            phase: 0,
            phase_acc: 0,
            step_q16: 0,
            active: false,
            cur_waddr: 0,
            cur_word: 0,
            needs_word: false,
            sample_shift: 0,
            last_sample: 0,
            started_waddr: 0xffff_ffff,
            ima_signal: 0,
            ima_step: 0,
            a36_header: 0,
            a36_remaining: 0,
            a36_prev: 0,
            sample_count: 0,
        }
    }
}

impl SpuVoice {
    fn set_phase(&mut self, phase: u32) {
        self.phase = phase & 0x7_ffff;
        // sample rate = Phase * 281250 / 2^19 against the 54 MHz DAC clock,
        // expressed as a 16.16 increment per 44100 Hz output sample.
        self.step_q16 = (u64::from(self.phase) * 281_250 * 65_536) / (524_288 * 44_100);
    }
}

/// The 24 hardware voices with their shared enable/stop/status registers.
#[derive(Debug, Clone)]
pub(crate) struct SpuVoices {
    voices: [SpuVoice; SPU_CHANNEL_COUNT],
    ch_enable: u32,
    ch_stop: u32,
    main_vol: u32,
    main_vol_written: bool,
    irq_pending: bool,
}

impl Default for SpuVoices {
    fn default() -> Self {
        Self {
            voices: std::array::from_fn(|_| SpuVoice::default()),
            ch_enable: 0,
            ch_stop: 0,
            main_vol: 0,
            main_vol_written: false,
            irq_pending: false,
        }
    }
}

impl SpuVoices {
    pub(crate) fn read(&self, offset: u32) -> Option<u32> {
        match offset {
            spu_voice_reg::CH_ENABLE => Some(self.ch_enable & 0xffff),
            spu_voice_reg::CH_ENABLE_HI => Some((self.ch_enable >> 16) & 0xffff),
            spu_voice_reg::CH_STOP => Some(self.ch_stop & 0xffff),
            spu_voice_reg::CH_STOP_HI => Some((self.ch_stop >> 16) & 0xffff),
            spu_voice_reg::CH_STATUS | spu_voice_reg::CH_STATUS_HI => {
                let mut busy = 0_u32;
                for (index, voice) in self.voices.iter().enumerate() {
                    if voice.active {
                        busy |= 1 << index;
                    }
                }
                Some(if offset == spu_voice_reg::CH_STATUS {
                    busy & 0xffff
                } else {
                    busy >> 16
                })
            }
            _ => None,
        }
    }

    pub(crate) fn write(&mut self, offset: u32, value: u32) {
        match offset {
            spu_voice_reg::CH_ENABLE | spu_voice_reg::CH_ENABLE_HI => {
                // Reconfiguring the voices acks a pending voice-end FIQ.
                self.irq_pending = false;
                let base = if offset == spu_voice_reg::CH_ENABLE_HI {
                    16
                } else {
                    0
                };
                let old = self.ch_enable;
                let mask = 0xffff_u32 << base;
                let next = (old & !mask) | ((value & 0xffff) << base);
                for bit in 0..16_u32 {
                    let index = base + bit as usize;
                    if index >= SPU_CHANNEL_COUNT {
                        break;
                    }
                    let was = (old >> index) & 1;
                    let now = (next >> index) & 1;
                    if was == now {
                        continue;
                    }
                    if now == 1 {
                        // A voice whose end flag is still set refuses to start
                        // until the game clears the flag (SPG2xx semantics).
                        if self.ch_stop & (1 << index) == 0 {
                            self.start_voice(index);
                        }
                    } else {
                        self.voices[index].active = false;
                    }
                }
                self.ch_enable = next;
            }
            spu_voice_reg::CH_STOP | spu_voice_reg::CH_STOP_HI => {
                self.irq_pending = false;
                let shift = if offset == spu_voice_reg::CH_STOP_HI {
                    16
                } else {
                    0
                };
                self.ch_stop &= !((value & 0xffff) << shift);
            }
            spu_voice_reg::MAIN_VOL => {
                self.main_vol = value;
                self.main_vol_written = true;
            }
            offset if (spu_voice_reg::ATTR_START..spu_voice_reg::ATTR_END).contains(&offset) => {
                let index = (offset / 0x40) as usize;
                let voice = &mut self.voices[index];
                match offset & 0x3c {
                    0x00 => voice.waddr = (voice.waddr & 0x3f_0000) | (value & 0xffff),
                    0x04 => {
                        voice.mode = (value & 0xffff) as u16;
                        voice.waddr = (voice.waddr & 0xffff) | ((value & 0x3f) << 16);
                        voice.loop_addr =
                            (voice.loop_addr & 0xffff) | (((value >> 6) & 0x3f) << 16);
                    }
                    0x08 => voice.loop_addr = (voice.loop_addr & 0x3f_0000) | (value & 0xffff),
                    0x0c => {
                        voice.ch_volume = (value & 0x7f) as u8;
                        voice.pan = ((value >> 8) & 0x7f) as u8;
                    }
                    0x14 => voice.edd = (value & 0x7f) as u8,
                    0x2c => voice.wdd = (value & 0xffff) as u16,
                    0x34 => voice.adpcm_sel = (value & 0xffff) as u16,
                    _ => {}
                }
            }
            offset if (spu_voice_reg::PHASE_START..spu_voice_reg::PHASE_END).contains(&offset) => {
                let index = ((offset - spu_voice_reg::PHASE_START) / 0x40) as usize;
                let voice = &mut self.voices[index];
                match (offset - spu_voice_reg::PHASE_START) & 0x3c {
                    0x00 => voice.set_phase(value),
                    0x04 => voice.phase_acc = value & 0x7_ffff,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn start_voice(&mut self, index: usize) {
        let voice = &mut self.voices[index];
        voice.cur_waddr = voice.waddr;
        voice.sample_shift = 0;
        voice.needs_word = true;
        voice.ima_signal = 0;
        voice.ima_step = 0;
        voice.a36_header = 0;
        voice.a36_remaining = 0;
        voice.a36_prev = 0;
        voice.last_sample = 0;
        voice.sample_count = 0;
        voice.started_waddr = voice.waddr;
        voice.phase_acc = 0;
        voice.active = true;
    }

    /// Natural end of the sample stream: the voice stops, its enable bit
    /// clears, the stop flag latches and the voice FIQ raises.
    fn end_voice(&mut self, index: usize) {
        self.voices[index].active = false;
        self.voices[index].started_waddr = 0xffff_ffff;
        self.ch_enable &= !(1 << index);
        self.ch_stop |= 1 << index;
        self.irq_pending = true;
    }

    pub(crate) fn interrupt_pending(&self) -> bool {
        self.irq_pending
    }

    pub(crate) fn main_volume(&self) -> Option<f32> {
        self.main_vol_written
            .then(|| f32::from((self.main_vol & 0x7f) as u8) / 127.0)
    }

    /// Advance every active voice by the output samples that elapsed and
    /// return the summed stereo voice mix for those samples, one frame per
    /// call, through `samples`.
    fn render(&mut self, due: u32, reader: &mut dyn FnMut(u32) -> u16, samples: &mut Vec<i16>) {
        for _ in 0..due {
            let mut mix_l = 0_i32;
            let mut mix_r = 0_i32;
            let enable = self.ch_enable;
            for index in 0..SPU_CHANNEL_COUNT {
                if enable & (1 << index) == 0 {
                    continue;
                }
                if !self.voices[index].active || self.voices[index].phase == 0 {
                    continue;
                }
                let step_q16 = self.voices[index].step_q16;
                self.voices[index].phase_acc =
                    self.voices[index].phase_acc.wrapping_add(step_q16 as u32);
                while self.voices[index].phase_acc >= 0x1_0000 && self.voices[index].active {
                    self.voices[index].phase_acc -= 0x1_0000;
                    if !self.fetch_next_sample(index, reader) {
                        self.end_voice(index);
                        break;
                    }
                }
                let voice = &self.voices[index];
                if !voice.active {
                    continue;
                }
                let (pan_l, pan_r) = if voice.pan < 64 {
                    (0x7f_i32, i32::from(voice.pan) * 2)
                } else {
                    ((127 - i32::from(voice.pan)) * 2, 0x7f_i32)
                };
                let scaled = i32::from(voice.last_sample)
                    * i32::from(voice.ch_volume)
                    * i32::from(voice.edd)
                    / (127 * 127);
                mix_l += (scaled * pan_l) >> 7;
                mix_r += (scaled * pan_r) >> 7;
            }
            samples.push(mix_l as i16);
            samples.push(mix_r as i16);
        }
    }

    /// Decode one source sample for a voice. Returns `false` at the stream's
    /// end code.
    fn fetch_next_sample(&mut self, index: usize, reader: &mut dyn FnMut(u32) -> u16) -> bool {
        let read_word = |reader: &mut dyn FnMut(u32) -> u16, waddr: u32| reader(waddr * 2);
        let voice = &mut self.voices[index];
        voice.sample_count = voice.sample_count.wrapping_add(1);
        if voice.needs_word {
            voice.cur_word = read_word(reader, voice.cur_waddr);
            voice.needs_word = false;
        }
        let adpcm = (voice.mode >> 15) & 1;
        let pcm16 = (voice.mode >> 14) & 1;

        if adpcm == 1 && voice.adpcm_sel & 0x8000 != 0 {
            // ADPCM36: a header word before every 8 data words, [3:0] shift,
            // [9:4] a 6-bit signed first-order coefficient; nibbles low
            // first, end code 0xffff.
            if voice.sample_shift == 0 && voice.a36_remaining == 0 {
                voice.a36_header = voice.cur_word;
                voice.a36_remaining = 8;
                voice.cur_waddr += 1;
                voice.cur_word = read_word(reader, voice.cur_waddr);
            }
            if voice.sample_shift == 0 && voice.cur_word == 0xffff {
                return false;
            }
            let shift = (voice.a36_header & 0xf) as u32;
            let filter = ((voice.a36_header >> 4) & 0x3f) as i32;
            let coefficient = if filter & 0x20 != 0 {
                filter - 0x40
            } else {
                filter
            };
            let nibble = (voice.cur_word >> voice.sample_shift) & 0x0f;
            let sdata = (nibble << 12) as i16;
            let shifted = sdata >> shift;
            let predicted = ((i32::from(voice.a36_prev) * coefficient + 32) >> 12) as i16;
            let decoded = shifted.wrapping_add(predicted);
            voice.a36_prev = decoded;
            voice.last_sample = decoded;
            voice.sample_shift += 4;
            if voice.sample_shift >= 16 {
                voice.sample_shift = 0;
                voice.a36_remaining -= 1;
                voice.cur_waddr += 1;
                voice.cur_word = read_word(reader, voice.cur_waddr);
            }
        } else if adpcm == 1 {
            // 4-bit IMA ADPCM, four nibbles per word, low nibble first, end
            // code 0xffff.
            if voice.sample_shift == 0 && voice.cur_word == 0xffff {
                return false;
            }
            let nibble = ((voice.cur_word >> voice.sample_shift) & 0x0f) as u8;
            voice.last_sample = ima_clock(&mut voice.ima_signal, &mut voice.ima_step, nibble);
            voice.sample_shift += 4;
            if voice.sample_shift >= 16 {
                voice.sample_shift = 0;
                voice.cur_waddr += 1;
                voice.cur_word = read_word(reader, voice.cur_waddr);
            }
        } else if pcm16 == 1 {
            // 16-bit PCM, end code 0xffff.
            if voice.cur_word == 0xffff {
                return false;
            }
            voice.last_sample = (voice.cur_word ^ 0x8000) as i16;
            voice.cur_waddr += 1;
            voice.cur_word = read_word(reader, voice.cur_waddr);
        } else {
            // 8-bit PCM, two bytes per word low first, end code 0xff.
            let byte = if voice.sample_shift == 0 {
                voice.cur_word & 0xff
            } else {
                voice.cur_word >> 8
            } as u8;
            if byte == 0xff {
                return false;
            }
            voice.last_sample = ((i32::from(byte) - 0x80) << 8) as i16;
            voice.sample_shift += 8;
            if voice.sample_shift >= 16 {
                voice.sample_shift = 0;
                voice.cur_waddr += 1;
                voice.cur_word = read_word(reader, voice.cur_waddr);
            }
        }
        true
    }
}

pub(crate) const DAC_BUFFER_START: u32 = 0x0807_0054;
pub(crate) const DAC_CLOCK_CONFIG: u32 = 0x0821_003c;
pub(crate) const DAC_MODE_CONTROL2: u32 = 0x0805_1034;
pub(crate) const DAC_OUTPUT_LEFT: u32 = 0x0805_1040;
pub(crate) const DAC_OUTPUT_RIGHT: u32 = 0x0805_1044;
pub(crate) const DAC_SAMPLE_CLOCK: u32 = 0x0805_1064;
pub(crate) const DAC_FIFO_BASE_LOW: u32 = 0x0805_1080;
pub(crate) const DAC_FIFO_BASE_HIGH: u32 = 0x0805_1084;
pub(crate) const DAC_INTERRUPT_STATUS: u32 = 0x0805_1088;
pub(crate) const DAC_MODE_CONTROL1: u32 = 0x0805_1474;

const DAC_CLOCK_HZ: u64 = 54_000_000;

/// Backlog cap for completed FIFO frames awaiting the output mixer.
const FIFO_FRAME_BACKLOG: usize = 64;
/// Per-output-sample decay of a held FIFO frame (~15 ms to settle).
const FIFO_RELEASE: f32 = 0.995;
/// VolSel mix scaling from control-flag bits 7:6 (1/16, 1/4, 1, 2 on
/// hardware, halved for headroom).
const VOLUME_SELECT: [f32; 4] = [1.0 / 32.0, 1.0 / 8.0, 0.5, 1.0];

fn clip16(value: i32) -> i16 {
    value.clamp(-32_768, 32_767) as i16
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioDmaRequest {
    pub left_address: u32,
    pub right_address: u32,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DacFifo {
    buffer_start: u32,
    clock_config: u32,
    mode_control1: u32,
    mode_control2: u32,
    sample_clock: u32,
    fifo_base_low: u32,
    fifo_base_high: u32,
    interrupt_control: u32,
    output_left: u16,
    output_right: u16,
    position: u32,
    phase: u64,
    dma_requests: VecDeque<AudioDmaRequest>,
    output_samples: Vec<i16>,
    /// Completed FIFO frames waiting for the 44100 Hz mixer.
    completed_frames: VecDeque<(i16, i16)>,
    /// Fractional accumulator for the 44100 Hz output pacing.
    output_frac: u64,
    /// Last FIFO frame, held while the mixer runs dry (AC-coupled release).
    fifo_hold: (f32, f32),
    fifo_holding: bool,
}

impl DacFifo {
    pub(crate) fn read(&self, address: u32) -> Option<u32> {
        match address {
            DAC_BUFFER_START => Some(self.buffer_start),
            DAC_CLOCK_CONFIG => Some(self.clock_config),
            DAC_MODE_CONTROL1 => Some(self.mode_control1),
            DAC_MODE_CONTROL2 => Some(self.mode_control2),
            DAC_OUTPUT_LEFT => Some(u32::from(self.output_left)),
            DAC_OUTPUT_RIGHT => Some(u32::from(self.output_right)),
            DAC_SAMPLE_CLOCK => Some(self.sample_clock),
            DAC_FIFO_BASE_LOW => Some(self.fifo_base_low),
            DAC_FIFO_BASE_HIGH => Some(self.fifo_base_high),
            DAC_INTERRUPT_STATUS => Some(self.interrupt_control),
            _ => None,
        }
    }

    pub(crate) fn write(&mut self, address: u32, value: u32) -> Option<()> {
        match address {
            DAC_BUFFER_START => {
                self.buffer_start = value;
                self.position = value % self.buffer_size();
            }
            DAC_CLOCK_CONFIG => self.clock_config = value,
            DAC_MODE_CONTROL1 => self.mode_control1 = value,
            DAC_MODE_CONTROL2 => self.mode_control2 = value,
            DAC_OUTPUT_LEFT => self.output_left = value as u16,
            DAC_OUTPUT_RIGHT => self.output_right = value as u16,
            DAC_SAMPLE_CLOCK => self.sample_clock = value,
            DAC_FIFO_BASE_LOW => self.fifo_base_low = value,
            DAC_FIFO_BASE_HIGH => self.fifo_base_high = value,
            DAC_INTERRUPT_STATUS => {
                let pending = self.interrupt_control & 0x8000;
                self.interrupt_control = (value & 0x7fff) | pending;
                if value & 0x8000 != 0 {
                    self.interrupt_control &= !0x8000;
                }
                self.position %= self.buffer_size();
            }
            _ => return None,
        }
        Some(())
    }

    pub(crate) fn tick(&mut self, cpu_cycles: u64) -> bool {
        if !self.enabled() {
            return false;
        }

        let divider = u64::from(self.sample_clock) + 1;
        self.phase = self
            .phase
            .saturating_add(cpu_cycles.saturating_mul(DAC_CLOCK_HZ));
        let threshold = CPU_CLOCK_HZ.saturating_mul(divider);
        let mut raised = false;
        while self.phase >= threshold {
            self.phase -= threshold;
            raised |= self.schedule_sample();
        }
        raised
    }

    pub(crate) fn take_dma_request(&mut self) -> Option<AudioDmaRequest> {
        self.dma_requests.pop_front()
    }

    pub(crate) fn complete_dma(&mut self, left: u16, right: u16) {
        self.output_left = left;
        self.output_right = right;
        // Bound the backlog: the mixer consumes one frame per 44100 Hz
        // output sample, so anything past this is pacing drift, not signal.
        if self.completed_frames.len() >= FIFO_FRAME_BACKLOG {
            self.completed_frames.pop_front();
        }
        self.completed_frames
            .push_back(((left ^ 0x8000) as i16, (right ^ 0x8000) as i16));
    }

    /// Next FIFO frame for the mixer; when the FIFO runs dry after playing,
    /// the last frame decays toward zero (~15 ms, as an AC-coupled output).
    fn next_fifo_frame(&mut self) -> (i32, i32) {
        if let Some((left, right)) = self.completed_frames.pop_front() {
            self.fifo_hold = (f32::from(left), f32::from(right));
            self.fifo_holding = true;
            return (i32::from(left), i32::from(right));
        }
        if self.fifo_holding {
            let (left, right) = self.fifo_hold;
            if left.abs() < 1.0 && right.abs() < 1.0 {
                self.fifo_holding = false;
                return (0, 0);
            }
            self.fifo_hold = (
                if left.abs() < 1.0 {
                    0.0
                } else {
                    left * FIFO_RELEASE
                },
                if right.abs() < 1.0 {
                    0.0
                } else {
                    right * FIFO_RELEASE
                },
            );
            return (left as i32, right as i32);
        }
        (0, 0)
    }

    /// Advance the output mixer by `cpu_cycles` of emulated time: due
    /// 44100 Hz frames mix the hardware voices with the DAC FIFO stream,
    /// scaled by the VolSel control and the master volume, and append to
    /// the output queue.
    pub(crate) fn render_mix(
        &mut self,
        cpu_cycles: u64,
        voices: &mut SpuVoices,
        reader: &mut dyn FnMut(u32) -> u16,
    ) {
        self.output_frac = self
            .output_frac
            .saturating_add(cpu_cycles * SPU_OUTPUT_RATE_HZ);
        let due = (self.output_frac / CPU_CLOCK_HZ) as u32;
        self.output_frac %= CPU_CLOCK_HZ;
        if due == 0 {
            return;
        }

        // VolSel scales the whole mix (1/16, 1/4, 1, 2 on hardware; halved
        // here for headroom). The master volume applies to the voices only.
        let volsel = VOLUME_SELECT[(((self.mode_control2 >> 6) & 3) as usize) & 3];
        let master = voices.main_volume().unwrap_or(1.0);

        let mut mixed: Vec<i16> = Vec::with_capacity(due as usize * 2);
        voices.render(due, reader, &mut mixed);
        for pair in mixed.as_chunks::<2>().0 {
            let (fifo_l, fifo_r) = self.next_fifo_frame();
            let out_l = clip16((((pair[0] as f32) * master + fifo_l as f32) * volsel) as i32);
            let out_r = clip16((((pair[1] as f32) * master + fifo_r as f32) * volsel) as i32);
            self.output_samples.push(out_l);
            self.output_samples.push(out_r);
        }
    }

    pub(crate) fn drain_samples(&mut self, destination: &mut Vec<i16>) {
        destination.clear();
        destination.append(&mut self.output_samples);
    }

    pub(crate) fn interrupt_pending(&self) -> bool {
        self.interrupt_control & 0xc000 == 0xc000
    }

    fn schedule_sample(&mut self) -> bool {
        let base = ((self.fifo_base_high & 0xffff) << 16) | (self.fifo_base_low & 0xffff);
        let stereo = self.interrupt_control & 4 != 0;
        let left_address = base.wrapping_add(self.position);
        let right_address = if stereo {
            left_address.wrapping_add(2)
        } else {
            left_address
        };
        self.dma_requests.push_back(AudioDmaRequest {
            left_address,
            right_address,
        });

        let stride = if stereo { 4 } else { 2 };
        let previous = self.position;
        self.position = (self.position + stride) % self.buffer_size();
        let half = self.buffer_size() / 2;
        let boundary = (previous < half && self.position >= half) || self.position < previous;
        if boundary {
            self.interrupt_control |= 0x8000;
        }
        boundary && self.interrupt_control & 0x4000 != 0
    }

    fn enabled(&self) -> bool {
        self.clock_config & 3 == 3
            && self.mode_control1 & 3 == 0
            && self.mode_control2 & 0x1000 != 0
            && self.mode_control2 & 3 != 0
    }

    fn buffer_size(&self) -> u32 {
        1024 << (self.interrupt_control & 3)
    }
}

/// Pending requests are transient, so the state keeps a fixed number of slots
/// and drops anything beyond them instead of making the state size vary.
const AUDIO_DMA_QUEUE_SLOTS: usize = 8;

impl AudioDmaRequest {
    pub(crate) const STATE_SIZE: usize = 8;

    fn save_state(&self, writer: &mut crate::state::StateWriter) {
        writer.u32(self.left_address);
        writer.u32(self.right_address);
    }

    fn load_state(reader: &mut crate::state::StateReader) -> Result<Self, crate::EmulatorError> {
        Ok(Self {
            left_address: reader.u32()?,
            right_address: reader.u32()?,
        })
    }
}

impl DacFifo {
    pub(crate) const LEGACY_STATE_SIZE: usize =
        8 * 4 + 2 * 2 + 4 + 8 + 1 + AUDIO_DMA_QUEUE_SLOTS * AudioDmaRequest::STATE_SIZE;
    pub(crate) const STATE_SIZE: usize =
        Self::LEGACY_STATE_SIZE + FIFO_FRAME_BACKLOG * 4 + 2 + 1 + 4 + 4 + 8;

    pub(crate) fn save_state(&self, writer: &mut crate::state::StateWriter) {
        writer.u32(self.buffer_start);
        writer.u32(self.clock_config);
        writer.u32(self.mode_control1);
        writer.u32(self.mode_control2);
        writer.u32(self.sample_clock);
        writer.u32(self.fifo_base_low);
        writer.u32(self.fifo_base_high);
        writer.u32(self.interrupt_control);
        writer.u16(self.output_left);
        writer.u16(self.output_right);
        writer.u32(self.position);
        writer.u64(self.phase);
        let queued = self.dma_requests.len().min(AUDIO_DMA_QUEUE_SLOTS);
        writer.u8(queued as u8);
        for index in 0..AUDIO_DMA_QUEUE_SLOTS {
            match self.dma_requests.get(index) {
                Some(request) => request.save_state(writer),
                None => {
                    writer.u32(0);
                    writer.u32(0);
                }
            }
        }
        let completed = self.completed_frames.len().min(FIFO_FRAME_BACKLOG);
        writer.u16(completed as u16);
        for index in 0..FIFO_FRAME_BACKLOG {
            match self.completed_frames.get(index) {
                Some((left, right)) => {
                    writer.u16(left.cast_unsigned());
                    writer.u16(right.cast_unsigned());
                }
                None => {
                    writer.u16(0);
                    writer.u16(0);
                }
            }
        }
        writer.bool(self.fifo_holding);
        writer.u32(self.fifo_hold.0.to_bits());
        writer.u32(self.fifo_hold.1.to_bits());
        writer.u64(self.output_frac);
    }

    pub(crate) fn load_state(
        &mut self,
        reader: &mut crate::state::StateReader,
        legacy: bool,
    ) -> Result<(), crate::EmulatorError> {
        self.buffer_start = reader.u32()?;
        self.clock_config = reader.u32()?;
        self.mode_control1 = reader.u32()?;
        self.mode_control2 = reader.u32()?;
        self.sample_clock = reader.u32()?;
        self.fifo_base_low = reader.u32()?;
        self.fifo_base_high = reader.u32()?;
        self.interrupt_control = reader.u32()?;
        self.output_left = reader.u16()?;
        self.output_right = reader.u16()?;
        self.position = reader.u32()?;
        self.phase = reader.u64()?;
        let queued = usize::from(reader.u8()?).min(AUDIO_DMA_QUEUE_SLOTS);
        self.dma_requests.clear();
        for index in 0..AUDIO_DMA_QUEUE_SLOTS {
            let request = AudioDmaRequest::load_state(reader)?;
            if index < queued {
                self.dma_requests.push_back(request);
            }
        }
        self.completed_frames.clear();
        if legacy {
            self.fifo_holding = false;
            self.fifo_hold = (0.0, 0.0);
            self.output_frac = 0;
            return Ok(());
        }
        let completed = usize::from(reader.u16()?).min(FIFO_FRAME_BACKLOG);
        for index in 0..FIFO_FRAME_BACKLOG {
            let left = reader.u16()?;
            let right = reader.u16()?;
            if index < completed {
                self.completed_frames.push_back((left as i16, right as i16));
            }
        }
        self.fifo_holding = reader.bool()?;
        self.fifo_hold = (f32::from_bits(reader.u32()?), f32::from_bits(reader.u32()?));
        self.output_frac = reader.u64()?;
        Ok(())
    }
}

impl SpuVoices {
    pub(crate) const STATE_SIZE: usize = SPU_CHANNEL_COUNT * 69 + 14;

    pub(crate) fn save_state(&self, writer: &mut crate::state::StateWriter) {
        for voice in &self.voices {
            writer.u32(voice.waddr);
            writer.u32(voice.loop_addr);
            writer.u16(voice.mode);
            writer.u8(voice.ch_volume);
            writer.u8(voice.pan);
            writer.u8(voice.edd);
            writer.u16(voice.wdd);
            writer.u16(voice.adpcm_sel);
            writer.u32(voice.phase);
            writer.u32(voice.phase_acc);
            writer.u64(voice.step_q16);
            writer.bool(voice.active);
            writer.u32(voice.cur_waddr);
            writer.u16(voice.cur_word);
            writer.bool(voice.needs_word);
            writer.u32(voice.sample_shift);
            writer.u16(voice.last_sample.cast_unsigned());
            writer.u32(voice.started_waddr);
            writer.u32(voice.ima_signal as u32);
            writer.u32(voice.ima_step as u32);
            writer.u16(voice.a36_header);
            writer.u16(voice.a36_remaining);
            writer.u16(voice.a36_prev.cast_unsigned());
            writer.u32(voice.sample_count);
        }
        writer.u32(self.ch_enable);
        writer.u32(self.ch_stop);
        writer.u32(self.main_vol);
        writer.bool(self.main_vol_written);
        writer.bool(self.irq_pending);
    }

    pub(crate) fn load_state(
        &mut self,
        reader: &mut crate::state::StateReader,
    ) -> Result<(), crate::EmulatorError> {
        for voice in &mut self.voices {
            voice.waddr = reader.u32()?;
            voice.loop_addr = reader.u32()?;
            voice.mode = reader.u16()?;
            voice.ch_volume = reader.u8()?;
            voice.pan = reader.u8()?;
            voice.edd = reader.u8()?;
            voice.wdd = reader.u16()?;
            voice.adpcm_sel = reader.u16()?;
            voice.phase = reader.u32()?;
            voice.phase_acc = reader.u32()?;
            voice.step_q16 = reader.u64()?;
            voice.active = reader.bool()?;
            voice.cur_waddr = reader.u32()?;
            voice.cur_word = reader.u16()?;
            voice.needs_word = reader.bool()?;
            voice.sample_shift = reader.u32()?;
            voice.last_sample = reader.u16()? as i16;
            voice.started_waddr = reader.u32()?;
            voice.ima_signal = reader.u32()? as i32;
            voice.ima_step = reader.u32()? as i32;
            voice.a36_header = reader.u16()?;
            voice.a36_remaining = reader.u16()?;
            voice.a36_prev = reader.u16()? as i16;
            voice.sample_count = reader.u32()?;
        }
        self.ch_enable = reader.u32()?;
        self.ch_stop = reader.u32()?;
        self.main_vol = reader.u32()?;
        self.main_vol_written = reader.bool()?;
        self.irq_pending = reader.bool()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enable_stereo(dac: &mut DacFifo) {
        dac.write(DAC_CLOCK_CONFIG, 3).unwrap();
        dac.write(DAC_MODE_CONTROL1, !3).unwrap();
        dac.write(DAC_FIFO_BASE_LOW, 0x2000).unwrap();
        dac.write(DAC_FIFO_BASE_HIGH, 0).unwrap();
        dac.write(DAC_SAMPLE_CLOCK, 1_223).unwrap();
        dac.write(DAC_INTERRUPT_STATUS, 0x4007).unwrap();
        dac.write(DAC_MODE_CONTROL2, 0x1003).unwrap();
    }

    #[test]
    fn sample_clock_schedules_interleaved_stereo_reads() {
        let mut dac = DacFifo::default();
        enable_stereo(&mut dac);

        dac.tick(CPU_CLOCK_HZ * 1_224 / DAC_CLOCK_HZ);
        let request = dac.take_dma_request().unwrap();

        assert_eq!(request.left_address, 0x2000);
        assert_eq!(request.right_address, 0x2002);
    }

    #[test]
    fn half_buffer_sets_and_acknowledges_interrupt() {
        let mut dac = DacFifo::default();
        enable_stereo(&mut dac);
        dac.position = dac.buffer_size() / 2 - 4;

        assert!(dac.schedule_sample());
        assert!(dac.interrupt_pending());
        dac.write(DAC_INTERRUPT_STATUS, 0xc007).unwrap();

        assert!(!dac.interrupt_pending());
        assert_eq!(dac.read(DAC_INTERRUPT_STATUS).unwrap(), 0x4007);
    }

    #[test]
    fn unsigned_pcm_flows_through_the_mixer() {
        let mut dac = DacFifo::default();
        // VolSel bits 7:6 = 3 keeps the mix unscaled for this check.
        dac.write(DAC_MODE_CONTROL2, 0xc0).unwrap();
        dac.complete_dma(0, u16::MAX);

        let mut voices = SpuVoices::default();
        dac.render_mix(CPU_CLOCK_HZ, &mut voices, &mut |_| 0);
        let mut samples = Vec::new();
        dac.drain_samples(&mut samples);

        assert_eq!(&samples[..2], &[i16::MIN, i16::MAX]);
        assert_eq!(samples.len(), 44_100 * 2);
    }

    /// Attribute register helpers: mode with WaddrHi, full volume, centered
    /// pan, phase, then enable.
    fn configure_voice(voices: &mut SpuVoices, index: usize, waddr: u32, mode: u32, phase: u32) {
        let base = (index as u32) * 0x40;
        voices.write(base, waddr & 0xffff);
        voices.write(
            base + 4,
            ((waddr >> 16) & 0x3f) | ((waddr & 0x3f) << 6) | mode,
        );
        voices.write(base + 0x0c, 0x407f); // ch_volume 0x7f, pan 0x40
        voices.write(0x800 + base, phase);
    }

    /// Left-channel mix of one voice sample at volume 127/127, pan 0x40
    /// (pan_l 126), envelope 127/127.
    fn voice_left(sample: i16) -> i32 {
        (i32::from(sample) * 126) >> 7
    }

    fn decode_with(
        voices: &mut SpuVoices,
        words: &[u16],
        mode: u32,
        phase: u32,
        due: u32,
    ) -> (Vec<i16>, bool) {
        let memory: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let index = 0;
        configure_voice(voices, index, 0, mode, phase);
        voices.write(spu_voice_reg::CH_ENABLE, 1);
        let mut samples = Vec::new();
        voices.render(
            due,
            &mut |address| {
                u16::from_le_bytes([memory[address as usize], memory[address as usize + 1]])
            },
            &mut samples,
        );
        let ended = voices.read(spu_voice_reg::CH_STATUS).unwrap() & 1 == 0;
        (samples, ended)
    }

    #[test]
    fn sixteen_bit_pcm_plays_and_ends_on_the_end_code() {
        let mut voices = SpuVoices::default();
        // mode bit 14 set: 16-bit PCM. Phase 0x10000 advances ~0.8 of an
        // output sample per frame, so the first fetch lands on output
        // sample 1 (samples[2]).
        let (samples, ended) =
            decode_with(&mut voices, &[0x1234, 0x5678, 0xffff], 1 << 14, 0x10000, 8);

        let first = (0x1234_u16 ^ 0x8000) as i16;
        let second = (0x5678_u16 ^ 0x8000) as i16;
        assert_eq!(samples.as_chunks::<2>().0.len(), 8);
        assert_eq!(
            i32::from(samples[0]),
            0,
            "no fetch before the phase crosses"
        );
        assert_eq!(i32::from(samples[2]), voice_left(first));
        assert_eq!(i32::from(samples[4]), voice_left(second));
        assert_eq!(i32::from(samples[6]), 0, "silent after the end code");
        assert!(ended, "the voice must stop at the 0xffff end code");
        assert_eq!(voices.read(spu_voice_reg::CH_STATUS).unwrap() & 1, 0);
        assert_eq!(voices.read(spu_voice_reg::CH_STOP).unwrap() & 1, 1);
        assert!(voices.interrupt_pending(), "voice end raises the FIQ");
    }

    #[test]
    fn eight_bit_pcm_consumes_two_bytes_per_word() {
        let mut voices = SpuVoices::default();
        let (samples, ended) = decode_with(&mut voices, &[0x2001, 0xffff], 0, 0x10000, 8);

        assert_eq!(
            i32::from(samples[2]),
            voice_left(((0x01 - 0x80) << 8) as i16)
        );
        assert_eq!(
            i32::from(samples[4]),
            voice_left(((0x20 - 0x80) << 8) as i16)
        );
        assert!(ended);
    }

    #[test]
    fn ima_adpcm_starts_at_the_bottom_of_the_step_scale() {
        // The stored step index 0 reads the row for IMA step -8 (stepval 7):
        // word 0x0707 = nibbles 7, 0 low first. Nibble 7 diff = 7 + 3 + 1 + 0
        // = 11 (signal 11); nibble 0 at row 8 (IMA step 0) diff = 16/8 = 2
        // (signal 13).
        let mut voices = SpuVoices::default();
        let (samples, ended) = decode_with(&mut voices, &[0x0707, 0xffff], 1 << 15, 0x10000, 8);

        assert_eq!(i32::from(samples[2]), voice_left(11));
        assert_eq!(i32::from(samples[4]), voice_left(13));
        // The remaining nibbles (7, 0) keep decoding until the end code.
        assert_ne!(i32::from(samples[6]), 0);
        assert!(ended, "the end code stops the voice");
        assert_eq!(voices.read(spu_voice_reg::CH_ENABLE).unwrap() & 1, 0);
    }

    #[test]
    fn adpcm36_uses_block_headers_and_the_coefficient() {
        // Header 0x0022: shift 2, coefficient 2. First data nibble 1:
        // sdata = 1 << 12 >> 2 = 1024; predicted = (0 * 2 + 32) >> 12 = 0.
        // The next nibble (0) predicts 0 from (1024 * 2 + 32) >> 12.
        let mut voices = SpuVoices::default();
        voices.write(0x34, 0x8000); // ADPCM36 selection on channel 0
        let (samples, ended) =
            decode_with(&mut voices, &[0x0022, 0x0001, 0xffff], 1 << 15, 0x10000, 8);

        assert_eq!(i32::from(samples[2]), voice_left(1024));
        assert_eq!(i32::from(samples[4]), 0);
        assert!(ended);
    }

    #[test]
    fn stop_flag_gates_restarting_until_cleared() {
        let mut voices = SpuVoices::default();
        decode_with(&mut voices, &[0xffff], 1 << 14, 0x10000, 2);
        assert!(voices.interrupt_pending());

        // The end flag latched, so re-enabling the voice must not start it.
        voices.write(spu_voice_reg::CH_ENABLE, 1);
        assert_eq!(voices.read(spu_voice_reg::CH_STATUS).unwrap() & 1, 0);

        // Clear the flag, then toggle the enable bit off and on: the
        // suppressed start left the register bit set, so a plain re-write
        // would not produce a rising edge.
        voices.write(spu_voice_reg::CH_STOP, 1);
        assert!(!voices.interrupt_pending(), "stop-flag write acks the FIQ");
        voices.write(spu_voice_reg::CH_ENABLE, 0);
        voices.write(spu_voice_reg::CH_ENABLE, 1);
        assert_eq!(voices.read(spu_voice_reg::CH_STATUS).unwrap() & 1, 1);
    }

    #[test]
    fn phase_zero_voices_stay_silent_but_busy() {
        let mut voices = SpuVoices::default();
        configure_voice(&mut voices, 0, 0, 1 << 14, 0);
        voices.write(spu_voice_reg::CH_ENABLE, 1);

        let mut samples = Vec::new();
        voices.render(8, &mut |_| 0xffff, &mut samples);

        assert!(samples.iter().all(|sample| *sample == 0));
        assert_eq!(voices.read(spu_voice_reg::CH_STATUS).unwrap() & 1, 1);
    }

    #[test]
    fn mixer_paces_output_at_44100_hz() {
        let mut dac = DacFifo::default();
        let mut voices = SpuVoices::default();

        // One second of CPU time at 108 MHz must yield 44100 stereo frames.
        dac.render_mix(CPU_CLOCK_HZ, &mut voices, &mut |_| 0);
        let mut samples = Vec::new();
        dac.drain_samples(&mut samples);

        assert_eq!(samples.len(), 44_100 * 2);
    }

    #[test]
    fn mixer_sums_voices_and_fifo() {
        let mut dac = DacFifo::default();
        let mut voices = SpuVoices::default();
        dac.complete_dma(0, 0); // signed -32768 after the unsigned conversion

        configure_voice(&mut voices, 0, 0, 1 << 14, 0x40000);
        voices.write(spu_voice_reg::CH_ENABLE, 1);

        dac.render_mix(CPU_CLOCK_HZ, &mut voices, &mut |_| 0x0000);
        let mut samples = Vec::new();
        dac.drain_samples(&mut samples);

        // Phase 0x40000 fetches three source words on the first output
        // sample, so the voice contributes immediately. Voice sample
        // 0x0000^0x8000 = -32768, scaled by volume 127/127 and panned
        // 126/128 left, 127/128 right; the FIFO frame adds -32768; VolSel
        // 1/32 applies to the sum (master defaults to 1.0).
        let voice = -32768_i32;
        let fifo = -32768_i32;
        assert_eq!(i32::from(samples[0]), (voice * 126 + fifo * 128) / 128 / 32);
        assert_eq!(i32::from(samples[1]), (voice * 127 + fifo * 128) / 128 / 32);
    }
}
