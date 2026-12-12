#[cfg(feature = "libnx")]
mod newlib;
// Used by newlib.rs, and tested on the host
#[cfg_attr(not(feature = "libnx"), allow(dead_code))]
mod switch_dirent;
#[cfg(all(
    feature = "libnx",
    not(all(target_arch = "aarch64", target_os = "linux"))
))]
compile_error!("the libnx feature is only for the Switch build (aarch64-unknown-linux-gnu, see .gitlab-ci.yml)");

use std::cell::UnsafeCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::Mutex;

use hyperscanemu_core::{
    CardImage, ControllerButton, ControllerState, Emulator, InputState, CARD_SIZE, DISPLAY_HEIGHT,
    DISPLAY_WIDTH,
};
use hyperscanemu_media::load_disc;

const RETRO_API_VERSION: u32 = 1;
const RETRO_ENVIRONMENT_SET_MESSAGE: u32 = 6;
const RETRO_ENVIRONMENT_SET_PIXEL_FORMAT: u32 = 10;
#[cfg(not(target_os = "emscripten"))]
const RETRO_ENVIRONMENT_GET_LOG_INTERFACE: u32 = 27;
const RETRO_PIXEL_FORMAT_XRGB8888: u32 = 1;
const RETRO_LOG_INFO: u32 = 1;
const RETRO_LOG_WARN: u32 = 2;
const RETRO_LOG_ERROR: u32 = 3;
/// Save-state envelope: 4-byte magic followed by a little-endian format
/// version. Version 1 was used for LLE states.
const SAVE_STATE_MAGIC: [u8; 4] = *b"HSEM";
const LEGACY_SAVE_STATE_FORMAT: u32 = 1;
const SAVE_STATE_FORMAT: u32 = 2;
const SAVE_STATE_HEADER_LEN: usize = SAVE_STATE_MAGIC.len() + std::mem::size_of::<u32>();
const RETRO_REGION_NTSC: u32 = 0;
const RETRO_MEMORY_SAVE_RAM: u32 = 0;
const RETRO_DEVICE_JOYPAD: u32 = 1;
const RETRO_DEVICE_ANALOG: u32 = 5;
const RETRO_DEVICE_INDEX_ANALOG_LEFT: u32 = 0;
const RETRO_DEVICE_ID_ANALOG_X: u32 = 0;
const RETRO_DEVICE_ID_ANALOG_Y: u32 = 1;
const JOYPAD_B: u32 = 0;
const JOYPAD_Y: u32 = 1;
const JOYPAD_SELECT: u32 = 2;
const JOYPAD_START: u32 = 3;
const JOYPAD_UP: u32 = 4;
const JOYPAD_DOWN: u32 = 5;
const JOYPAD_LEFT: u32 = 6;
const JOYPAD_RIGHT: u32 = 7;
const JOYPAD_A: u32 = 8;
const JOYPAD_X: u32 = 9;
const JOYPAD_L: u32 = 10;
const JOYPAD_R: u32 = 11;
const JOYPAD_L2: u32 = 12;
const JOYPAD_R2: u32 = 13;
const JOYPAD_L3: u32 = 14;

type EnvironmentCallback = unsafe extern "C" fn(command: u32, data: *mut c_void) -> bool;
type VideoCallback =
    unsafe extern "C" fn(data: *const c_void, width: u32, height: u32, pitch: usize);
type AudioCallback = unsafe extern "C" fn(left: i16, right: i16);
type AudioBatchCallback = unsafe extern "C" fn(data: *const i16, frames: usize) -> usize;
type InputPollCallback = unsafe extern "C" fn();
type InputStateCallback = unsafe extern "C" fn(port: u32, device: u32, index: u32, id: u32) -> i16;
/// Frontend logging callback.
///
/// libretro declares it C-variadic, but over wasm the callee signature carries
/// a hidden varargs pointer, so calling it from Rust traps with "function
/// signature mismatch". Native builds call it with the message as the format
/// string and no arguments; Emscripten builds log to stderr instead.
#[cfg(not(target_os = "emscripten"))]
type LogCallback = unsafe extern "C" fn(level: u32, format: *const c_char);

/// RETRO_ENVIRONMENT_GET_LOG_INTERFACE payload.
#[cfg(not(target_os = "emscripten"))]
#[repr(C)]
pub struct RetroLogCallback {
    log: Option<LogCallback>,
}

/// RETRO_ENVIRONMENT_SET_MESSAGE payload.
#[repr(C)]
pub struct RetroMessage {
    msg: *const c_char,
    /// Duration in frames.
    frames: u32,
}

#[repr(C)]
pub struct RetroSystemInfo {
    library_name: *const c_char,
    library_version: *const c_char,
    valid_extensions: *const c_char,
    need_fullpath: bool,
    block_extract: bool,
}

#[repr(C)]
pub struct RetroGameGeometry {
    base_width: u32,
    base_height: u32,
    max_width: u32,
    max_height: u32,
    aspect_ratio: f32,
}

#[repr(C)]
pub struct RetroSystemTiming {
    fps: f64,
    sample_rate: f64,
}

#[repr(C)]
pub struct RetroSystemAvInfo {
    geometry: RetroGameGeometry,
    timing: RetroSystemTiming,
}

#[repr(C)]
pub struct RetroGameInfo {
    path: *const c_char,
    data: *const c_void,
    size: usize,
    meta: *const c_char,
}

struct RetroState {
    environment: Option<EnvironmentCallback>,
    video: Option<VideoCallback>,
    audio: Option<AudioCallback>,
    audio_batch: Option<AudioBatchCallback>,
    input_poll: Option<InputPollCallback>,
    input_state: Option<InputStateCallback>,
    emulator: Option<Emulator>,
    published_card: [u8; CARD_SIZE],
    card_button_down: bool,
    stopped: bool,
}

impl RetroState {
    const fn new() -> Self {
        Self {
            environment: None,
            video: None,
            audio: None,
            audio_batch: None,
            input_poll: None,
            input_state: None,
            emulator: None,
            published_card: EMPTY_CARD,
            card_button_down: false,
            stopped: false,
        }
    }
}

const EMPTY_CARD: [u8; CARD_SIZE] = [0; CARD_SIZE];

// Keep save RAM at one address for the lifetime of the loaded content.
struct CardSave(UnsafeCell<[u8; CARD_SIZE]>);

// SAFETY: core accesses are serialized by STATE. The frontend must synchronize
// accesses through retro_get_memory_data with frame and state calls, as with
// other libretro save RAM.
unsafe impl Sync for CardSave {}

impl CardSave {
    fn apply_frontend_save(&self, published: &mut [u8; CARD_SIZE], emulator: &mut Emulator) {
        let bytes = unsafe { self.0.get().read() };
        if bytes == *published {
            return;
        }
        *published = bytes;
        Self::insert(emulator, bytes);
    }

    fn insert(emulator: &mut Emulator, bytes: [u8; CARD_SIZE]) {
        if bytes == EMPTY_CARD {
            emulator.eject_card();
        } else {
            emulator.insert_card(CardImage::from_bytes(&bytes).expect("fixed-size card"));
        }
    }

    fn publish(&self, bytes: [u8; CARD_SIZE]) {
        // Avoid rewriting save RAM during frames that leave the card unchanged.
        if unsafe { self.0.get().read() } != bytes {
            unsafe { self.0.get().write(bytes) };
        }
    }

    fn capture(&self, published: &mut [u8; CARD_SIZE], emulator: &Emulator) {
        // Save RAM keeps the selected card while the virtual reader is empty.
        if let Some(card) = emulator.card() {
            *published = *card.bytes();
            self.publish(*published);
        } else {
            // A frontend can load save RAM just before restoring an empty reader.
            *published = unsafe { self.0.get().read() };
        }
    }
}

static CARD_SAVE: CardSave = CardSave(UnsafeCell::new(EMPTY_CARD));
static STATE: Mutex<RetroState> = Mutex::new(RetroState::new());

/// The frontend log callback lives in its own lock so diagnostics can be
/// emitted while `STATE` is held (for example while validating a save state).
#[cfg(not(target_os = "emscripten"))]
static LOG_CALLBACK: Mutex<Option<LogCallback>> = Mutex::new(None);

fn lock_state() -> std::sync::MutexGuard<'static, RetroState> {
    STATE.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(not(target_os = "emscripten"))]
fn lock_log_callback() -> std::sync::MutexGuard<'static, Option<LogCallback>> {
    LOG_CALLBACK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Write a diagnostic to the frontend's log. Frontends without a log
/// interface simply have nothing to write to.
fn log_message(level: u32, message: &str) {
    // EmulatorJS forwards stderr to the browser console.
    #[cfg(target_os = "emscripten")]
    {
        let _ = level;
        eprintln!("{message}");
    }

    // The message itself is the format string, so percent signs have to be
    // escaped before reaching the frontend's printf.
    #[cfg(not(target_os = "emscripten"))]
    unsafe {
        let Ok(text) = CString::new(message.replace('%', "%%")) else {
            return;
        };
        if let Some(callback) = *lock_log_callback() {
            callback(level, text.as_ptr());
        }
    }
}

fn log_info(message: &str) {
    log_message(RETRO_LOG_INFO, message);
}

fn log_warn(message: &str) {
    log_message(RETRO_LOG_WARN, message);
}

fn log_error(message: &str) {
    log_message(RETRO_LOG_ERROR, message);
}

/// Ask the frontend to show a short on-screen message. The text is mirrored to
/// the log by the callers so headless frontends still see the reason.
fn show_message(message: &str, frames: u32) {
    let Ok(text) = CString::new(message) else {
        return;
    };
    let payload = RetroMessage {
        msg: text.as_ptr(),
        frames,
    };
    let environment = lock_state().environment;
    if let Some(callback) = environment {
        unsafe {
            callback(
                RETRO_ENVIRONMENT_SET_MESSAGE,
                (&payload as *const RetroMessage).cast_mut().cast(),
            );
        }
    }
}

const MISSING_CONTENT_PATH: &str =
    "The frontend passed no content path; this core loads content from a file path only.";

/// Report a failure the user can act on, both on screen and in the log.
fn fail(message: &str) -> bool {
    log_error(message);
    show_message(message, 240);
    false
}

/// Ask the frontend to accept XRGB8888 before any content is read.
fn declare_pixel_format() -> bool {
    let mut format = RETRO_PIXEL_FORMAT_XRGB8888;
    let Some(callback) = lock_state().environment else {
        return false;
    };
    unsafe {
        callback(
            RETRO_ENVIRONMENT_SET_PIXEL_FORMAT,
            (&mut format as *mut u32).cast(),
        )
    }
}

/// Run `body`, turning a panic into `fallback`.
///
/// A panic must never unwind across the C ABI: the frontend is a host process
/// (RetroDroid, RetroArch) that would be torn down with us. Swallowing the
/// panic keeps the session recoverable and leaves a log entry behind.
fn guard<T>(fallback: T, body: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(payload) => {
            let detail = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            log_error(&format!(
                "HyperScanEmu libretro entry point panicked: {detail}"
            ));
            fallback
        }
    }
}

#[no_mangle]
pub extern "C" fn retro_api_version() -> u32 {
    RETRO_API_VERSION
}

#[no_mangle]
pub extern "C" fn retro_set_environment(callback: Option<EnvironmentCallback>) {
    guard((), || lock_state().environment = callback);
}

#[no_mangle]
pub extern "C" fn retro_set_video_refresh(callback: Option<VideoCallback>) {
    guard((), || lock_state().video = callback);
}

#[no_mangle]
pub extern "C" fn retro_set_audio_sample(callback: Option<AudioCallback>) {
    guard((), || lock_state().audio = callback);
}

#[no_mangle]
pub extern "C" fn retro_set_audio_sample_batch(callback: Option<AudioBatchCallback>) {
    guard((), || lock_state().audio_batch = callback);
}

#[no_mangle]
pub extern "C" fn retro_set_input_poll(callback: Option<InputPollCallback>) {
    guard((), || lock_state().input_poll = callback);
}

#[no_mangle]
pub extern "C" fn retro_set_input_state(callback: Option<InputStateCallback>) {
    guard((), || lock_state().input_state = callback);
}

#[no_mangle]
pub extern "C" fn retro_init() {
    guard((), || {
        // The log interface is queried natively only; over wasm the callback is
        // unusable (see `LogCallback`) and stderr carries the message instead.
        #[cfg(not(target_os = "emscripten"))]
        {
            let environment = lock_state().environment;
            let Some(callback) = environment else {
                return;
            };

            let mut log = RetroLogCallback { log: None };
            if unsafe {
                callback(
                    RETRO_ENVIRONMENT_GET_LOG_INTERFACE,
                    (&mut log as *mut RetroLogCallback).cast(),
                )
            } {
                *lock_log_callback() = log.log;
            }
        }

        log_info("HyperScanEmu: core initialised (44100 Hz stereo)");
    });
}

#[no_mangle]
pub extern "C" fn retro_deinit() {
    guard((), || lock_state().emulator = None);
}

#[no_mangle]
/// # Safety
/// `info` must be null or point to writable `RetroSystemInfo` storage.
pub unsafe extern "C" fn retro_get_system_info(info: *mut RetroSystemInfo) {
    guard((), || {
        let Some(info) = info.as_mut() else {
            return;
        };
        *info = RetroSystemInfo {
            library_name: c"HyperScanEmu".as_ptr(),
            library_version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
            valid_extensions: c"bin|cue|zip".as_ptr(),
            need_fullpath: true,
            block_extract: false,
        };
    });
}

#[no_mangle]
/// # Safety
/// `info` must be null or point to writable `RetroSystemAvInfo` storage.
pub unsafe extern "C" fn retro_get_system_av_info(info: *mut RetroSystemAvInfo) {
    guard((), || {
        let Some(info) = info.as_mut() else {
            return;
        };
        *info = RetroSystemAvInfo {
            geometry: RetroGameGeometry {
                base_width: 320,
                base_height: 240,
                max_width: DISPLAY_WIDTH as u32,
                max_height: DISPLAY_HEIGHT as u32,
                aspect_ratio: 4.0 / 3.0,
            },
            timing: RetroSystemTiming {
                fps: 60.0,
                sample_rate: 44_100.0,
            },
        };
    });
}

#[no_mangle]
pub extern "C" fn retro_set_controller_port_device(_port: u32, _device: u32) {
    guard((), || {});
}

#[no_mangle]
pub extern "C" fn retro_reset() {
    guard((), || {
        let mut state = lock_state();
        if let Some(emulator) = &mut state.emulator {
            if let Err(error) = emulator.reset() {
                log_error(&format!("HyperScanEmu: reset failed: {error}"));
            } else {
                state.stopped = false;
            }
        }
    });
}

#[no_mangle]
pub extern "C" fn retro_run() {
    guard((), || {
        let mut state = lock_state();
        if let Some(callback) = state.input_poll {
            unsafe { callback() };
        }
        let input = state
            .input_state
            .map(|callback| unsafe { poll_input(callback) })
            .unwrap_or_default();
        let card_pressed = state
            .input_state
            .is_some_and(|callback| unsafe { callback(0, RETRO_DEVICE_JOYPAD, 0, JOYPAD_L3) != 0 });
        let toggle_card = card_pressed && !state.card_button_down;
        state.card_button_down = card_pressed;
        let video = state.video;
        let audio = state.audio;
        let audio_batch = state.audio_batch;
        let RetroState {
            emulator,
            published_card,
            stopped,
            ..
        } = &mut *state;
        let Some(emulator) = emulator.as_mut().filter(|_| !*stopped) else {
            return;
        };
        CARD_SAVE.apply_frontend_save(published_card, emulator);
        if toggle_card && emulator.eject_card().is_none() {
            CardSave::insert(emulator, *published_card);
        }
        emulator.set_input(input);
        let outcome = emulator.run_frontend_frame();
        CARD_SAVE.capture(published_card, emulator);
        if let Err(error) = outcome {
            *stopped = true;
            drop(state);
            fail(&format!("HyperScan: emulation stopped.\n{error}"));
            return;
        }

        if let Some(callback) = video {
            let (width, height) = emulator.display_size();
            unsafe {
                callback(
                    emulator.framebuffer().as_ptr().cast(),
                    width as u32,
                    height as u32,
                    width * size_of::<u32>(),
                );
            }
        }
        if let Some(callback) = audio_batch {
            let samples = emulator.audio_samples();
            unsafe {
                callback(samples.as_ptr(), samples.len() / 2);
            }
        } else if let Some(callback) = audio {
            for sample in emulator.audio_samples().as_chunks::<2>().0 {
                unsafe { callback(sample[0], sample[1]) };
            }
        }
    });
}

fn write_save_state_header(buffer: &mut [u8]) {
    buffer[..SAVE_STATE_MAGIC.len()].copy_from_slice(&SAVE_STATE_MAGIC);
    buffer[SAVE_STATE_MAGIC.len()..SAVE_STATE_HEADER_LEN]
        .copy_from_slice(&SAVE_STATE_FORMAT.to_le_bytes());
}

/// Validate the envelope and return its version with the core payload. The caller logs the
/// reason so an incompatible state is rejected with a visible warning.
fn read_save_state_payload(data: &[u8]) -> Result<(u32, &[u8]), String> {
    if data.len() < SAVE_STATE_HEADER_LEN {
        return Err("the buffer is shorter than the save-state header".to_owned());
    }
    if data[..SAVE_STATE_MAGIC.len()] != SAVE_STATE_MAGIC {
        return Err("the buffer is not a HyperScanEmu save state".to_owned());
    }
    let version = u32::from_le_bytes(
        data[SAVE_STATE_MAGIC.len()..SAVE_STATE_HEADER_LEN]
            .try_into()
            .unwrap(),
    );
    if !matches!(version, LEGACY_SAVE_STATE_FORMAT | SAVE_STATE_FORMAT) {
        return Err(format!(
            "format version {version} is not supported (this core writes version {SAVE_STATE_FORMAT})"
        ));
    }
    Ok((version, &data[SAVE_STATE_HEADER_LEN..]))
}

#[no_mangle]
pub extern "C" fn retro_serialize_size() -> usize {
    guard(0, || {
        lock_state()
            .emulator
            .as_ref()
            .map_or(0, |emulator| SAVE_STATE_HEADER_LEN + emulator.state_size())
    })
}

#[no_mangle]
pub extern "C" fn retro_serialize(data: *mut c_void, size: usize) -> bool {
    guard(false, || {
        if data.is_null() {
            return false;
        }
        let state = lock_state();
        let Some(emulator) = state.emulator.as_ref() else {
            return false;
        };
        let payload = emulator.serialize();
        let total = SAVE_STATE_HEADER_LEN + payload.len();
        if payload.len() != emulator.state_size() || size < total {
            log_error("HyperScanEmu: the frontend supplied too small a save-state buffer");
            return false;
        }
        // SAFETY: the frontend guarantees `size` writable bytes at `data`.
        let buffer = unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), total) };
        write_save_state_header(buffer);
        buffer[SAVE_STATE_HEADER_LEN..].copy_from_slice(&payload);
        true
    })
}

#[no_mangle]
pub extern "C" fn retro_unserialize(data: *const c_void, size: usize) -> bool {
    guard(false, || {
        if data.is_null() {
            return false;
        }
        // SAFETY: the frontend guarantees `size` readable bytes at `data`.
        let buffer = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) };
        let (version, payload) = match read_save_state_payload(buffer) {
            Ok(payload) => payload,
            Err(reason) => {
                log_warn(&format!("HyperScanEmu: rejecting save state: {reason}"));
                return false;
            }
        };
        let mut state = lock_state();
        let RetroState {
            emulator,
            published_card,
            stopped,
            ..
        } = &mut *state;
        let Some(emulator) = emulator.as_mut() else {
            log_warn("HyperScanEmu: rejecting save state: no content is loaded");
            return false;
        };
        let payload = if version == LEGACY_SAVE_STATE_FORMAT {
            log_warn("HyperScanEmu: rejecting save state: version 1 lacks HLE service state");
            return false;
        } else if payload.len() == Emulator::LEGACY_HLE_STATE_SIZE {
            payload
        } else {
            let Some(payload) = payload.get(..emulator.state_size()) else {
                log_warn("HyperScanEmu: rejecting save state: the payload is truncated");
                return false;
            };
            payload
        };
        match emulator.deserialize(payload) {
            Ok(()) => {
                CARD_SAVE.capture(published_card, emulator);
                *stopped = false;
                log_info("HyperScanEmu: save state restored");
                true
            }
            Err(error) => {
                log_warn(&format!("HyperScanEmu: rejecting save state: {error}"));
                false
            }
        }
    })
}

#[no_mangle]
pub extern "C" fn retro_cheat_reset() {
    guard((), || {});
}

#[no_mangle]
pub extern "C" fn retro_cheat_set(_index: u32, _enabled: bool, _code: *const c_char) {
    guard((), || {});
}

#[no_mangle]
/// # Safety
/// `game` and its path must remain valid for the duration of this call.
pub unsafe extern "C" fn retro_load_game(game: *const RetroGameInfo) -> bool {
    guard(false, || unsafe {
        let Some(game) = game.as_ref() else {
            return fail(MISSING_CONTENT_PATH);
        };
        if game.path.is_null() {
            return fail(MISSING_CONTENT_PATH);
        }
        let Ok(path) = CStr::from_ptr(game.path).to_str() else {
            return fail("HyperScan: the content path is not valid UTF-8.");
        };
        let path = PathBuf::from(path);

        // Declare XRGB8888 before opening the disc so unsupported frontends fail fast.
        if !declare_pixel_format() {
            return fail("HyperScan: this frontend does not support XRGB8888 video.");
        }

        let disc = match load_disc(&path) {
            Ok(disc) => disc,
            Err(error) => {
                return fail(&format!(
                    "HyperScan: failed to load this content.\n{error}\n\n\
                     Supported content: a .bin disc image, a single-track .cue sheet or a .zip package."
                ))
            }
        };

        let mut emulator = Emulator::new_hle();
        emulator.attach_disc(disc);
        if let Err(error) = emulator.boot_hle() {
            return fail(&format!("HyperScan: HLE boot failed.\n{error}"));
        }
        {
            let mut state = lock_state();
            state.published_card = EMPTY_CARD;
            CARD_SAVE.publish(EMPTY_CARD);
            state.emulator = Some(emulator);
            state.stopped = false;
            state.card_button_down = false;
        }
        log_info(&format!("HyperScanEmu: loaded {}", path.display()));
        true
    })
}

#[no_mangle]
pub extern "C" fn retro_load_game_special(
    _game_type: u32,
    _info: *const RetroGameInfo,
    _num_info: usize,
) -> bool {
    guard(false, || false)
}

#[no_mangle]
pub extern "C" fn retro_unload_game() {
    guard((), || lock_state().emulator = None);
}

#[no_mangle]
pub extern "C" fn retro_get_region() -> u32 {
    guard(RETRO_REGION_NTSC, || RETRO_REGION_NTSC)
}

#[no_mangle]
pub extern "C" fn retro_get_memory_data(id: u32) -> *mut c_void {
    guard(ptr::null_mut(), || {
        let state = lock_state();
        if id == RETRO_MEMORY_SAVE_RAM && state.emulator.is_some() {
            CARD_SAVE.0.get().cast()
        } else {
            ptr::null_mut()
        }
    })
}

#[no_mangle]
pub extern "C" fn retro_get_memory_size(id: u32) -> usize {
    guard(0, || {
        if id == RETRO_MEMORY_SAVE_RAM && lock_state().emulator.is_some() {
            CARD_SIZE
        } else {
            0
        }
    })
}

unsafe fn poll_input(callback: InputStateCallback) -> InputState {
    let mut input = InputState::default();
    for port in 0..2 {
        let mut controller = ControllerState::default();
        for (id, button) in [
            (JOYPAD_X, ControllerButton::Blue),
            (JOYPAD_START, ControllerButton::Start),
            (JOYPAD_SELECT, ControllerButton::Select),
            (JOYPAD_L, ControllerButton::LeftShoulder),
            (JOYPAD_R, ControllerButton::RightShoulder),
            (JOYPAD_L2, ControllerButton::LeftTrigger),
            (JOYPAD_R2, ControllerButton::RightTrigger),
            (JOYPAD_Y, ControllerButton::Yellow),
            (JOYPAD_B, ControllerButton::Red),
            (JOYPAD_A, ControllerButton::Green),
        ] {
            controller.set_button(button, callback(port, RETRO_DEVICE_JOYPAD, 0, id) != 0);
        }
        let analog_x = callback(
            port,
            RETRO_DEVICE_ANALOG,
            RETRO_DEVICE_INDEX_ANALOG_LEFT,
            RETRO_DEVICE_ID_ANALOG_X,
        );
        let analog_y = callback(
            port,
            RETRO_DEVICE_ANALOG,
            RETRO_DEVICE_INDEX_ANALOG_LEFT,
            RETRO_DEVICE_ID_ANALOG_Y,
        );
        let left = callback(port, RETRO_DEVICE_JOYPAD, 0, JOYPAD_LEFT) != 0;
        let right = callback(port, RETRO_DEVICE_JOYPAD, 0, JOYPAD_RIGHT) != 0;
        let up = callback(port, RETRO_DEVICE_JOYPAD, 0, JOYPAD_UP) != 0;
        let down = callback(port, RETRO_DEVICE_JOYPAD, 0, JOYPAD_DOWN) != 0;
        controller.analog_x = if analog_x == 0 {
            dpad_axis(right, left)
        } else {
            analog_to_u8(analog_x)
        };
        controller.analog_y = if analog_y == 0 {
            dpad_axis(down, up)
        } else {
            analog_to_u8(analog_y)
        };
        input.controllers[port as usize] = controller;
    }
    input
}

/// The HyperScan controller reports analog axes, but keyboards and touch
/// controls only produce RetroPad directions. Fold a held direction into the
/// axis when no analog stick is active.
fn dpad_axis(negative: bool, positive: bool) -> u8 {
    match (negative, positive) {
        (true, false) => 0,
        (false, true) => u8::MAX,
        _ => 0x7f,
    }
}

fn analog_to_u8(value: i16) -> u8 {
    // RetroPad axes increase to the right and down; HyperScan axes increase left and up.
    ((32_767 - i32::from(value)) * 255 / 65_535) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_supported_api_version() {
        assert_eq!(retro_api_version(), RETRO_API_VERSION);
    }

    #[test]
    fn save_state_envelope_rejects_other_versions() {
        let mut buffer = [0_u8; SAVE_STATE_HEADER_LEN + 3];
        buffer[SAVE_STATE_HEADER_LEN..].copy_from_slice(&[1, 2, 3]);
        write_save_state_header(&mut buffer);
        assert_eq!(
            read_save_state_payload(&buffer).unwrap(),
            (SAVE_STATE_FORMAT, &[1_u8, 2, 3][..]),
            "a freshly written envelope must be accepted"
        );

        buffer[SAVE_STATE_MAGIC.len()] = LEGACY_SAVE_STATE_FORMAT as u8;
        assert_eq!(
            read_save_state_payload(&buffer).unwrap(),
            (LEGACY_SAVE_STATE_FORMAT, &[1_u8, 2, 3][..])
        );
        buffer[SAVE_STATE_MAGIC.len()] = 0xFF;
        assert!(
            read_save_state_payload(&buffer).is_err(),
            "a state from another format version must be rejected"
        );

        let truncated = [0_u8; SAVE_STATE_HEADER_LEN - 1];
        assert!(
            read_save_state_payload(&truncated).is_err(),
            "a buffer shorter than the envelope must be rejected"
        );
    }

    #[test]
    fn abi_round_trip_rejects_unknown_versions() {
        let mut emulator = Emulator::new_hle();
        let core_size = emulator.state_size();
        let card = [0x17; CARD_SIZE];
        emulator.insert_card(CardImage::from_bytes(&card).unwrap());
        {
            let mut state = lock_state();
            CARD_SAVE.capture(&mut state.published_card, &emulator);
            state.emulator = Some(emulator);
        }

        let size = retro_serialize_size();
        assert_eq!(size, SAVE_STATE_HEADER_LEN + core_size);
        let mut buffer = vec![0_u8; size];
        assert!(retro_serialize(buffer.as_mut_ptr().cast(), size));
        assert_eq!(&buffer[..SAVE_STATE_MAGIC.len()], b"HSEM");

        let mut incompatible = buffer.clone();
        incompatible[SAVE_STATE_MAGIC.len()] = LEGACY_SAVE_STATE_FORMAT as u8;
        assert!(!retro_unserialize(
            incompatible.as_ptr().cast(),
            incompatible.len()
        ));

        let mut from_the_future = buffer.clone();
        from_the_future[SAVE_STATE_MAGIC.len()] = SAVE_STATE_FORMAT as u8 + 1;
        assert!(!retro_unserialize(
            from_the_future.as_ptr().cast(),
            from_the_future.len()
        ));

        let save_ram = retro_get_memory_data(RETRO_MEMORY_SAVE_RAM).cast::<[u8; CARD_SIZE]>();
        assert_eq!(retro_get_memory_size(RETRO_MEMORY_SAVE_RAM), CARD_SIZE);
        assert_eq!(save_ram, CARD_SAVE.0.get());
        assert_eq!(unsafe { CARD_SAVE.0.get().read() }, card);
        let replacement = [0x31; CARD_SIZE];
        unsafe { CARD_SAVE.0.get().write(replacement) };
        {
            let mut state = lock_state();
            let RetroState {
                emulator,
                published_card,
                ..
            } = &mut *state;
            let emulator = emulator.as_mut().unwrap();
            CARD_SAVE.apply_frontend_save(published_card, emulator);
            assert_eq!(emulator.card().unwrap().bytes(), &replacement);
            emulator.eject_card();
            *published_card = EMPTY_CARD;
            CARD_SAVE.capture(published_card, emulator);
            assert_eq!(*published_card, replacement);
            assert_eq!(unsafe { CARD_SAVE.0.get().read() }, replacement);
            CardSave::insert(emulator, *published_card);
            assert_eq!(emulator.card().unwrap().bytes(), &replacement);
        }
        assert!(retro_unserialize(buffer.as_ptr().cast(), buffer.len()));
        assert_eq!(
            retro_get_memory_data(RETRO_MEMORY_SAVE_RAM),
            save_ram.cast()
        );
        assert_eq!(unsafe { CARD_SAVE.0.get().read() }, card);

        let mut padded = vec![0xff; size + 64];
        assert!(retro_serialize(padded.as_mut_ptr().cast(), padded.len()));
        assert!(retro_unserialize(padded.as_ptr().cast(), padded.len()));
        assert!(!retro_unserialize(padded.as_ptr().cast(), size - 1));
        retro_unload_game();
        assert!(retro_get_memory_data(RETRO_MEMORY_SAVE_RAM).is_null());
        assert_eq!(retro_get_memory_size(RETRO_MEMORY_SAVE_RAM), 0);
    }

    #[test]
    fn panics_are_contained_at_the_c_abi_boundary() {
        let recovered = guard(false, || -> bool { panic!("boom") });

        assert!(
            !recovered,
            "a panicking entry point must return its fallback"
        );
    }

    #[test]
    fn analog_range_maps_to_controller_bytes() {
        assert_eq!(analog_to_u8(i16::MIN), 255);
        assert_eq!(analog_to_u8(0), 127);
        assert_eq!(analog_to_u8(i16::MAX), 0);
    }

    #[test]
    fn dpad_and_stick_follow_the_hyperscan_axes() {
        unsafe extern "C" fn dpad(port: u32, device: u32, _: u32, id: u32) -> i16 {
            i16::from(
                device == RETRO_DEVICE_JOYPAD
                    && matches!(
                        (port, id),
                        (0, JOYPAD_UP | JOYPAD_LEFT) | (1, JOYPAD_DOWN | JOYPAD_RIGHT)
                    ),
            )
        }

        unsafe extern "C" fn stick(port: u32, device: u32, _: u32, id: u32) -> i16 {
            match (port, device, id) {
                (0, RETRO_DEVICE_ANALOG, RETRO_DEVICE_ID_ANALOG_X | RETRO_DEVICE_ID_ANALOG_Y) => {
                    i16::MIN
                }
                (1, RETRO_DEVICE_ANALOG, RETRO_DEVICE_ID_ANALOG_X | RETRO_DEVICE_ID_ANALOG_Y) => {
                    i16::MAX
                }
                (0, RETRO_DEVICE_JOYPAD, JOYPAD_DOWN) => 1,
                (1, RETRO_DEVICE_JOYPAD, JOYPAD_UP) => 1,
                _ => 0,
            }
        }

        for source in [dpad as InputStateCallback, stick] {
            let input = unsafe { poll_input(source) };
            assert_eq!(input.controllers[0].analog_y, u8::MAX);
            assert_eq!(input.controllers[1].analog_y, 0);
            assert_eq!(input.controllers[0].analog_x, u8::MAX);
            assert_eq!(input.controllers[1].analog_x, 0);
        }
    }

    #[test]
    fn dpad_directions_fill_centered_axes() {
        assert_eq!(dpad_axis(true, false), 0);
        assert_eq!(dpad_axis(false, true), u8::MAX);
        assert_eq!(dpad_axis(false, false), 0x7f);
        assert_eq!(dpad_axis(true, true), 0x7f);
    }

    #[test]
    fn system_info_declares_raw_track_loading() {
        let mut info = RetroSystemInfo {
            library_name: ptr::null(),
            library_version: ptr::null(),
            valid_extensions: ptr::null(),
            need_fullpath: false,
            block_extract: true,
        };
        unsafe { retro_get_system_info(&mut info) };

        assert!(info.need_fullpath);
        assert!(!info.block_extract);
        assert_eq!(
            unsafe { CStr::from_ptr(info.valid_extensions) }
                .to_str()
                .unwrap(),
            "bin|cue|zip"
        );
    }
}
