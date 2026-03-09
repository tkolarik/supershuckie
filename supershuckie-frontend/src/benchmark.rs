use crate::SuperShuckieEmulatorType;
use crate::settings::{GameBoyMode, NintendoDSDate};
use serde::Serialize;
use std::fs;
use std::io::{self, Write};
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf, absolute};
use std::time::Instant;
use supershuckie_core::emulator::{EmulatorCore, GameBoyAdvance, GameBoyColor, Model, NintendoDS};
use supershuckie_core::{
    MonotonicTimestampProvider, ReplayPlayerAttachError, SuperShuckieCore, TimestampMicros,
};
use supershuckie_replay_recorder::blake3_hash;
use supershuckie_replay_recorder::replay_file::playback::ReplayFilePlayer;
use supershuckie_replay_recorder::replay_file::{ReplayConsoleType, ReplayHeaderBlake3Hash};

const DEFAULT_GBA_BIOS: &[u8] = include_bytes!("../../bootrom/agb/gba_bios.bin");
const DEFAULT_GB_BIOS: &[u8] = include_bytes!("../../bootrom/dmg/dmg.bin");
const DEFAULT_GBC_BIOS: &[u8] = include_bytes!("../../bootrom/cgb/cgb_boot/cgb_boot_fast.bin");

pub struct BenchmarkConfig {
    pub rom_path: PathBuf,
    pub replay_path: Option<PathBuf>,
    pub save_state_path: Option<PathBuf>,
    pub output_path: PathBuf,
    pub frames: NonZeroU64,
    pub repeat: NonZeroUsize,
    pub nds_jit: bool,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkSource {
    PowerOn,
    SaveState,
    Replay,
}

#[derive(Clone, Debug, Serialize)]
pub struct BenchmarkRunReport {
    pub run_index: usize,
    pub starting_frame: u64,
    pub ending_frame: u64,
    pub executed_frames: u64,
    pub wall_clock_seconds: f64,
    pub average_fps: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BenchmarkAggregate {
    pub repeat: usize,
    pub wall_clock_seconds_mean: f64,
    pub wall_clock_seconds_stdev: f64,
    pub average_fps_mean: f64,
    pub average_fps_stdev: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BenchmarkReport {
    pub rom_path: String,
    pub replay_path: Option<String>,
    pub save_state_path: Option<String>,
    pub output_path: String,
    pub source: BenchmarkSource,
    pub nds_jit: bool,
    pub requested_frames: u64,
    pub repeat: usize,
    pub runs: Vec<BenchmarkRunReport>,
    pub aggregate: BenchmarkAggregate,
}

pub fn run_benchmark_to_file(config: BenchmarkConfig) -> Result<BenchmarkReport, String> {
    if config.replay_path.is_some() && config.save_state_path.is_some() {
        return Err("Replay and save-state inputs are mutually exclusive".to_owned());
    }

    benchmark_log(format_args!("benchmark: resolving ROM path {}", config.rom_path.display()));
    let rom_path = resolve_existing_file(&config.rom_path, "ROM")?;
    benchmark_log(format_args!("benchmark: reading ROM {}", rom_path.display()));
    let rom_data = fs::read(&rom_path)
        .map_err(|e| format!("Failed to read ROM {}: {e}", rom_path.display()))?;

    let replay_path = config
        .replay_path
        .as_ref()
        .map(|path| resolve_existing_file(path, "replay"))
        .transpose()?;
    let save_state_path = config
        .save_state_path
        .as_ref()
        .map(|path| resolve_existing_file(path, "save-state"))
        .transpose()?;

    let output_path = absolute(&config.output_path).map_err(|e| {
        format!(
            "Failed to resolve benchmark output path {}: {e}",
            config.output_path.display()
        )
    })?;
    benchmark_log(format_args!(
        "benchmark: output will be written to {}",
        output_path.display()
    ));

    let replay_data = replay_path
        .as_ref()
        .map(|path| load_replay_data(path))
        .transpose()?;
    let replay_player = replay_data
        .as_ref()
        .map(|data| parse_replay_player(data.as_slice(), replay_path.as_ref().expect("replay path exists")))
        .transpose()?;

    let emulator_type = match replay_player.as_ref() {
        Some(player) => emulator_type_from_replay(player.get_replay_metadata().console_type)?,
        None => emulator_type_from_rom_path(&rom_path, &rom_data)?,
    };

    if emulator_type == SuperShuckieEmulatorType::NintendoDS
        && replay_path.is_some()
        && config.nds_jit
    {
        return Err("Nintendo DS replay benchmarks require JIT to be disabled".to_owned());
    }

    let bios = replay_player
        .as_ref()
        .and_then(|player| builtin_bios_override(player.get_replay_metadata().bios_checksum))
        .unwrap_or_else(|| default_bios_for_emulator(emulator_type));
    let mut runs = Vec::with_capacity(config.repeat.get());

    for run_index in 0..config.repeat.get() {
        benchmark_log(format_args!("benchmark: preparing run {}", run_index + 1));
        let mut core = instantiate_benchmark_core(
            emulator_type,
            rom_data.as_slice(),
            bios.as_slice(),
            config.nds_jit,
        );

        if let Some(replay_data) = replay_data.as_ref() {
            benchmark_log(format_args!("benchmark: attaching replay player"));
            let player = parse_replay_player(
                replay_data.as_slice(),
                replay_path.as_ref().expect("replay path exists"),
            )?;
            core.attach_replay_player(player, false)
                .map_err(format_replay_attach_error)?;
        }

        if let Some(save_state_path) = save_state_path.as_ref() {
            benchmark_log(format_args!(
                "benchmark: loading save-state {}",
                save_state_path.display()
            ));
            let state = fs::read(save_state_path).map_err(|e| {
                format!(
                    "Failed to read save-state {}: {e}",
                    save_state_path.display()
                )
            })?;
            core.load_save_state(state.as_slice());
        }

        let starting_frame = core.total_frames();
        let ending_frame = starting_frame
            .checked_add(config.frames.get())
            .ok_or_else(|| "Requested benchmark frame count overflowed".to_owned())?;

        benchmark_log(format_args!(
            "benchmark: run {} executing {} frame(s) from {} to {}",
            run_index + 1,
            config.frames.get(),
            starting_frame,
            ending_frame
        ));
        let started_at = Instant::now();
        let mut next_progress_log = starting_frame.saturating_add(300);
        while core.total_frames() < ending_frame {
            let before = core.total_frames();
            core.run_unlocked();
            let after = core.total_frames();

            if after > ending_frame {
                return Err(format!(
                    "Benchmark overshot the requested frame boundary (target {ending_frame}, got {after})"
                ));
            }

            if after == before && core.is_replay_playback_finished() {
                return Err(format!(
                    "Replay ended after {} benchmark frame(s), but {} frame(s) were requested",
                    after.saturating_sub(starting_frame),
                    config.frames.get()
                ));
            }

            if after >= next_progress_log || after >= ending_frame {
                benchmark_log(format_args!(
                    "benchmark: run {} progress {}/{} frame(s) ({:.3}s wall)",
                    run_index + 1,
                    after.saturating_sub(starting_frame),
                    config.frames.get(),
                    started_at.elapsed().as_secs_f64()
                ));
                next_progress_log = next_progress_log.saturating_add(300);
            }
        }

        let elapsed_seconds = started_at.elapsed().as_secs_f64().max(1e-9);
        let executed_frames = ending_frame.saturating_sub(starting_frame);
        runs.push(BenchmarkRunReport {
            run_index: run_index + 1,
            starting_frame,
            ending_frame,
            executed_frames,
            wall_clock_seconds: elapsed_seconds,
            average_fps: executed_frames as f64 / elapsed_seconds,
        });
    }

    let aggregate = BenchmarkAggregate {
        repeat: config.repeat.get(),
        wall_clock_seconds_mean: mean(runs.iter().map(|run| run.wall_clock_seconds)),
        wall_clock_seconds_stdev: stdev(runs.iter().map(|run| run.wall_clock_seconds)),
        average_fps_mean: mean(runs.iter().map(|run| run.average_fps)),
        average_fps_stdev: stdev(runs.iter().map(|run| run.average_fps)),
    };

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create benchmark output directory {}: {e}",
                parent.display()
            )
        })?;
    }

    let report = BenchmarkReport {
        rom_path: rom_path.display().to_string(),
        replay_path: replay_path.as_ref().map(|path| path.display().to_string()),
        save_state_path: save_state_path
            .as_ref()
            .map(|path| path.display().to_string()),
        output_path: output_path.display().to_string(),
        source: benchmark_source(replay_path.as_ref(), save_state_path.as_ref()),
        nds_jit: emulator_type == SuperShuckieEmulatorType::NintendoDS && config.nds_jit,
        requested_frames: config.frames.get(),
        repeat: config.repeat.get(),
        runs,
        aggregate,
    };

    let serialized = serde_json::to_vec_pretty(&report)
        .map_err(|e| format!("Failed to serialize benchmark report: {e}"))?;
    benchmark_log(format_args!("benchmark: writing report"));
    fs::write(&output_path, serialized).map_err(|e| {
        format!(
            "Failed to write benchmark report to {}: {e}",
            output_path.display()
        )
    })?;
    benchmark_log(format_args!("benchmark: done"));

    Ok(report)
}

fn benchmark_log(args: std::fmt::Arguments<'_>) {
    let mut stderr = io::stderr().lock();
    let _ = stderr.write_fmt(args);
    let _ = stderr.write_all(b"\n");
    let _ = stderr.flush();
}

fn mean(values: impl Iterator<Item = f64> + Clone) -> f64 {
    let count = values.clone().count();
    if count == 0 {
        return 0.0;
    }
    values.sum::<f64>() / count as f64
}

fn stdev(values: impl Iterator<Item = f64> + Clone) -> f64 {
    let count = values.clone().count();
    if count <= 1 {
        return 0.0;
    }
    let mean = mean(values.clone());
    let variance = values
        .map(|value| {
            let delta = value - mean;
            delta * delta
        })
        .sum::<f64>()
        / count as f64;
    variance.sqrt()
}

fn benchmark_source(
    replay_path: Option<&PathBuf>,
    save_state_path: Option<&PathBuf>,
) -> BenchmarkSource {
    if replay_path.is_some() {
        BenchmarkSource::Replay
    } else if save_state_path.is_some() {
        BenchmarkSource::SaveState
    } else {
        BenchmarkSource::PowerOn
    }
}

fn resolve_existing_file(path: &Path, label: &str) -> Result<PathBuf, String> {
    let resolved = absolute(path)
        .map_err(|e| format!("Failed to resolve {label} path {}: {e}", path.display()))?;
    if !resolved.is_file() {
        return Err(format!("{label} path {} is not a file", resolved.display()));
    }
    Ok(resolved)
}

fn load_replay_data(path: &Path) -> Result<Vec<u8>, String> {
    benchmark_log(format_args!("benchmark: reading replay {}", path.display()));
    fs::read(path).map_err(|e| format!("Failed to read replay {}: {e}", path.display()))
}

fn parse_replay_player(replay_data: &[u8], path: &Path) -> Result<ReplayFilePlayer, String> {
    benchmark_log(format_args!("benchmark: parsing replay"));
    let mut player = ReplayFilePlayer::new(replay_data, false)
        .map_err(|e| format!("Failed to parse replay {}: {e:?}", path.display()))?;
    benchmark_log(format_args!("benchmark: decompressing replay blobs"));
    player.decompress_all_blobs();
    benchmark_log(format_args!("benchmark: replay ready"));
    Ok(player)
}

fn instantiate_benchmark_core(
    emulator_type: SuperShuckieEmulatorType,
    rom_data: &[u8],
    bios: &[u8],
    nds_jit: bool,
) -> SuperShuckieCore {
    benchmark_log(format_args!(
        "benchmark: constructing core for {}",
        emulator_type
    ));
    SuperShuckieCore::new(
        make_core(emulator_type, rom_data, None, bios, nds_jit),
        Box::new(BenchmarkTimestampProvider),
    )
}

fn emulator_type_from_rom_path(
    path: &Path,
    rom_data: &[u8],
) -> Result<SuperShuckieEmulatorType, String> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    Ok(match extension.as_str() {
        "gb" | "gbc" => choose_for_game_boy(rom_data, GameBoyMode::default(), false),
        "gba" => SuperShuckieEmulatorType::GameBoyAdvance,
        "nds" => SuperShuckieEmulatorType::NintendoDS,
        _ => return Err(format!("Unsupported ROM type: {}", path.display())),
    })
}

fn emulator_type_from_replay(
    console_type: ReplayConsoleType,
) -> Result<SuperShuckieEmulatorType, String> {
    Ok(match console_type {
        ReplayConsoleType::GameBoy => SuperShuckieEmulatorType::GameBoy,
        ReplayConsoleType::SuperGameBoy2 => SuperShuckieEmulatorType::GameBoySGB2,
        ReplayConsoleType::GameBoyColor => SuperShuckieEmulatorType::GameBoyColor,
        ReplayConsoleType::GameBoyAdvance => SuperShuckieEmulatorType::GameBoyAdvance,
        ReplayConsoleType::NintendoDS => SuperShuckieEmulatorType::NintendoDS,
        ReplayConsoleType::Unknown => {
            return Err("Replay metadata does not declare a supported console type".to_owned());
        }
    })
}

fn choose_for_game_boy(
    data: &[u8],
    game_boy_mode: GameBoyMode,
    sgb: bool,
) -> SuperShuckieEmulatorType {
    let game_boy = if sgb {
        SuperShuckieEmulatorType::GameBoySGB2
    } else {
        SuperShuckieEmulatorType::GameBoy
    };

    match game_boy_mode {
        GameBoyMode::AlwaysGBC => SuperShuckieEmulatorType::GameBoyColor,
        GameBoyMode::AlwaysGB => game_boy,
        GameBoyMode::GBInGBMode => {
            if data.get(0x143).copied() == Some(0x00) {
                game_boy
            } else {
                SuperShuckieEmulatorType::GameBoyColor
            }
        }
    }
}

fn default_bios_for_emulator(emulator_type: SuperShuckieEmulatorType) -> Vec<u8> {
    match emulator_type {
        SuperShuckieEmulatorType::GameBoy | SuperShuckieEmulatorType::GameBoySGB2 => {
            DEFAULT_GB_BIOS.to_vec()
        }
        SuperShuckieEmulatorType::GameBoyColor => DEFAULT_GBC_BIOS.to_vec(),
        SuperShuckieEmulatorType::GameBoyAdvance | SuperShuckieEmulatorType::NintendoDS => {
            Vec::new()
        }
    }
}

fn builtin_bios_override(hash: ReplayHeaderBlake3Hash) -> Option<Vec<u8>> {
    (hash == blake3_hash(DEFAULT_GBA_BIOS)).then(|| DEFAULT_GBA_BIOS.to_vec())
}

fn make_core(
    emulator_type: SuperShuckieEmulatorType,
    rom_data: &[u8],
    sram: Option<&[u8]>,
    bios: &[u8],
    nds_jit: bool,
) -> Box<dyn EmulatorCore> {
    match emulator_type {
        SuperShuckieEmulatorType::GameBoy => Box::new(GameBoyColor::new_from_rom(
            rom_data,
            bios,
            sram,
            Model::DmgB,
        )),
        SuperShuckieEmulatorType::GameBoySGB2 => Box::new(GameBoyColor::new_from_rom(
            rom_data,
            bios,
            sram,
            Model::Sgb2,
        )),
        SuperShuckieEmulatorType::GameBoyColor => Box::new(GameBoyColor::new_from_rom(
            rom_data,
            bios,
            sram,
            Model::Cgb0,
        )),
        SuperShuckieEmulatorType::GameBoyAdvance => Box::new(GameBoyAdvance::new_from_rom(
            rom_data,
            sram,
            bios,
            Box::new(BenchmarkTimestampProvider),
        )),
        SuperShuckieEmulatorType::NintendoDS => {
            let mut core = Box::new(NintendoDS::new_from_rom(
                rom_data,
                sram,
                Box::new(BenchmarkTimestampProvider),
                nds_jit,
            ));

            let date = NintendoDSDate::default().get_cleaned();
            core.set_date(
                date.year,
                date.month,
                date.day,
                date.hour,
                date.minute,
                date.second,
            );
            core
        }
    }
}

fn format_replay_attach_error(error: ReplayPlayerAttachError) -> String {
    match error {
        ReplayPlayerAttachError::Incompatible { description } => {
            format!("Replay is incompatible with the loaded ROM/core: {description}")
        }
        ReplayPlayerAttachError::MismatchedMetadata { issues } => {
            let mut message = String::from("Replay metadata does not match the loaded ROM/core:");
            for issue in issues {
                message.push_str("\n\n");
                message.push_str(issue.to_string().as_str());
            }
            message
        }
    }
}

struct BenchmarkTimestampProvider;

impl MonotonicTimestampProvider for BenchmarkTimestampProvider {
    fn get_timestamp_microseconds(&mut self) -> TimestampMicros {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gb_mode_prefers_plain_game_boy_when_header_requests_it() {
        let mut rom = vec![0u8; 0x144];
        rom[0x143] = 0x00;

        assert_eq!(
            choose_for_game_boy(rom.as_slice(), GameBoyMode::GBInGBMode, false),
            SuperShuckieEmulatorType::GameBoy
        );
    }

    #[test]
    fn gb_mode_prefers_game_boy_color_for_dual_mode_roms() {
        let mut rom = vec![0u8; 0x144];
        rom[0x143] = 0x80;

        assert_eq!(
            choose_for_game_boy(rom.as_slice(), GameBoyMode::GBInGBMode, false),
            SuperShuckieEmulatorType::GameBoyColor
        );
    }

    #[test]
    fn benchmark_source_tracks_selected_input() {
        assert_eq!(benchmark_source(None, None), BenchmarkSource::PowerOn);
        assert_eq!(
            benchmark_source(Some(&PathBuf::from("demo.replay")), None),
            BenchmarkSource::Replay
        );
        assert_eq!(
            benchmark_source(None, Some(&PathBuf::from("demo.save_state"))),
            BenchmarkSource::SaveState
        );
    }
}
