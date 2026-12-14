#!/usr/bin/env python3
"""Fairly compare resource usage of Tubruk vs VS Code (macOS).

Fairness rules:
- Both are release builds with clean profiles (VS Code: fresh --user-data-dir/--extensions-dir, built-in
  extensions only; Tubruk: temporary HOME, only the servers/ folder is linked so language servers
  aren't downloaded mid-measurement).
- Same folder and file, run alternately (not at the same time), several rounds.
- The whole process tree is measured (VS Code: renderer, GPU, extension host, tsserver, ...;
  Tubruk: main process, language servers, Lottie workers), split into editor core vs language servers.
- Memory = phys_footprint (the "Memory" column in Activity Monitor), summed by one `footprint`
  call for all pids (shared pages aren't counted twice). RSS is recorded too.
- CPU = cumulative CPU time (user+sys) per phase, from `ps`.

Usage:
  python3 scripts/bench_vs_vscode.py --folder ~/Projects/nextjs/qorra \
      --file app/_components/CommandPalette.tsx --runs 3
"""
import argparse, json, os, re, shutil, signal, subprocess, sys, tempfile, time
from pathlib import Path

VSCODE = "/Applications/Visual Studio Code.app/Contents/MacOS/Code"
TUBRUK = str(Path(__file__).resolve().parent.parent / "dist/Tubruk.app/Contents/MacOS/tubruk")
REAL_TUBRUK_CFG = Path.home() / "Library/Application Support/tubruk"

# Role of each process. Anything but "server:*" counts as editor core (VS Code: main, renderer, GPU,
# utility, extension host; Tubruk: main process + workers). Servers are split by name so that
# only servers run by both editors can be compared (see COMMON).
ROLES = [
    (r"tsserver", "server:typescript"),
    (r"typescript-language-server|vtsls", "server:typescript"),
    (r"tailwind", "server:tailwind"),
    (r"eslint", "server:eslint"),
    (r"jsonServer|json-language-server", "server:json"),
    (r"cssServer|css-language-server", "server:css"),
    (r"htmlServer|html-language-server", "server:html"),
    (r"markdown-language|markdownServer", "server:markdown"),
    (r"typingsInstaller", "server:typescript"),
    (r"copilot", "ai:copilot"),
    (r"--type=renderer|\(Renderer\)", "core:renderer"),
    (r"--type=gpu", "core:gpu"),
    (r"extensionHost|--utility-sub-type=node.mojom.NodeService", "core:node-utility"),
    (r"--type=utility", "core:utility"),
    (r"--lottie-worker", "core:lottie"),
]


def role(cmd):
    for pat, name in ROLES:
        if re.search(pat, cmd, re.I):
            return name
    return "core:main" if not re.search(r"\bnode\b", cmd) else "server:other"


def ps_table():
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,rss=,time=,command="],
                         capture_output=True, text=True).stdout
    rows = {}
    for line in out.splitlines():
        parts = line.split(None, 4)
        if len(parts) < 5:
            continue
        pid, ppid, rss, t, cmd = parts
        rows[int(pid)] = dict(ppid=int(ppid), rss_kb=int(rss), cpu_s=parse_time(t), cmd=cmd)
    return rows


def parse_time(t):
    # macOS ps format: [dd-]mm:ss.cc or hh:mm:ss
    days = 0
    if "-" in t:
        d, t = t.split("-", 1)
        days = int(d)
    secs = 0.0
    for part in t.split(":"):
        secs = secs * 60 + float(part)
    return days * 86400 + secs


def tree(root, rows):
    pids, stack = [], [root]
    while stack:
        p = stack.pop()
        if p in rows:
            pids.append(p)
            stack.extend(c for c, r in rows.items() if r["ppid"] == p)
    return pids


def footprint_mb(pids):
    if not pids:
        return 0.0
    args = ["footprint"]
    for p in pids:
        args += ["-p", str(p)]
    out = subprocess.run(args, capture_output=True, text=True).stdout
    # With several pids there is a combined summary line; take the largest Footprint.
    vals = [to_mb(n, u) for n, u in re.findall(r"Footprint:\s*([\d.]+)\s*([KMG]?B)", out)]
    return max(vals) if vals else 0.0


def to_mb(n, unit):
    n = float(n)
    return {"B": n / 1e6, "KB": n / 1e3, "MB": n, "GB": n * 1e3}[unit]


def snapshot(root):
    rows = ps_table()
    pids = tree(root, rows)
    roles = {p: role(rows[p]["cmd"]) for p in pids}
    core = [p for p in pids if roles[p].startswith("core:")]
    ls = [p for p in pids if roles[p].startswith("server:")]
    common = [p for p in ls if roles[p] in COMMON]
    groups = {}
    for p in pids:
        groups.setdefault(roles[p], []).append(p)
    return dict(
        core_plus_common_mb=footprint_mb(core + common),
        groups={g: dict(n=len(ps), mb=footprint_mb(ps), cpu_s=sum(rows[q]["cpu_s"] for q in ps))
                for g, ps in groups.items()},
        procs=len(pids),
        core_mb=footprint_mb(core),
        ls_mb=footprint_mb(ls),
        total_mb=footprint_mb(pids),
        rss_mb=sum(rows[p]["rss_kb"] for p in pids) / 1024,
        cpu_core_s=sum(rows[p]["cpu_s"] for p in core),
        cpu_ls_s=sum(rows[p]["cpu_s"] for p in ls),
        detail=[(p, roles[p], round(rows[p]["rss_kb"] / 1024), rows[p]["cmd"][:300]) for p in pids],
    )


def launch(app, folder, file, tmp):
    env = dict(os.environ)
    if app == "vscode":
        cmd = [VSCODE, "--user-data-dir", str(tmp / "data"), "--extensions-dir", str(tmp / "ext"),
               "--disable-workspace-trust", "--skip-release-notes", "--skip-welcome",
               "--new-window", str(folder), str(folder / file)]
        # Same settings as Tubruk, minimap off (see SETTINGS below).
        user = tmp / "data/User"
        user.mkdir(parents=True, exist_ok=True)
        (user / "settings.json").write_text(json.dumps(SETTINGS))
    else:
        home = tmp / "home"
        cfg = home / "Library/Application Support/tubruk"
        cfg.mkdir(parents=True, exist_ok=True)
        if (REAL_TUBRUK_CFG / "servers").exists():
            (cfg / "servers").symlink_to(REAL_TUBRUK_CFG / "servers")
        for f in ("login-path",):
            if (REAL_TUBRUK_CFG / f).exists():
                shutil.copy(REAL_TUBRUK_CFG / f, cfg / f)
        (cfg / "settings.json").write_text(json.dumps(SETTINGS))
        env["HOME"] = str(home)
        # Folder = project, file = tab (same as the VS Code arguments above).
        cmd = [TUBRUK, str(folder), str(folder / file)]
    return subprocess.Popen(cmd, cwd=folder, env=env, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, start_new_session=True)


SETTINGS = {
    "editor.minimap.enabled": False,
    "telemetry.telemetryLevel": "off",
    "update.mode": "none",
    "extensions.autoCheckUpdates": False,
    "workbench.startupEditor": "none",
    # Tubruk runs no AI agent until a Claude/Codex tab is opened; match that.
    "chat.disableAIFeatures": True,
    "chat.commandCenter.enabled": False,
}
COMMON = {"server:typescript"}


def run_once(app, folder, file, settle, idle):
    tmp = Path(tempfile.mkdtemp(prefix=f"bench-{app}-"))
    t0 = time.time()
    proc = launch(app, folder, file, tmp)
    try:
        time.sleep(settle)
        a = snapshot(proc.pid)
        time.sleep(idle)
        b = snapshot(proc.pid)
        return dict(
            startup_cpu_core_s=a["cpu_core_s"], startup_cpu_ls_s=a["cpu_ls_s"],
            idle_cpu_core_pct=100 * (b["cpu_core_s"] - a["cpu_core_s"]) / idle,
            idle_cpu_ls_pct=100 * (b["cpu_ls_s"] - a["cpu_ls_s"]) / idle,
            core_plus_common_mb=b["core_plus_common_mb"], groups=b["groups"],
            core_mb=b["core_mb"], ls_mb=b["ls_mb"], total_mb=b["total_mb"], rss_mb=b["rss_mb"],
            procs=b["procs"], detail=b["detail"], wall=time.time() - t0)
    finally:
        stop(proc)
        shutil.rmtree(tmp, ignore_errors=True)


def stop(proc):
    rows = ps_table()
    pids = tree(proc.pid, rows)
    for p in reversed(pids):
        try:
            os.kill(p, signal.SIGTERM)
        except ProcessLookupError:
            pass
    time.sleep(3)
    for p in tree(proc.pid, ps_table()):
        try:
            os.kill(p, signal.SIGKILL)
        except ProcessLookupError:
            pass


def median(xs):
    xs = sorted(xs)
    n = len(xs)
    return xs[n // 2] if n % 2 else (xs[n // 2 - 1] + xs[n // 2]) / 2


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--folder", type=Path, required=True)
    ap.add_argument("--file", required=True)
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--settle", type=float, default=25, help="seconds to wait for startup + LS ready")
    ap.add_argument("--idle", type=float, default=60, help="seconds of idle measurement")
    ap.add_argument("--apps", default="tubruk,vscode")
    ap.add_argument("--out", type=Path)
    args = ap.parse_args()
    folder = args.folder.expanduser().resolve()

    results = {a: [] for a in args.apps.split(",")}
    for i in range(args.runs):
        # Alternate the order so disk cache/thermal effects don't favor either.
        order = list(results) if i % 2 == 0 else list(reversed(list(results)))
        for app in order:
            print(f"[run {i + 1}/{args.runs}] {app} ...", file=sys.stderr, flush=True)
            results[app].append(run_once(app, folder, args.file, args.settle, args.idle))
            time.sleep(5)

    keys = ["core_mb", "core_plus_common_mb", "ls_mb", "total_mb", "rss_mb", "procs",
            "startup_cpu_core_s", "startup_cpu_ls_s", "idle_cpu_core_pct", "idle_cpu_ls_pct"]
    print(f"\nMedian of {args.runs} rounds — folder {folder.name}, file {args.file}\n")
    print(f"{'metric':<22}" + "".join(f"{a:>14}" for a in results))
    for k in keys:
        print(f"{k:<22}" + "".join(f"{median([r[k] for r in rs]):>14.1f}" for rs in results.values()))
    print("\nPer role (last round): process count, footprint MB, cumulative CPU seconds")
    for app, rs in results.items():
        print(f"  {app}:")
        for g, v in sorted(rs[-1]["groups"].items()):
            print(f"    {g:<22}{v['n']:>3}{v['mb']:>9.0f}{v['cpu_s']:>9.1f}")
    print("\nProcesses (last round, RSS MB):")
    for app, rs in results.items():
        print(f"  {app}:")
        for pid, r, rss, cmd in rs[-1]["detail"]:
            print(f"    {rss:>6}  {r:<20} {cmd[:120]}")
    if args.out:
        args.out.write_text(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
