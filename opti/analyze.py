#!/usr/bin/env python3
"""vodka-opti: resumen de una o varias pasadas de bench.ps1.

Uso:
    python3 analyze.py <carpeta de resultados | play.log> [...] [--warmup 30] [--json]

Lee el play.log de cada pasada y, de las ventanas de 5 s con el mundo
dibujado (mas de 1500 draws por frame), saca:
  - FPS reales (frames presentados en la ventana / su duracion), mediana y
    media, y el "1 % bajo" aproximado (1000 / percentil 99 del tiempo entre
    frames, mediana de las ventanas);
  - ms de CPU preparando envios por frame, draws por frame;
  - con LARP_OPTI_THREADS=1, los hilos mas ocupados (media por ventana);
  - con LARP_OPTI_AB, todo separado por fase (A/B), descartando las
    ventanas que cruzan un cambio de fase.
Solo lee: no escribe nada.
"""
import json
import re
import statistics as st
import sys
from collections import defaultdict
from datetime import datetime
from pathlib import Path

ANSI = re.compile(r"\x1b\[[0-9;]*m")
TS = r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z"
FPS = re.compile(TS + r"\s+INFO larp_gpu::host: ([0-9.]+) fps, ([0-9.]+) ms/frame \(([0-9.]+) ms preparing: copies ([0-9.]+) ms ([0-9.]+) MB; ([0-9.]+) ms on the GPU;.*?\), ([0-9]+) draws/frame")
PRES = re.compile(TS + r"\s+INFO larp_gpu::host: times between presents over (\d+) frames: shortest ([0-9.]+) ms, median ([0-9.]+), 95th percentile ([0-9.]+), 99th ([0-9.]+), longest ([0-9.]+)")
THREADS = re.compile(TS + r"\s+INFO larp_gpu::opti: opti: threads: process ([0-9.]+) logical processors over ([0-9.]+) s, (\d+) threads; busiest[^:]*:(.*)$")
PHASE = re.compile(TS + r"\s+INFO larp_gpu::opti: opti: phase ([AB])")
CARD = re.compile(TS + r"\s+INFO larp_gpu::opti: opti: card per frame: ([0-9.]+)% busy; nothing of ours queued ([0-9.]+) ms")
STAGES = re.compile(TS + r"\s+INFO larp_gpu::opti: opti: stages over ([0-9.]+) s \(ms per second, all threads\):(.*)$")
TOK = re.compile(r"(\S+)=([0-9.]+)%/p(-?\d+)/([0-9.]+)cs")


def t(s):
    return datetime.fromisoformat(s[:26])


def pct(values, p):
    if not values:
        return None
    s = sorted(values)
    return s[min(len(s) - 1, int(len(s) * p))]


def thread_key(name):
    # Numbered worker threads (larp-list-3, larp-pipelines-1...) are grouped.
    return re.sub(r"-\d+$", "-N", re.sub(r"^#\d+@", "@", name))


def read(path):
    p = Path(path)
    if p.is_dir():
        p = p / "play.log"
    return p, [ANSI.sub("", l) for l in p.read_text(encoding="utf-8", errors="replace").splitlines()]


def analyse(lines, warmup):
    frames = []  # (time, fps1s, ms, prep, gpu, draws)
    pres = []    # (time, n, median, p99, longest)
    thr = []     # (time, process, [(name, pct)])
    phases = []  # (time, phase)
    stages = []  # (time, {stage: ms per second})
    cards = []   # (time, busy %, idle ms)
    for l in lines:
        if m := FPS.match(l):
            frames.append((t(m[1]), float(m[2]), float(m[3]), float(m[4]), float(m[7]), int(m[8])))
        elif m := PRES.match(l):
            pres.append((t(m[1]), int(m[2]), float(m[4]), float(m[6]), float(m[7])))
        elif m := THREADS.match(l):
            thr.append((t(m[1]), float(m[2]), [(a, float(b)) for a, b, _, _ in TOK.findall(m[5])]))
        elif m := PHASE.match(l):
            phases.append((t(m[1]), m[2]))
        elif m := CARD.match(l):
            cards.append((t(m[1]), float(m[2]), float(m[3])))
        elif m := STAGES.match(l):
            stages.append((t(m[1]), {a: float(b) for a, b in re.findall(r"(\w+)=([0-9.]+)", m[3])}))

    def phase_at(when):
        ph = None
        for at, p in phases:
            if at <= when:
                ph = p
        return ph or "-"

    world = next((f[0] for f in frames if f[5] > 1500), None)
    windows = []
    for prev, cur in zip(pres, pres[1:]):
        dt = (cur[0] - prev[0]).total_seconds()
        if not 3.0 <= dt <= 8.0:
            continue
        near = [f for f in frames if abs((f[0] - cur[0]).total_seconds()) < 1.0]
        if not near or near[0][5] <= 1500 or world is None:
            continue
        if (cur[0] - world).total_seconds() < warmup:
            continue
        pa, pb = phase_at(prev[0]), phase_at(cur[0])
        if pa != pb:
            continue
        f = near[0]
        windows.append({"t": cur[0], "phase": pb, "fps": cur[1] / dt, "median_ms": cur[2], "p99_ms": cur[3],
                        "longest_ms": cur[4], "prep_ms": f[3], "gpu_wait_ms": f[4], "draws": f[5]})

    out = {"world_at": world.isoformat() if world else None, "phases": {}}
    for ph in sorted({w["phase"] for w in windows}):
        ws = [w for w in windows if w["phase"] == ph]
        fps = [w["fps"] for w in ws]
        lows = [1000.0 / w["p99_ms"] for w in ws if w["p99_ms"] > 0]
        r = {
            "windows": len(ws),
            "fps_median": round(st.median(fps), 2),
            "fps_mean": round(st.mean(fps), 2),
            "fps_p10": round(pct(fps, 0.10), 2),
            "low1_median": round(st.median(lows), 2) if lows else None,
            "frame_ms_median": round(st.median(w["median_ms"] for w in ws), 2),
            "prep_ms_median": round(st.median(w["prep_ms"] for w in ws), 2),
            "draws_median": int(st.median(w["draws"] for w in ws)),
            "longest_ms_max": max(w["longest_ms"] for w in ws),
        }
        # Threads over the same stretches.
        tw = [x for x in thr if (world and (x[0] - world).total_seconds() >= warmup and phase_at(x[0]) == ph and x[2])]
        if tw:
            acc = defaultdict(float)
            for x in tw:
                for name, p in x[2]:
                    acc[thread_key(name)] += p
            r["process_cpus_mean"] = round(st.mean(x[1] for x in tw), 2)
            r["threads_mean_pct"] = {k: round(v / len(tw), 1) for k, v in sorted(acc.items(), key=lambda kv: -kv[1])[:14]}
        cw = [x for x in cards if (world and (x[0] - world).total_seconds() >= warmup and phase_at(x[0]) == ph)]
        if cw:
            r["gpu_busy_pct"] = round(st.mean(x[1] for x in cw), 1)
            r["gpu_idle_ms"] = round(st.mean(x[2] for x in cw), 1)
        sw = [x for x in stages if (world and (x[0] - world).total_seconds() >= warmup and phase_at(x[0]) == ph)]
        if sw:
            acc = defaultdict(float)
            for x in sw:
                for k, v in x[1].items():
                    acc[k] += v
            fps_mean = r["fps_mean"] or 1
            r["stages_ms_per_frame"] = {k: round(v / len(sw) / fps_mean, 2) for k, v in sorted(acc.items(), key=lambda kv: -kv[1])}
        out["phases"][ph] = r
    if {"A", "B"} <= set(out["phases"]):
        a, b = out["phases"]["A"], out["phases"]["B"]
        out["B_vs_A"] = {
            "fps_median_pct": round((b["fps_median"] / a["fps_median"] - 1) * 100, 1),
            "fps_mean_pct": round((b["fps_mean"] / a["fps_mean"] - 1) * 100, 1),
            "low1_pct": round((b["low1_median"] / a["low1_median"] - 1) * 100, 1) if a["low1_median"] and b["low1_median"] else None,
            "prep_ms_diff": round(b["prep_ms_median"] - a["prep_ms_median"], 2),
        }
        # Paired: consecutive A/B blocks, so drift cancels.
        out["paired"] = paired(windows)
    return out


def paired(windows):
    blocks = []
    for w in windows:
        if blocks and blocks[-1][0] == w["phase"]:
            blocks[-1][1].append(w["fps"])
        else:
            blocks.append((w["phase"], [w["fps"]]))
    diffs = []
    for (pa, a), (pb, b) in zip(blocks, blocks[1:]):
        if {pa, pb} == {"A", "B"}:
            fa, fb = (st.mean(a), st.mean(b)) if pa == "A" else (st.mean(b), st.mean(a))
            diffs.append((fb / fa - 1) * 100)
    if not diffs:
        return None
    return {"pairs": len(diffs), "B_vs_A_pct_mean": round(st.mean(diffs), 2),
            "B_vs_A_pct_median": round(st.median(diffs), 2),
            "B_better_in": sum(d > 0 for d in diffs)}


def group(paths, warmup):
    """Runs named <tag>-<config>-r<round>: per config, the mean of the runs'
    medians, and per round the change of each config against the first."""
    runs = []
    for a in paths:
        p, lines = read(a)
        m = re.search(r"-([A-Za-z0-9_]+)-r(\d+)$", p.parent.name)
        if not m:
            continue
        r = analyse(lines, warmup)
        ph = r["phases"].get("-") or next(iter(r["phases"].values()), None)
        if not ph:
            continue
        runs.append({"config": m[1], "round": int(m[2]), **ph})
    if not runs:
        return {}
    configs = []
    for x in runs:
        if x["config"] not in configs:
            configs.append(x["config"])
    out = {}
    for c in configs:
        xs = [x for x in runs if x["config"] == c]
        out[c] = {
            "runs": len(xs),
            "fps_median_mean": round(st.mean(x["fps_median"] for x in xs), 2),
            "fps_medians": [x["fps_median"] for x in xs],
            "low1_mean": round(st.mean(x["low1_median"] for x in xs if x["low1_median"]), 2),
            "prep_ms_mean": round(st.mean(x["prep_ms_median"] for x in xs), 2),
            "draws_mean": int(st.mean(x["draws_median"] for x in xs)),
            "cpus_mean": round(st.mean(x.get("process_cpus_mean", 0) for x in xs), 2),
        }
    base = configs[0]
    for c in configs[1:]:
        diffs = []
        for x in runs:
            if x["config"] != c:
                continue
            b = [y for y in runs if y["config"] == base and y["round"] == x["round"]]
            if b:
                diffs.append((x["fps_median"] / b[0]["fps_median"] - 1) * 100)
        if diffs:
            out[c]["vs_" + base + "_pct_by_round"] = [round(d, 1) for d in diffs]
            out[c]["vs_" + base + "_pct_mean"] = round(st.mean(diffs), 1)
    return out


def main(argv):
    warmup = 30
    as_json = "--json" in argv
    if "--group" in argv:
        args = [a for a in argv if a not in ("--group", "--json")]
        if "--warmup" in args:
            i = args.index("--warmup")
            warmup = float(args[i + 1])
            del args[i:i + 2]
        print(json.dumps(group(args, warmup), indent=1))
        return
    args = [a for a in argv if a != "--json"]
    if "--warmup" in args:
        i = args.index("--warmup")
        warmup = float(args[i + 1])
        del args[i:i + 2]
    for a in args:
        p, lines = read(a)
        r = analyse(lines, warmup)
        if as_json:
            print(json.dumps({"run": str(p), **r}, indent=1, default=str))
            continue
        print(f"== {p}  (mundo desde {r['world_at']})")
        for ph, x in r["phases"].items():
            print(f"  fase {ph}: {x['windows']} ventanas | FPS mediana {x['fps_median']} media {x['fps_mean']} p10 {x['fps_p10']} | "
                  f"1% bajo ~{x['low1_median']} | prep {x['prep_ms_median']} ms | draws {x['draws_median']}"
                  + (f" | GPU ocupada {x['gpu_busy_pct']}% (libre {x['gpu_idle_ms']} ms/frame)" if "gpu_busy_pct" in x else ""))
            if "stages_ms_per_frame" in x:
                print("    etapas del envio (ms por frame): " + ", ".join(f"{k} {v}" for k, v in x["stages_ms_per_frame"].items()))
            if "threads_mean_pct" in x:
                print(f"    CPU proceso {x.get('process_cpus_mean')} procesadores; hilos: " +
                      ", ".join(f"{k} {v}%" for k, v in x["threads_mean_pct"].items()))
        if "B_vs_A" in r:
            print(f"  B frente a A: {r['B_vs_A']}  emparejado: {r.get('paired')}")


if __name__ == "__main__":
    main(sys.argv[1:])
