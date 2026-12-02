#!/usr/bin/env python3
"""ZLO Computer Use benchmark & trace evaluator.

Inspired by Cua Driver's BenchLab protocol (trycua/cua#4694), Hermes's
verify->escalate ladder, and ADE's unconfirmed-action tracking.

Subcommands:
  trace [--file PATH] [--json]       Summarize a computer-use.jsonl trace log
                                     (effect verdicts, unverified_retry saves,
                                     refusal codes, per-tool p50/p95 latency).
  tasks [--seed N] [--json]          Emit seeded benchmark tasks and checkers
                                     (Calculator, TextEdit, Finder, BenchLab).
  check --task ID --workdir DIR      Run a task's deterministic state checker.
  self-test                          Run offline tests for analyzer & checkers.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import statistics
import sys
import tempfile
from collections import Counter, defaultdict
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any


DEFAULT_TRACE_PATH = Path.home() / ".ironclaw" / "logs" / "computer-use.jsonl"


@dataclass(frozen=True)
class BenchTask:
    task_id: str
    category: str
    app: str
    prompt: str
    expected_token: str
    checker: str
    background_only: bool = True


def _seed_token(seed: int, task_id: str) -> str:
    digest = hashlib.sha256(f"{seed}:{task_id}".encode("utf-8")).hexdigest()
    return digest[:8]


def build_tasks(seed: int, workdir: Path) -> list[BenchTask]:
    """Build deterministic, seed-parameterized tasks with verifiable outcomes."""
    t1 = _seed_token(seed, "CU-01")
    t2 = _seed_token(seed, "CU-02")
    t3 = _seed_token(seed, "CU-03")
    a = 100 + (seed % 89)
    b = 17 + ((seed * 7) % 73)
    product = a * b

    return [
        BenchTask(
            task_id="CU-01",
            category="background_text_and_save",
            app="TextEdit",
            prompt=(
                f"In TextEdit (in the background), create a plain-text document containing "
                f"exactly 'ZLO-BENCH-{t1}' and save it to {workdir / 'cu01.txt'}."
            ),
            expected_token=f"ZLO-BENCH-{t1}",
            checker="file_contains:cu01.txt",
        ),
        BenchTask(
            task_id="CU-02",
            category="arithmetic_readback",
            app="Calculator",
            prompt=(
                f"Using Calculator in the background, compute {a} * {b} and write the "
                f"displayed numeric result into {workdir / 'cu02.txt'}."
            ),
            expected_token=str(product),
            checker="file_equals:cu02.txt",
        ),
        BenchTask(
            task_id="CU-03",
            category="finder_rename",
            app="Finder",
            prompt=(
                f"In Finder, rename {workdir / 'inbox' / 'draft.txt'} to "
                f"'renamed-{t2}.txt' inside the same folder without bringing Finder to the front."
            ),
            expected_token=f"renamed-{t2}.txt",
            checker="file_exists:inbox/renamed-{token}",
        ),
        BenchTask(
            task_id="CU-04",
            category="silent_noop_escalation",
            app="WhatsApp",
            prompt=(
                "In WhatsApp (background-first), open the Starred Messages view and report "
                "whether any starred messages are shown. If an accessibility click reports "
                "suspected_noop or unverifiable, follow the escalation ladder (observe -> pixel)."
            ),
            expected_token=t3,
            checker="manual_or_trace_escalation",
        ),
    ]


def check_task(task: BenchTask, workdir: Path) -> tuple[bool, str]:
    """Run a deterministic state check for `task` under `workdir`."""
    kind, _, rel = task.checker.partition(":")
    if kind == "file_contains":
        target = workdir / rel
        if not target.is_file():
            return False, f"missing file: {target}"
        body = target.read_text(encoding="utf-8", errors="replace")
        if task.expected_token in body:
            return True, f"matched {task.expected_token!r} in {target.name}"
        return False, f"expected {task.expected_token!r} in {target.name}, got {body[:120]!r}"

    if kind == "file_equals":
        target = workdir / rel
        if not target.is_file():
            return False, f"missing file: {target}"
        body = target.read_text(encoding="utf-8", errors="replace").strip().replace(",", "")
        if body == task.expected_token:
            return True, f"exact match {task.expected_token!r}"
        return False, f"expected {task.expected_token!r}, got {body!r}"

    if kind == "file_exists":
        target = workdir / "inbox" / task.expected_token
        if target.is_file():
            return True, f"found {target}"
        return False, f"missing expected file {target}"

    return True, "manual/trace-verified task (inspect trace report for escalation verdicts)"


def _percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = min(len(ordered) - 1, max(0, math.ceil((pct / 100.0) * len(ordered)) - 1))
    return round(ordered[idx], 3)


def analyze_trace(lines: list[str]) -> dict[str, Any]:
    """Analyze JSONL lines written by `ironclaw_computer_use::trace`."""
    total = 0
    ok_count = 0
    malformed = 0
    codes: Counter[str] = Counter()
    effects: Counter[str] = Counter()
    per_tool_times: dict[str, list[float]] = defaultdict(list)
    per_tool_ok: Counter[str] = Counter()
    per_tool_total: Counter[str] = Counter()
    sessions: dict[str, dict[str, Any]] = {}

    for raw in lines:
        raw = raw.strip()
        if not raw:
            continue
        try:
            row = json.loads(raw)
        except json.JSONDecodeError:
            malformed += 1
            continue
        if not isinstance(row, dict):
            malformed += 1
            continue

        total += 1
        tool = str(row.get("tool", "unknown"))
        ok = bool(row.get("ok", False))
        secs = float(row.get("s", 0.0))
        code = row.get("code")
        effect = row.get("effect")
        session_id = str(row.get("session", "unknown"))

        if ok:
            ok_count += 1
            per_tool_ok[tool] += 1
        per_tool_total[tool] += 1
        per_tool_times[tool].append(secs)

        if isinstance(code, str) and code:
            codes[code] += 1
        if isinstance(effect, str) and effect:
            effects[effect] += 1

        sess = sessions.setdefault(
            session_id,
            {
                "calls": 0,
                "ok": 0,
                "total_s": 0.0,
                "unverified_retries_blocked": 0,
                "suspected_noops": 0,
                "unverifiables": 0,
            },
        )
        sess["calls"] += 1
        if ok:
            sess["ok"] += 1
        sess["total_s"] = round(sess["total_s"] + secs, 3)
        if code == "unverified_retry":
            sess["unverified_retries_blocked"] += 1
        if effect == "suspected_noop":
            sess["suspected_noops"] += 1
        if effect == "unverifiable":
            sess["unverifiables"] += 1

    tools_summary = {}
    for tool in sorted(per_tool_total):
        times = per_tool_times[tool]
        tools_summary[tool] = {
            "calls": per_tool_total[tool],
            "ok": per_tool_ok[tool],
            "ok_rate": round(per_tool_ok[tool] / per_tool_total[tool], 4),
            "p50_s": round(statistics.median(times), 3) if times else 0.0,
            "p95_s": _percentile(times, 95.0),
        }

    effect_total = sum(effects.values())
    non_confirmed = effect_total - effects.get("confirmed", 0)
    return {
        "total_calls": total,
        "ok_calls": ok_count,
        "ok_rate": round(ok_count / total, 4) if total else 0.0,
        "malformed_lines": malformed,
        "refusal_codes": dict(codes),
        "effects": dict(effects),
        "effect_unconfirmed_rate": round(non_confirmed / effect_total, 4)
        if effect_total
        else 0.0,
        "unverified_retries_blocked": codes.get("unverified_retry", 0),
        "tools": tools_summary,
        "sessions": sessions,
    }


def _format_trace_report(report: dict[str, Any]) -> str:
    out = [
        f"Total calls: {report['total_calls']} (ok: {report['ok_calls']}, "
        f"rate: {report['ok_rate'] * 100:.1f}%)",
    ]
    if report["effects"]:
        eff_str = ", ".join(f"{k}={v}" for k, v in sorted(report["effects"].items()))
        out.append(
            f"Effects: {eff_str} (unconfirmed: {report['effect_unconfirmed_rate'] * 100:.1f}%)"
        )
    if report["refusal_codes"]:
        code_str = ", ".join(f"{k}={v}" for k, v in sorted(report["refusal_codes"].items()))
        out.append(f"Refusals: {code_str}")
    if report["tools"]:
        out.append("Per tool:")
        for tool, stats in report["tools"].items():
            out.append(
                f"  - {tool}: {stats['ok']}/{stats['calls']} ok "
                f"(p50={stats['p50_s']}s, p95={stats['p95_s']}s)"
            )
    return "\n".join(out)


def _run_self_test() -> int:
    sample_lines = [
        json.dumps({"ts": 1, "session": "s1", "tool": "get_window_state", "ok": True, "s": 0.12}),
        json.dumps(
            {
                "ts": 2,
                "session": "s1",
                "tool": "click",
                "ok": True,
                "s": 0.25,
                "effect": "suspected_noop",
            }
        ),
        json.dumps(
            {
                "ts": 3,
                "session": "s1",
                "tool": "click",
                "ok": True,
                "s": 0.30,
                "effect": "unverifiable",
            }
        ),
        json.dumps(
            {
                "ts": 4,
                "session": "s1",
                "tool": "click",
                "ok": False,
                "s": 0.0,
                "code": "unverified_retry",
            }
        ),
        json.dumps(
            {
                "ts": 5,
                "session": "s1",
                "tool": "click",
                "ok": True,
                "s": 0.20,
                "effect": "confirmed",
            }
        ),
    ]
    report = analyze_trace(sample_lines)
    assert report["total_calls"] == 5, report
    assert report["ok_calls"] == 4, report
    assert report["unverified_retries_blocked"] == 1, report
    assert report["effects"] == {
        "suspected_noop": 1,
        "unverifiable": 1,
        "confirmed": 1,
    }, report
    assert abs(report["effect_unconfirmed_rate"] - 0.6667) < 0.001, report

    with tempfile.TemporaryDirectory() as tmp:
        wd = Path(tmp)
        tasks = build_tasks(seed=42, workdir=wd)
        t1 = tasks[0]
        ok, _ = check_task(t1, wd)
        assert not ok, "missing file should fail"
        (wd / "cu01.txt").write_text(f"hello {t1.expected_token}\n", encoding="utf-8")
        ok, _ = check_task(t1, wd)
        assert ok, "matching token should pass"

        t2 = tasks[1]
        (wd / "cu02.txt").write_text(f" {t2.expected_token} \n", encoding="utf-8")
        ok, _ = check_task(t2, wd)
        assert ok, "exact arithmetic match should pass"

        t3 = tasks[2]
        (wd / "inbox").mkdir()
        (wd / "inbox" / t3.expected_token).write_text("x", encoding="utf-8")
        ok, _ = check_task(t3, wd)
        assert ok, "renamed file should pass"

    print("self-test: ok (trace analyzer + deterministic checkers)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="ZLO Computer Use benchmark & trace evaluator")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_trace = sub.add_parser("trace", help="Analyze a computer-use.jsonl trace file")
    p_trace.add_argument(
        "--file",
        type=Path,
        default=Path(os.environ.get("COMPUTER_USE_TRACE_FILE", str(DEFAULT_TRACE_PATH))),
        help="Path to computer-use.jsonl",
    )
    p_trace.add_argument("--json", action="store_true", help="Emit JSON instead of text")

    p_tasks = sub.add_parser("tasks", help="List seeded benchmark tasks")
    p_tasks.add_argument("--seed", type=int, default=1, help="Deterministic task seed")
    p_tasks.add_argument(
        "--workdir",
        type=Path,
        default=Path(tempfile.gettempdir()) / "zlo-cu-bench",
        help="Sandbox working directory for task files",
    )
    p_tasks.add_argument("--json", action="store_true", help="Emit JSON")

    p_check = sub.add_parser("check", help="Run a task's deterministic checker")
    p_check.add_argument("--task", required=True, help="Task ID (e.g. CU-01)")
    p_check.add_argument("--seed", type=int, default=1, help="Seed used when generating the task")
    p_check.add_argument("--workdir", type=Path, required=True, help="Task working directory")

    sub.add_parser("self-test", help="Run offline tests of the evaluator")

    args = parser.parse_args(argv)
    if args.cmd == "self-test":
        return _run_self_test()

    if args.cmd == "trace":
        if not args.file.is_file():
            print(f"Trace file not found: {args.file}", file=sys.stderr)
            return 1
        report = analyze_trace(args.file.read_text(encoding="utf-8", errors="replace").splitlines())
        if args.json:
            print(json.dumps(report, indent=2))
        else:
            print(_format_trace_report(report))
        return 0

    if args.cmd == "tasks":
        tasks = build_tasks(seed=args.seed, workdir=args.workdir)
        if args.json:
            print(json.dumps([asdict(t) for t in tasks], indent=2))
        else:
            for t in tasks:
                print(f"[{t.task_id}] ({t.app} / {t.category})\n  {t.prompt}\n")
        return 0

    if args.cmd == "check":
        tasks = {t.task_id: t for t in build_tasks(seed=args.seed, workdir=args.workdir)}
        task = tasks.get(args.task)
        if task is None:
            print(f"Unknown task: {args.task}", file=sys.stderr)
            return 2
        passed, detail = check_task(task, args.workdir)
        print(json.dumps({"task_id": task.task_id, "passed": passed, "detail": detail}))
        return 0 if passed else 1

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
