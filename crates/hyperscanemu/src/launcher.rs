//! GUI launcher used when `hyperscan-emu` is started without command-line
//! arguments.
//!
//! Any argument (including `--help`, `--version`, a media path, or a headless
//! flag) keeps the existing CLI path untouched. Only the bare executable opens
//! the shared [`emu_shell`] window, which spawns this same executable with
//! explicit CLI arguments.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::CommandFactory;
use emu_shell::{ArgCategory, ArgSpec, FirmwareState, LaunchRequest, LauncherSpec, SystemDirMode};

/// Open the launcher window.
pub fn run() -> anyhow::Result<()> {
    emu_shell::run(launcher_spec()).map_err(anyhow::Error::msg)
}

fn launcher_spec() -> LauncherSpec {
    LauncherSpec {
        app_id: "hyperscanemu",
        window_title: "HyperScanEmu 启动器".to_string(),
        heading: "HyperScanEmu 启动器".to_string(),
        intro: "选择游戏光盘后启动。命令行用法保持不变：hyperscan-emu --help。".to_string(),
        models: Vec::new(),
        default_model: None,
        system_dir_mode: SystemDirMode::Optional,
        default_system_dir: PathBuf::new(),
        system_dir_label: "固件目录（可选）".to_string(),
        firmware_hint: "常规游戏播放使用 HLE，无需固件；仅 --lle-boot / --trace 诊断需要固件，\
                        放在 <固件目录>/hyperscanemu/ 下（spg290.bin、hyperscan.bin）。\
                        留空则使用 CLI 默认目录 system；也可把目录直接拖进窗口。"
            .to_string(),
        game_label: "游戏光盘 (.cue)".to_string(),
        game_extensions: vec!["bin".to_string(), "cue".to_string(), "zip".to_string()],
        allow_launch_without_game: false,
        game_accepts_directory: false,
        args: cli_arg_specs(),
        firmware_check: firmware_state,
        build_args,
    }
}

struct ArgMeta {
    help: &'static str,
    value_hint: Option<&'static str>,
    category: ArgCategory,
}

fn arg_meta(long: &str) -> Option<ArgMeta> {
    let (help, value_hint, category) = match long {
        "system-dir" => (
            "由顶部「固件目录（可选）」设置",
            Some("目录"),
            ArgCategory::Managed,
        ),
        "lle-boot" => (
            "运行原始固件进行诊断对比（需固件）",
            None,
            ArgCategory::Interactive,
        ),
        "card" => (
            "启动时插入的 120 字节 RFID 卡镜像",
            Some("卡镜像路径"),
            ArgCategory::Interactive,
        ),
        "scale" => (
            "初始整数窗口缩放倍数（1–8）",
            Some("1–8"),
            ArgCategory::Interactive,
        ),
        "fullscreen" => ("打开无边框桌面尺寸窗口", None, ArgCategory::Interactive),
        "volume" => (
            "主机音量百分比（0–100，0 表示静音）",
            Some("0–100"),
            ArgCategory::Interactive,
        ),
        "headless" => ("无窗口、无音频设备运行", None, ArgCategory::Batch),
        "frames" => (
            "无界面模式下运行的帧数（至少 1）",
            Some("帧数"),
            ArgCategory::Batch,
        ),
        "screenshot" => (
            "运行指定帧数后保存原生分辨率 PNG 并退出",
            Some("PNG 路径"),
            ArgCategory::Batch,
        ),
        "screenshot-frames" => (
            "截图前运行的帧数（至少 1）",
            Some("帧数"),
            ArgCategory::Batch,
        ),
        "output" => (
            "将最终无界面帧写为二进制 PPM",
            Some("PPM 路径"),
            ArgCategory::Batch,
        ),
        "inspect" => ("校验光盘镜像后退出", None, ArgCategory::Batch),
        "trace" => (
            "执行有界的固件指令跟踪（无需光盘，需固件）",
            Some("步数"),
            ArgCategory::Batch,
        ),
        _ => return None,
    };
    Some(ArgMeta {
        help,
        value_hint,
        category,
    })
}

/// Build the launcher's option list from the real CLI definition so the
/// picker, autocomplete and validation never drift from `hyperscan-emu --help`.
fn cli_arg_specs() -> Vec<ArgSpec> {
    let command = crate::cli::Cli::command();
    let mut specs = Vec::new();
    for arg in command.get_arguments() {
        let id = arg.get_id().as_str();
        if arg.is_positional() || arg.is_hide_set() || matches!(id, "help" | "version") {
            continue;
        }
        let Some(long) = arg.get_long() else {
            continue;
        };
        let meta = arg_meta(long);
        let takes_value = arg.get_action().takes_values();
        let category = meta
            .as_ref()
            .map(|meta| meta.category)
            .unwrap_or(ArgCategory::Interactive);
        let value_name = if takes_value {
            Some(
                meta.as_ref()
                    .and_then(|meta| meta.value_hint)
                    .map(str::to_string)
                    .or_else(|| {
                        arg.get_value_names()
                            .and_then(|names| names.first())
                            .map(|name| name.to_string())
                    })
                    .unwrap_or_else(|| id.to_ascii_uppercase()),
            )
        } else {
            None
        };
        let choices = arg
            .get_possible_values()
            .into_iter()
            .filter(|value| !value.is_hide_set())
            .map(|value| value.get_name().to_string())
            .collect();
        let default = arg
            .get_default_values()
            .first()
            .map(|value| value.to_string_lossy().into_owned())
            .filter(|value| !value.is_empty());
        let help = meta
            .as_ref()
            .map(|meta| meta.help.to_string())
            .or_else(|| arg.get_help().map(|help| help.to_string()))
            .unwrap_or_default();
        let multiple = matches!(
            arg.get_action(),
            clap::ArgAction::Append | clap::ArgAction::Count
        );
        specs.push(ArgSpec {
            long: long.to_string(),
            short: arg.get_short(),
            takes_value,
            value_name,
            choices,
            default,
            multiple,
            help,
            category,
        });
    }
    specs
}

fn firmware_state(_model_id: &str, _system_dir: &Path) -> FirmwareState {
    FirmwareState::NotRequired
}

fn build_args(request: &LaunchRequest) -> Vec<OsString> {
    let mut args = Vec::new();
    if let Some(game) = &request.game_file {
        args.push(game.as_os_str().to_os_string());
    }
    if !request.system_dir.as_os_str().is_empty() {
        args.push(OsString::from("--system-dir"));
        args.push(request.system_dir.as_os_str().to_os_string());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_args_omits_system_dir_when_empty() {
        let request = LaunchRequest {
            model: None,
            system_dir: PathBuf::new(),
            game_file: Some(PathBuf::from("D:/games/demo.cue")),
            firmware_only: false,
        };
        assert_eq!(
            build_args(&request),
            vec![OsString::from("D:/games/demo.cue")]
        );
    }

    #[test]
    fn build_args_includes_optional_system_dir() {
        let request = LaunchRequest {
            model: None,
            system_dir: PathBuf::from("D:/emu/system"),
            game_file: Some(PathBuf::from("D:/games/demo.zip")),
            firmware_only: false,
        };
        assert_eq!(
            build_args(&request),
            vec![
                OsString::from("D:/games/demo.zip"),
                OsString::from("--system-dir"),
                OsString::from("D:/emu/system"),
            ]
        );
    }

    #[test]
    fn arg_specs_cover_every_cli_option() {
        let specs = cli_arg_specs();
        let mut cli_longs: Vec<String> = crate::cli::Cli::command()
            .get_arguments()
            .filter(|arg| !arg.is_positional() && !arg.is_hide_set())
            .filter_map(|arg| arg.get_long().map(str::to_string))
            .filter(|long| long != "help" && long != "version")
            .collect();
        cli_longs.sort();
        let mut spec_longs: Vec<String> = specs.iter().map(|spec| spec.long.clone()).collect();
        spec_longs.sort();
        assert_eq!(spec_longs, cli_longs);

        let scale = specs
            .iter()
            .find(|spec| spec.long == "scale")
            .expect("--scale missing");
        assert_eq!(scale.short, Some('s'));
        assert_eq!(scale.value_name.as_deref(), Some("1–8"));
        assert_eq!(scale.default.as_deref(), Some("1"));
        assert_eq!(scale.category, ArgCategory::Interactive);

        let system_dir = specs
            .iter()
            .find(|spec| spec.long == "system-dir")
            .expect("--system-dir missing");
        assert_eq!(system_dir.category, ArgCategory::Managed);
        assert_eq!(system_dir.default.as_deref(), Some("system"));

        let screenshot = specs
            .iter()
            .find(|spec| spec.long == "screenshot")
            .expect("--screenshot missing");
        assert_eq!(screenshot.short, Some('S'));
        assert_eq!(screenshot.category, ArgCategory::Batch);

        let inspect = specs
            .iter()
            .find(|spec| spec.long == "inspect")
            .expect("--inspect missing");
        assert_eq!(inspect.category, ArgCategory::Batch);

        let trace = specs
            .iter()
            .find(|spec| spec.long == "trace")
            .expect("--trace missing");
        assert_eq!(trace.category, ArgCategory::Batch);

        let card = specs
            .iter()
            .find(|spec| spec.long == "card")
            .expect("--card missing");
        assert_eq!(card.category, ArgCategory::Interactive);
    }

    #[test]
    fn launcher_spec_has_optional_system_dir_and_no_models() {
        let spec = launcher_spec();
        assert_eq!(spec.app_id, "hyperscanemu");
        assert_eq!(spec.system_dir_mode, SystemDirMode::Optional);
        assert_eq!(spec.default_system_dir, PathBuf::new());
        assert!(spec.models.is_empty());
        assert_eq!(spec.default_model, None);
        assert!(!spec.allow_launch_without_game);
        assert!(!spec.game_accepts_directory);
        assert_eq!(
            spec.game_extensions,
            ["bin", "cue", "zip"].map(str::to_string).to_vec()
        );
        assert_eq!(
            firmware_state("any", Path::new("missing-system")),
            FirmwareState::NotRequired
        );
    }
}
