# Benchmarking

Super Shuckie now includes a headless benchmark executable:

```text
supershuckie-benchmark --rom <path> [--replay <path> | --save-state <path>] [--frames <count>] [--repeat <count>] [--output <path>] [--nds-jit]
```

The benchmark:

- loads the ROM and optional replay/save-state before timing starts
- runs the emulator headlessly with `run_unlocked()` for an exact number of emulated frames
- writes a JSON report with wall-clock time and average FPS

Example:

```text
./build-ninja-m1/supershuckie-benchmark \
  --rom "/Users/thomaskolarik/2ds backup/roms/nds/POKEMON_B2_IREO01_00.trim.nds" \
  --frames 10000 \
  --repeat 5 \
  --output /tmp/pokemon-b2-benchmark.json
```

Recommended workflow:

- Use a short replay for regression testing instead of a full boot sequence.
- Keep a few scenario-specific demos, such as boot-to-title, overworld traversal, and battle/menu-heavy playback.
- Prefer replay or save-state input over power-on benchmarking when you want stable comparisons.
- For Nintendo DS replay benchmarks, keep JIT disabled so playback remains deterministic.

The JSON report includes:

- `requested_frames`
- `repeat`
- `runs[]` with per-run timing and FPS
- `aggregate.wall_clock_seconds_mean`
- `aggregate.wall_clock_seconds_stdev`
- `aggregate.average_fps_mean`
- `aggregate.average_fps_stdev`
