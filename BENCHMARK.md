# Resource benchmark: Tubruk vs VS Code

Measured 2026-12-14 with `scripts/bench_vs_vscode.py`.

## Environment

| | |
|---|---|
| Machine | Apple M1, 8 GB RAM, macOS 27.0.1 |
| Tubruk | 0.1.0, release build (`dist/Tubruk.app`) |
| VS Code | 1.147.0 |
| Test project | Next.js + TypeScript + Tailwind (±290 packages in `node_modules`) |
| Opened file | `app/_components/CommandPalette.tsx` |

## Method

- **Clean profiles for both.**
  - VS Code: fresh `--user-data-dir` and `--extensions-dir`, so only built-in extensions are active.
  - Tubruk: temporary `HOME`. Only the `servers/` folder is linked, so language servers aren't downloaded mid-measurement.
- **Same settings**: minimap off, telemetry off, automatic updates off.
- **VS Code's AI features are disabled** (`chat.disableAIFeatures`). Tubruk doesn't run any agent until a Claude/Codex tab is opened. Without this setting, VS Code runs its own Copilot process.
- **Same folder and file.** The editors run alternately, not at the same time, and the order is reversed every round so the disk cache and machine temperature don't favor either one. Result = median of 3 rounds.
- **Measurement phases**: 25 seconds of startup, then 60 seconds idle.
- **The whole process tree is counted**:
  - VS Code: main, renderer, GPU, utility, extension host, and language servers.
  - Tubruk: main process, language servers, and workers.
- **Processes are grouped by role**: editor core (`core:*`) and language servers (`server:*`).
- **Memory** = phys_footprint, the same number as the "Memory" column in Activity Monitor. It is taken with a single `footprint` call for all pids, so shared memory pages aren't counted twice.
- **CPU** = cumulative CPU time (user + sys) per phase, from `ps`.

**Language server difference.** Tubruk automatically runs the Tailwind and ESLint servers in this project, while a clean VS Code has neither. The fairest number to compare is therefore **core + TypeScript server**, because both editors run the TypeScript server.

## Results (median of 3 rounds)

| Metric | Tubruk | VS Code | Difference |
|---|---:|---:|---|
| Editor core memory | **78 MB** | 723 MB | ~9× less |
| Core + TypeScript server memory | **567 MB** | 1,066 MB | ~1.9× less |
| Memory of all processes | 886 MB | 1,085 MB | Tubruk also runs Tailwind + ESLint |
| RSS of all processes | 712 MB | 1,621 MB | |
| Core CPU time during startup | **2.3 s** | 17.5 s | ~7.5× less |
| Server CPU time during startup | 11.6 s | 6.8 s | Tubruk's servers are heavier |
| Core CPU while idle | 5.4% | 5.1% | about the same |
| Server CPU while idle | 1.8% | 0% | |
| Number of processes | 7 | 11 | |

Values per round for core memory, core + TS, total, idle core CPU, and startup core CPU time:

- Tubruk: (90, 567, 883 MB, 5.4%, 1.9 s), (78, 567, 886 MB, 4.1%, 2.3 s), (78, 579, 891 MB, 6.3%, 2.3 s)
- VS Code: (723, 1066, 1085 MB, 5.1%, 17.5 s), (787, 1090, 1148 MB, 5.3%, 16.8 s), (712, 1049, 1067 MB, 5.0%, 18.0 s)

### Breakdown by role (last round)

| Role | Tubruk: processes / MB / CPU s | VS Code: processes / MB / CPU s |
|---|---|---|
| main | 1 / 85 / 6.1 | 1 / 69 / 2.7 |
| renderer | n/a | 1 / 315 / 10.7 |
| GPU | n/a (in the main process) | 1 / 152 / 2.3 |
| utility + extension host | n/a | 4 / 178 / 5.4 |
| TypeScript server | 4 / 494 / 8.3 | 3 / 337 / 6.6 |
| Tailwind server | 1 / 283 / 3.5 | n/a |
| ESLint server | 1 / 37 / 0.7 | n/a |
| JSON server | n/a | 1 / 18 / 0.2 |

## Findings

See `BENCHMARK_FINDINGS.md` for the investigation of each.

1. **5.4% core CPU while idle is too high** for a native editor that isn't being used; it should be close to 0–1%. Something probably keeps repainting, such as a cursor blink that rebuilds the whole window, an animation, or polling. This is the priority to investigate.
2. **Tubruk's TypeScript server uses more memory**: 494 MB in 4 processes, versus 337 MB in 3 processes for VS Code. Partly because `typescript-language-server` adds an intermediary Node process (~60 MB); its startup CPU time is also longer.
3. **Tailwind and ESLint start automatically** and take about 320 MB. The Tailwind server is run from `PATH` (`/usr/local/bin`), not with Tubruk's bundled Node. Extra servers like these could start later, for example only when a CSS file is opened or when they are needed.

## Limitations

- **Not measured**: usage while typing or scrolling, large files, and time until the window appears (needs the Accessibility permission or input automation).
- **One project only**: a small TypeScript project. Large projects or other languages may give different results.
- **Another Tubruk was running**: one other Tubruk window stayed open during the measurements. Its processes aren't counted, but it still used a little of the machine's CPU.

## Reproducing

```sh
cargo build --release && ./release.sh   # dist/Tubruk.app
python3 scripts/bench_vs_vscode.py --folder <project-folder> --file <relative-file> --runs 3 --out results.json
```

Options: `--settle` (startup seconds, default 25), `--idle` (idle seconds, default 60), `--apps tubruk,vscode`.
