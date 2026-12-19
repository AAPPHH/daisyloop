# daisyloop

[![ci](https://github.com/AAPPHH/daisyloop/actions/workflows/ci.yml/badge.svg)](https://github.com/AAPPHH/daisyloop/actions/workflows/ci.yml)

A Windows daemon with a desktop UI that logs the sensors of a PC with an Aqua Computer D5 NEXT water loop and, when writes are enabled, steers pump and radiator fans with a learned water-temperature model.

![Overview](docs/images/overview.png)

The UI text and user-facing messages are German. Code and documentation are English.

## What it does

- Samples sensors once per second (default `interval_secs = 1.0`) from three sources: LibreHardwareMonitor through a supervised C# sidecar, NVML for the GPU, and the D5 NEXT USB HID reports.
- Stores every sample as Arrow IPC files with an integrity sidecar, rotates them hourly and commits them as Parquet files into an Iceberg table; DuckDB reads them ([docs/lakehouse.md](docs/lakehouse.md)).
- Forecasts the water temperature with a model trained offline (linear per forecast horizon plus a fitted fan and pump response with dead time, `models/model_deploy.json`) and corrects the forecast online with a two-parameter ridge estimator with a fixed prior (`src/correct.rs`). Only water is forecast and planned.
- Plans fan and pump set points so the water stays at or below a user-set target (allowed range 32 to 36 C by default), limited by a rule-based safety bound (`src/bound.rs`). The channels return to the device firmware when the water reading is stale, the water reaches `water_limit` (default 48 C), the model is not loaded or fails at runtime, a write fails, or a channel's rpm does not follow its command (stall); a frozen water reading drives both channels to full duty, and a stale non-water model input keeps the last plan instead.
- Runs each channel in one of two modes, `Pid` (firmware drives) or `Model` (the daemon drives). The daemon's D5 writes are gated by `writes_enabled`, which defaults to `false`. The tools `d5_fan` (with `D5_SEND=YES`) and `d5_abort` write to the device without that gate.
- Shows overview, control, history and sensor views in a Tauri 2 window with a tray icon, connected to the daemon over a local named pipe ([ui/PROTOCOL.md](ui/PROTOCOL.md), protocol v5).

| Control | History |
| --- | --- |
| ![Control](docs/images/control.png) | ![History](docs/images/history.png) |

The screenshots come from the development mock (`ui/web/dev`, `ui/src/bin/mock.rs`), fed with a generated development snapshot.

## Architecture

```mermaid
flowchart LR
    LHM[LHM sidecar, C#] --> D
    NV[NVML] --> D
    HID[D5 NEXT HID] <--> D
    subgraph D[daisyloop daemon, Rust]
        S[Sources] --> H[Hot store and lake]
        S --> M[Water model + ridge correction]
        M --> P[Planner]
        P --> C[Control and safety bounds]
    end
    C --> HID
    D <-->|named pipe| UI[Tauri UI]
    H --> T[Python: history store, metaset, training]
    T -->|model + feature spec JSON| M
    W[Watchdog task] -.restarts.-> D
```

1. `src/sources.rs` and `src/d5.rs` read the sensors. The daemon spawns the sidecar, which updates fast and slow hardware groups at separate intervals.
2. `src/hot.rs` and `src/lake.rs` write Arrow IPC while hot and Iceberg with Parquet when cold. The Iceberg catalog is SQLite.
3. `src/model.rs` loads an exported feature spec and model (`kind: linear` in the shipped `models/model_deploy.json`) and evaluates them through the `tools/model_infer` crate, on the CPU inside the daemon.
4. `src/control.rs` plans set points, `src/bound.rs` and the safety logic limit them, and `src/d5.rs` writes HID reports when `writes_enabled = true`.
5. `src/ipc.rs` serves snapshots, history and commands to the UI on `\\.\pipe\daisyloop`. `src/protocol.rs` holds the message types and is included by the UI crate by path.
6. Python in `python/` builds training data from the stored history, trains and exports the model files that the daemon loads from `models/`.
7. `scripts/watchdog.ps1` runs as a scheduled task and restarts the daemon when it is not running or its heartbeat file is missing.

## Tech stack

- Rust 2021, daemon (`Cargo.toml`): `hidapi`, `nvml-wrapper`, `iceberg` and `iceberg-catalog-sql` 0.10, `arrow-*` and `parquet` 58, `sqlx` (SQLite), `tokio`, `serde`, `toml`, `crc32fast`, `simplelog`, `windows-sys`.
- Rust, `tools/model_infer`: feature-graph interpreter that evaluates linear models and tree ensembles, depends on `serde` and `serde_json` only.
- Rust, `tools/d5_probe`: HID probe plus `d5_fan` and `d5_abort` tools, depends on `hidapi` and `toml`.
- Rust and Tauri 2, `ui/`: desktop shell with tray icon. Front end in plain JavaScript, HTML and CSS under `ui/web`, no JS build step.
- C# on .NET 8, `sidecar/`: LibreHardwareMonitorLib 0.9.6.
- Python 3.12, `python/`: DuckDB, PyArrow, NumPy, pandas, SciPy, scikit-learn, XGBoost, psutil, pytest (`requirements.txt`). Some scripts also import PyTorch and Ray, which `requirements.txt` does not list.
- PowerShell: install, watchdog and autostart scripts in `scripts/`.

## Repository layout

| Path | Purpose |
| --- | --- |
| `src/` | Daemon: sources, hot store, lake, model, correction, planner, control, bounds, IPC. Tests sit in `*_tests.rs` next to the modules. |
| `sidecar/` | C# process that exposes LibreHardwareMonitor readings to the daemon. |
| `ui/` | Tauri UI, web front end in `ui/web`, mock daemon `ui/src/bin/mock.rs`, pipe protocol in `ui/PROTOCOL.md`. |
| `python/` | Step-test runner, history store, metaset, training, export, analysis and pytest tests. |
| `tools/model_infer/` | Inference crate with golden-vector tests. |
| `tools/d5_probe/` | D5 NEXT HID probe, fan set-point tool and abort tool. |
| `models/` | Deployed model and feature spec, golden vectors. |
| `scripts/` | Install, service, watchdog and autostart scripts. |
| `docs/` | Model, lakehouse layout and step-test runbook; index in [docs/README.md](docs/README.md). |
| `snapshot/` | Hardware notes on the D5 control report and iCUE LINK. |

## Getting started

Hardware and OS: Windows and an Aqua Computer D5 NEXT on USB (default VID/PID `0C70:F00E`, set in `src/main.rs`). Without the device the daemon has nothing to read or control. The GPU source uses NVML and therefore needs an NVIDIA GPU. The UI can run without hardware against the mock daemon.

Toolchain: Rust stable with the MSVC target, .NET 8 SDK (`sidecar/build.ps1` installs it if missing), Python 3.12 for the offline part.

Build:

```powershell
cargo build --release
sidecar/build.ps1
cd ui; cargo build --release
```

Run the UI against the mock daemon, no hardware needed:

```powershell
cd ui; cargo run --release --bin daisyloop-mock
cd ui; cargo run --release --bin daisyloop-ui
```

Install daemon, sidecar and watchdog task (elevated PowerShell; copies into the Program Files directory and registers a task running as SYSTEM):

```powershell
scripts/install-service.ps1
```

Test (the same set runs in CI):

```powershell
cargo test --release
cd tools/model_infer; cargo test --release
cd tools/d5_probe; cargo test --release
cd ui; cargo test --release
cd python; pip install -r requirements.txt; python -m pytest
```

Configuration is TOML. With the daemon installed under Program Files, the administrator-owned `config.toml` in the install directory holds the keys in `ADMIN_KEYS` (`src/main.rs`) and a user-level file in the data directory cannot override them; outside that directory the config is read from the data directory.

| Key | Meaning | Default |
| --- | --- | --- |
| `writes_enabled` | Allow HID writes to the D5 NEXT by the daemon. Admin only. | `false` |
| `control`, `ipc_enabled` | Control section and named-pipe server. Admin only. | see `src/main.rs` |
| `data_dir`, `sidecar` | Data location and sidecar path. Admin only. | see `src/main.rs` |
| `interval_secs` | Sampling interval. Admin only. | `1.0` |
| `d5_vid`, `d5_pid`, `d5_usage_page` | Device selection. Admin only. | `0C70`, `F00E`, `FF00` |
| `keep_versions`, `commit_secs`, `wal_max_bytes` | Lake retention, commit interval, hot backlog limit. | `10`, `3600`, 2 GiB |
| `[control] target_min`, `target_max` | Allowed water target range in C. | `32`, `36` |
| `[control] water_limit` | Water temperature at which the firmware takes over, in C. | `48` |
| `[control.fan]`, `[control.pump]` | Per-channel overrides. | see `src/control.rs` |

Retraining on another loop follows [docs/steptest.md](docs/steptest.md): record a supervised step test with `python/steprun.py`, build the store and metaset with `python/metastore.py` and `python/metaset.py`, train with `python/steptrain.py`, and check the exported pair with the golden tests in `tools/model_infer`. `d5_abort` is a standalone tool that returns fan and pump to the firmware PID. Read [SECURITY.md](SECURITY.md) before enabling writes.

## Status and limitations

- Personal prototype, developed and run on one machine and one loop. The shipped model was fitted on that loop and has to be retrained for other hardware.
- ML training runs offline in Python (the shipped model is linear with a grey-box fan and pump response fitted by `python/steptrain.py` with SciPy; XGBoost tree models are supported by the inference crate, PyTorch models were tried and not deployed). Inference runs in the daemon on the CPU through `tools/model_infer`. There is no GPU inference and no inference service.
- Only the D5 NEXT is supported as pump and fan controller.
- The supervised step test has run once on the real machine. The gate refused the fan response once under its old criteria; the gate was then rewritten, so its criteria are post hoc, and it refused twice more under the new gate, both times on criterion 6 (history bias above 1400 rpm 0.1005 K, then 0.111 K, limit 0.10 K). The shipped model was released by owner override after the last refusal, not by passing the gate. The pump response is not identified by the step-test protocol.
- The model forecasts 30 to 120 s ahead. At 120 s the history check gives an RMSE of 0.240 K against 0.398 K for persistence ([docs/steptest.md](docs/steptest.md)).
- Closed-loop behaviour is covered by unit and replay tests (`src/control_tests.rs`, `src/safety_tests.rs`, `src/replay_tests.rs`). `d5_abort` was tested only against a fake HID layer according to `docs/steptest.md`.
- The screenshots are from the mock, not from a live loop. Windows only, no warranty.

## License

AGPL-3.0-or-later, see [LICENSE](LICENSE). Third-party assets keep their own licenses, for example `ui/web/fonts/OFL.txt`.
