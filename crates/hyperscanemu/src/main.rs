use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use clap::Parser;
use hyperscanemu_core::{CdCommandKind, Emulator, EmulatorError, StepOutcome};
use hyperscanemu_media::load_disc;

mod audio_output;
mod cli;
mod input;
mod launcher;
mod standalone;

use cli::{Cli, PlayOptions};

fn main() -> Result<()> {
    // Bare executable (for example a Windows double-click) opens the shared
    // launcher instead of printing a CLI error into a console that vanishes.
    // Any argument keeps the existing command-line behaviour unchanged.
    if std::env::args_os().len() == 1 {
        return launcher::run();
    }
    run_cli()
}

fn run_cli() -> Result<()> {
    let args = Cli::parse();

    if args.inspect {
        let media = args
            .media
            .as_deref()
            .context("--inspect requires a media path (BIN, CUE, or ZIP)")?;
        inspect_disc(media)?;
        return Ok(());
    }

    if let Some(steps) = args.trace {
        trace(&args.system_dir, steps)?;
        return Ok(());
    }

    let media = args
        .media
        .as_deref()
        .context("provide a media path (BIN, CUE, or ZIP)")?;

    if args.headless || args.screenshot.is_some() || args.output.is_some() {
        let frames = args
            .screenshot
            .as_ref()
            .map_or(args.frames, |_| args.screenshot_frames);
        run_headless(
            &args.system_dir,
            media,
            args.lle_boot,
            args.card.as_deref(),
            frames,
            args.output.as_deref(),
            args.screenshot.as_deref(),
        )?;
        return Ok(());
    }

    let options = PlayOptions {
        system_dir: args.system_dir.clone(),
        media: media.to_path_buf(),
        lle_boot: args.lle_boot,
        card: args.card.clone(),
        scale: args.scale,
        fullscreen: args.fullscreen,
        volume: args.volume,
        headless: false,
        frames: args.frames,
        screenshot: args.screenshot.clone(),
        screenshot_frames: args.screenshot_frames,
        output: args.output.clone(),
    };
    standalone::run(options)
}

/// Load a 120-byte RFID card image and insert it before boot.
fn insert_card(emulator: &mut Emulator, path: Option<&Path>) -> Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    let bytes = fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let card = hyperscanemu_core::CardImage::from_bytes(&bytes)
        .with_context(|| format!("{} is not a 120-byte card image", path.display()))?;
    emulator.insert_card(card);
    println!("inserted card from {}", path.display());
    Ok(())
}

fn inspect_disc(media: &Path) -> Result<()> {
    let disc = load_disc(media)?;
    println!(
        "validated MODE1/2352 image: {} sectors, fingerprint {:016x}",
        disc.sector_count(),
        disc.fingerprint()
    );
    Ok(())
}

fn run_headless(
    system_dir: &Path,
    media: &Path,
    lle_boot: bool,
    card: Option<&Path>,
    frames: u64,
    output: Option<&Path>,
    screenshot: Option<&Path>,
) -> Result<()> {
    let disc = load_disc(media)?;
    let mut emulator = standalone::new_emulator(system_dir, lle_boot)?;
    emulator.attach_disc(disc);
    insert_card(&mut emulator, card)?;
    if emulator.boot_mode() == hyperscanemu_core::BootMode::Hle {
        emulator.boot_hle()?;
    }
    let trace_interval = std::env::var("HYPERSCANEMU_FRAME_TRACE_INTERVAL")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|interval| *interval != 0);
    let input_script =
        parse_input_script(std::env::var("HYPERSCANEMU_INPUT_SCRIPT").ok().as_deref());
    let mut wav = WavRecorder::from_env();
    for frame in 1..=frames {
        if !input_script.is_empty() {
            let mut state = hyperscanemu_core::InputState::default();
            for &(start, button, until) in &input_script {
                if frame >= start && frame < until {
                    state.controllers[0].set_button(button, true);
                }
            }
            emulator.set_input(state);
        }
        if let Err(error) = emulator.run_frame() {
            report_headless_fault(&emulator, &error);
            return Err(error.into());
        }
        if wav.path.is_some() {
            wav.push(emulator.audio_samples());
        }
        if trace_interval.is_some_and(|interval| frame % interval == 0) {
            trace_headless_frame(&emulator, frame);
        }
    }
    print_uart(&mut emulator);
    print_run_summary(&emulator, frames)?;
    dump_headless_diagnostics(&mut emulator)?;
    if let Some(path) = output {
        let (width, height) = emulator.display_size();
        fs::write(path, encode_ppm(emulator.framebuffer(), width, height))
            .with_context(|| format!("failed to write {}", path.display()))?;
        println!("wrote frame to {}", path.display());
    }
    if let Some(path) = screenshot {
        standalone::save_png(path, &emulator)?;
        println!("wrote screenshot to {}", path.display());
    }
    save_card_if_dirty(&mut emulator, card)?;
    wav.write()?;
    Ok(())
}

/// Collect drained audio samples for `HYPERSCANEMU_WAV_OUT` recording.
struct WavRecorder {
    path: Option<std::path::PathBuf>,
    samples: Vec<i16>,
}

impl WavRecorder {
    fn from_env() -> Self {
        Self {
            path: std::env::var("HYPERSCANEMU_WAV_OUT")
                .ok()
                .map(std::path::PathBuf::from),
            samples: Vec::new(),
        }
    }

    fn push(&mut self, samples: &[i16]) {
        if self.path.is_some() {
            self.samples.extend_from_slice(samples);
        }
    }

    fn write(self) -> Result<()> {
        let Some(path) = self.path else {
            return Ok(());
        };
        const SAMPLE_RATE: u32 = 44_100;
        let data_len = (self.samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + self.samples.len() * 2);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&2_u16.to_le_bytes()); // stereo
        bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        bytes.extend_from_slice(&(SAMPLE_RATE * 4).to_le_bytes()); // byte rate
        bytes.extend_from_slice(&4_u16.to_le_bytes()); // block align
        bytes.extend_from_slice(&16_u16.to_le_bytes()); // bits per sample
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in &self.samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        fs::write(&path, bytes).with_context(|| format!("failed to write {}", path.display()))?;
        println!(
            "wrote {} audio frames to {}",
            self.samples.len() / 2,
            path.display()
        );
        Ok(())
    }
}

/// Headless menu navigation: `HYPERSCANEMU_INPUT_SCRIPT="frame:button,..."`
/// presses a controller-0 button for 20 frames from the given frame.
fn parse_input_script(spec: Option<&str>) -> Vec<(u64, hyperscanemu_core::ControllerButton, u64)> {
    use hyperscanemu_core::ControllerButton;
    let Some(spec) = spec else {
        return Vec::new();
    };
    const HOLD_FRAMES: u64 = 20;
    spec.split(',')
        .filter_map(|entry| {
            let (frame, button) = entry.split_once(':')?;
            let frame = frame.trim().parse::<u64>().ok()?;
            let button = match button.trim().to_ascii_lowercase().as_str() {
                "start" => ControllerButton::Start,
                "select" => ControllerButton::Select,
                "green" => ControllerButton::Green,
                "red" => ControllerButton::Red,
                "blue" => ControllerButton::Blue,
                "yellow" => ControllerButton::Yellow,
                "l" => ControllerButton::LeftShoulder,
                "r" => ControllerButton::RightShoulder,
                _ => return None,
            };
            Some((frame, button, frame + HOLD_FRAMES))
        })
        .collect()
}

/// Write the card image back if the guest modified it (RFID saves).
fn save_card_if_dirty(emulator: &mut Emulator, path: Option<&Path>) -> Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    let Some(card) = emulator.eject_card() else {
        return Ok(());
    };
    if !card.is_dirty() {
        return Ok(());
    }
    fs::write(path, card.bytes()).with_context(|| format!("failed to write {}", path.display()))?;
    println!("saved card to {}", path.display());
    Ok(())
}

fn trace_headless_frame(emulator: &Emulator, frame: u64) {
    let cd = emulator.cd_servo_state();
    eprintln!(
        "frame {frame}: PC {:08x}, CD sector {}, seek {}, skip {}, speed {}x, found {}, audio {}",
        emulator.cpu().pc(),
        cd.current_sector,
        cd.seek_lba,
        cd.skip,
        cd.speed,
        cd.frame_found,
        emulator.audio_samples().len() / 2,
    );
    if std::env::var_os("HYPERSCANEMU_PLAYBACK_TRACE").is_some() {
        let pointer = emulator.bus().read_u32(0xa015_1040).unwrap_or(0);
        let mut words = Vec::new();
        for index in 0..24 {
            let value = emulator
                .bus()
                .read_u32(pointer.wrapping_add(index * 4))
                .unwrap_or(0);
            words.push(format!("{:08x}", value));
        }
        eprintln!("  ctx@{pointer:08x}: {}", words.join(" "));
    }
}

fn report_headless_fault(emulator: &Emulator, error: &EmulatorError) {
    let registers = (0..32)
        .filter_map(|index| {
            let value = emulator.cpu().register(index)?;
            (value != 0).then_some(format!("r{index}={value:08x}"))
        })
        .collect::<Vec<_>>()
        .join(" ");
    eprintln!("fault at frame PC {:08x}: {}", emulator.cpu().pc(), error);
    eprintln!("occurrence of dump target: {}", emulator.state_occurrence());
    eprintln!("registers: {registers}");
    if let Some(path) = std::env::var_os("HYPERSCANEMU_STATE_DUMP_PATH") {
        let _ = fs::write(Path::new(&path), emulator.serialize());
    }
    if let Some(path) = std::env::var_os("HYPERSCANEMU_RESIDENT_DATA_DUMP") {
        let _ = write_resident_samples(emulator, Path::new(&path));
    }
}

fn dump_headless_diagnostics(emulator: &mut Emulator) -> Result<()> {
    if let Some(summary) = emulator.bios_activity_summary() {
        println!("{summary}");
    }
    if std::env::var_os("HYPERSCANEMU_PC_PROFILE").is_some() {
        for (address, count) in emulator.bus().mmio_read_summary() {
            println!("[mmio-profile] {address:08x} {count}");
        }
        for (pc, count) in emulator.pc_profile_summary() {
            println!("[pc-profile] {pc:08x} {count}");
        }
    }
    if let Some(path) = std::env::var_os("HYPERSCANEMU_FINAL_DRAM_DUMP") {
        let dram = emulator.bus().dram_contents();
        let path = Path::new(&path);
        fs::write(path, dram).with_context(|| format!("failed to write {}", path.display()))?;
        println!("wrote final DRAM dump to {}", path.display());
    }
    if let Some(path) = std::env::var_os("HYPERSCANEMU_RESIDENT_DATA_DUMP") {
        let path = Path::new(&path);
        write_resident_samples(emulator, path)
            .with_context(|| format!("failed to write {}", path.display()))?;
        println!("wrote resident data samples to {}", path.display());
    }
    if let Some(path) = std::env::var_os("HYPERSCANEMU_HANDOFF_DRAM_DUMP") {
        if let Some(dram) = emulator.take_handoff_dram() {
            let path = Path::new(&path);
            fs::write(path, dram).with_context(|| format!("failed to write {}", path.display()))?;
            println!("wrote handoff DRAM dump to {}", path.display());
        }
    }
    Ok(())
}

fn write_resident_samples(emulator: &Emulator, path: &Path) -> std::io::Result<()> {
    let mut text = String::new();
    for ((pc, address), value) in emulator.resident_data_samples() {
        let _ = writeln!(text, "{pc:08x} {address:06x} {value:02x}");
    }
    fs::write(path, text)
}

fn trace(system_dir: &Path, steps: u64) -> Result<()> {
    let firmware = hyperscanemu_core::firmware::load(system_dir)
        .context("the instruction trace executes real firmware and requires it")?;
    let mut emulator = Emulator::new(firmware);
    let start_pc = emulator.cpu().pc();
    let start_cycles = emulator.cpu().cycles();
    let mut exceptions = 0;
    for executed in 0..steps {
        match emulator.step() {
            Ok(StepOutcome::Exception { .. }) => exceptions += 1,
            Ok(_) => {}
            Err(error) => {
                print_uart(&mut emulator);
                let registers = (0..32)
                    .filter_map(|index| {
                        let value = emulator.cpu().register(index)?;
                        (value != 0).then_some(format!("r{index}={value:08x}"))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                if !registers.is_empty() {
                    eprintln!("registers: {registers}");
                }
                bail!(
                    "trace stopped after {executed} instructions at PC {:08x}: {error}",
                    emulator.cpu().pc()
                );
            }
        }
    }
    print_uart(&mut emulator);
    println!(
        "executed {} instructions / {} estimated cycles: PC {:08x} -> {:08x}, {} exceptions, boot {:?}",
        steps,
        emulator.cpu().cycles().wrapping_sub(start_cycles),
        start_pc,
        emulator.cpu().pc(),
        exceptions,
        emulator.bus().boot_source()
    );
    if let Some(summary) = emulator.bios_activity_summary() {
        println!("{summary}");
    }
    Ok(())
}

fn print_run_summary(emulator: &Emulator, frames: u64) -> Result<()> {
    let (width, height) = emulator.display_size();
    println!(
        "completed {} frame(s): {}x{}, frame fingerprint {:016x}, PC {:08x}, PPU {:08x}, TVE {:08x}, boot {}",
        frames,
        width,
        height,
        frame_fingerprint(emulator.framebuffer()),
        emulator.cpu().pc(),
        emulator.bus().read_u32(0x0801_0000)?,
        emulator.bus().read_u32(0x0803_0000)?,
        emulator.emulation_strategy(),
    );
    println!(
        "video state: sprites {:08x}, layers [{:08x}, {:08x}, {:08x}], TV buffer {}",
        emulator.bus().read_u32(0x0801_0004)?,
        emulator.bus().read_u32(0x0801_002c)?,
        emulator.bus().read_u32(0x0801_0048)?,
        emulator.bus().read_u32(0x0801_0064)?,
        emulator.bus().read_u32(0x0809_0020)?
    );
    println!(
        "layer buffers: [{:08x}, {:08x}, {:08x}], sprite {}, max {}",
        emulator.bus().read_u32(0x0801_00a0)?,
        emulator.bus().read_u32(0x0801_00ac)?,
        emulator.bus().read_u32(0x0801_00b8)?,
        emulator.bus().read_u32(0x0801_00d0)?,
        emulator.bus().read_u32(0x0801_0008)?
    );
    print_cd_trace(emulator);
    Ok(())
}

fn print_uart(emulator: &mut Emulator) {
    let output = emulator.drain_uart_output();
    if !output.is_empty() {
        eprintln!("UART: {}", String::from_utf8_lossy(&output));
    }
}

fn print_cd_trace(emulator: &Emulator) {
    let trace = emulator.cd_command_trace();
    if trace.is_empty() {
        return;
    }
    let include_subcode = std::env::var_os("HYPERSCANEMU_TRACE_CD_SUBCODE").is_some();
    let control = trace
        .iter()
        .filter(|event| include_subcode || !(0x340..=0x34c).contains(&event.address))
        .collect::<Vec<_>>();
    let start = control.len().saturating_sub(32);
    let events = control[start..]
        .iter()
        .map(|event| {
            let kind = match event.kind {
                CdCommandKind::Read => 'R',
                CdCommandKind::Write => 'W',
            };
            format!(
                "{kind}{:03x}={:02x}#{}@{:08x}/{:08x}",
                event.address, event.data, event.sector, event.pc, event.link
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    println!("CD trace: {events}");
    let state = emulator.cd_servo_state();
    println!(
        "CD state: sector {}, seek LBA {}, skip {}, speed {}x, frame found {}",
        state.current_sector, state.seek_lba, state.skip, state.speed, state.frame_found
    );
}

fn encode_ppm(frame: &[u32], width: usize, height: usize) -> Vec<u8> {
    let mut output = format!("P6\n{width} {height}\n255\n").into_bytes();
    output.reserve(frame.len() * 3);
    for pixel in frame {
        output.extend_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, *pixel as u8]);
    }
    output
}

fn frame_fingerprint(frame: &[u32]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x100_0000_01b3;
    frame.iter().fold(OFFSET_BASIS, |hash, pixel| {
        pixel.to_le_bytes().iter().fold(hash, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_fingerprint_is_deterministic_and_content_sensitive() {
        assert_eq!(frame_fingerprint(&[1, 2]), frame_fingerprint(&[1, 2]));
        assert_ne!(frame_fingerprint(&[1, 2]), frame_fingerprint(&[2, 1]));
    }

    #[test]
    fn ppm_encoder_writes_rgb_pixels() {
        assert_eq!(
            encode_ppm(&[0xff12_3456], 1, 1),
            b"P6\n1 1\n255\n\x12\x34\x56"
        );
    }
}
