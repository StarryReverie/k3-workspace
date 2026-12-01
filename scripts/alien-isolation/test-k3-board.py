#!/usr/bin/env python3
"""Repeatable K3 board scenarios built on boot-k3-board.py.

Scenarios:
    diag-1      diagnostic image, one hart
    diag-2      diagnostic image, two harts
    diag-8      diagnostic image, eight harts
    shell-1     shell image, one hart
    shell-2     shell image, two harts
    shell-8     shell image, eight harts
    ai-16       diagnostic image, 16 harts including the A100 cores
    ai-bind     bind a user task to A100 with sched_setaffinity
    ai-reject   reject A100 binding on an 8-hart build
    vstate      RVV state survives context switches on X100 and A100
    vbind       reject cross-class migration after vector use
    ai-core     standard RVV compute and benchmark on X100 and A100
    ai-preempt  timer preemption of two vector tasks sharing one A100 hart
    ime-core    hand-encoded SpacemiT IME int8 GEMM on A100
    ime-types   hand-encoded IME int4 and FP16 GEMM on A100
    ime-par     four-accumulator int4 GEMM and cluster scaling sweep
    storage-read    read /mnt/HELLO.TXT through the SD/FAT stack
    pcie-fallback   require Link down handling and the SD fallback
    storage-write   write, reconnect, verify and remove a test file
    all             diag-2, shell-2, shell-8, storage-read, pcie-fallback

`storage-write` modifies the SD card and requires --allow-sd-write. It writes
only /mnt/SDWRITE.TXT, removes it with U-Boot `fatrm`, and checks that it is
gone. The other scenarios are read-only.

Known transient board errors (ostool session acquisition, U-Boot CMD8,
EQOS_DMA_MODE_SWR, serial websocket resets, TFTP/DHCP failures) are retried.
A boot that reaches the marker but fails an assertion is not retried.

Examples:
    ./scripts/alien-isolation/test-k3-board.py --list
    ./scripts/alien-isolation/test-k3-board.py --build shell-2 storage-read
    ./scripts/alien-isolation/test-k3-board.py --no-build all
    ./scripts/alien-isolation/test-k3-board.py --allow-sd-write storage-write
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
ALIEN = ROOT / "alien-isolation"
BUILD = ROOT / "scripts" / "alien-isolation" / "build-k3.sh"
BOOT = ROOT / "scripts" / "alien" / "boot-k3-board.py"

ANSI = re.compile(rb"\x1b\[[0-9;?]*[A-Za-z]")
# Known board/session failures that are worth retrying.
TRANSIENT = re.compile(
    r"failed to acquire board type|failed to release session|"
    r"serial websocket|Connection reset|EQOS_DMA_MODE_SWR|CMD8|"
    r"Wrong Image Format|TFTP error|Retry count exceeded|No link|"
    r"DHCP.*(?:timeout|failed)|board heartbeat|"
    r"Could not resolve host|upload failed|curl: \(\d+\)",
    re.IGNORECASE,
)


@dataclass(frozen=True)
class BuildSpec:
    mode: str
    smp: int
    sd_write: bool = False

    @property
    def out_dir(self) -> Path:
        if self.mode == "diag":
            return ALIEN / "build" / "k3" / f"smp-{self.smp}"
        name = "k3-shell-write" if self.sd_write else "k3-shell"
        return ALIEN / "build" / name / f"smp-{self.smp}"

    @property
    def image_name(self) -> str:
        if self.mode == "diag":
            return "alien-k3-diag.itb"
        return "alien-k3-shell.itb"

    @property
    def image(self) -> Path:
        return self.out_dir / self.image_name

    @property
    def label(self) -> str:
        extra = "-write" if self.sd_write else ""
        return f"k3-{self.mode}-smp{self.smp}{extra}"


@dataclass(frozen=True)
class Phase:
    name: str
    marker: str
    pre_commands: tuple[str, ...] = ()
    post_commands: tuple[str, ...] = ()
    required: tuple[str, ...] = ()
    forbidden: tuple[str, ...] = ()
    # Regexes with one capture group; every distinct match must be equal.
    agree: tuple[str, ...] = ()
    # (regex, minimum number of matches) pairs.
    counts: tuple[tuple[str, int], ...] = ()
    post_wait: float = 6.0
    boot_timeout: int = 150
    timeout: int = 700


@dataclass(frozen=True)
class Scenario:
    name: str
    description: str
    build: BuildSpec
    phases: tuple[Phase, ...]
    cleanup_phases: tuple[Phase, ...] = ()
    requires_sd_write: bool = False


SHELL = "Alien:/#"

SCENARIOS: dict[str, Scenario] = {}

for _smp in (1, 2, 8):
    SCENARIOS[f"diag-{_smp}"] = Scenario(
        name=f"diag-{_smp}",
        description=f"diagnostic image, {_smp} hart(s)",
        build=BuildSpec("diag", _smp),
        phases=(Phase("boot", "K3_BOOT_OK"),),
    )
    SCENARIOS[f"shell-{_smp}"] = Scenario(
        name=f"shell-{_smp}",
        description=f"shell image, {_smp} hart(s)",
        build=BuildSpec("shell", _smp),
        phases=(Phase("shell", SHELL),),
    )

SCENARIOS["storage-read"] = Scenario(
    name="storage-read",
    description="read /mnt/HELLO.TXT through SDHCI and FAT",
    build=BuildSpec("shell", 2),
    phases=(
        Phase(
            "storage",
            SHELL,
            post_commands=(
                "mapfile -t lines < /mnt/HELLO.TXT; "
                "echo K3_SD_READ=${lines[0]}",
            ),
            required=(r"K3_SD_READ=alien k3 sd mount ok",),
        ),
    ),
)

SCENARIOS["pcie-fallback"] = Scenario(
    name="pcie-fallback",
    description="require Link down handling and the SD fallback",
    build=BuildSpec("shell", 2),
    phases=(
        Phase(
            "pcie",
            SHELL,
            post_commands=("echo K3_PCIE_DONE",),
            required=(
                r"K3 PCIe: .*link down",
                r"fatfs mount success",
                r"K3_PCIE_DONE",
            ),
        ),
    ),
)

SCENARIOS["ai-16"] = Scenario(
    name="ai-16",
    description="diagnostic image, 16 harts including the A100 cores",
    build=BuildSpec("diag", 16),
    phases=(
        Phase(
            "boot",
            "K3_SMP_READY=16",
            required=(
                r"class=A100",
                r"vlenb=128",
            ),
            boot_timeout=240,
            timeout=900,
        ),
    ),
)

SCENARIOS["ai-bind"] = Scenario(
    name="ai-bind",
    description="bind a user task to A100 with sched_setaffinity",
    build=BuildSpec("shell", 16),
    phases=(
        Phase(
            "affinity",
            SHELL,
            post_commands=(
                "whereami",
                "ai /tests/whereami",
            ),
            required=(
                r"WHEREAMI cpu=[0-7] mask=",
                r"WHEREAMI cpu=(8|9|10|11|12|13|14|15) mask=0xff00",
            ),
            post_wait=8.0,
            boot_timeout=180,
            timeout=900,
        ),
    ),
)

SCENARIOS["ai-reject"] = Scenario(
    name="ai-reject",
    description="reject A100 binding on an 8-hart build",
    build=BuildSpec("shell", 2),
    phases=(
        Phase(
            "reject",
            SHELL,
            post_commands=(
                "whereami",
                "ai /tests/whereami",
            ),
            required=(
                r"WHEREAMI cpu=[0-1] mask=",
                r"AI_BIND_FAILED ret=-22",
            ),
            post_wait=8.0,
            timeout=900,
        ),
    ),
)

SCENARIOS["vstate"] = Scenario(
    name="vstate",
    description="RVV state survives context switches on X100 and A100",
    build=BuildSpec("shell", 16),
    phases=(
        Phase(
            "vstate",
            SHELL,
            post_commands=(
                "vstate",
                "ai /tests/vstate",
            ),
            required=(
                r"VSTATE_DONE cpu=[0-7]",
                r"VSTATE_DONE cpu=(8|9|10|11|12|13|14|15)",
                r"vlenb=32",
                r"vlenb=128",
            ),
            post_wait=10.0,
            boot_timeout=180,
            timeout=900,
        ),
    ),
)

SCENARIOS["vbind"] = Scenario(
    name="vbind",
    description="reject cross-class migration after vector use",
    build=BuildSpec("shell", 16),
    phases=(
        Phase(
            "vbind",
            SHELL,
            post_commands=(
                "vbind",
                "ai /tests/vbind",
            ),
            required=(
                r"VBIND_REJECT cpu=[0-7] ret=-22",
                r"VBIND_REJECT cpu=(8|9|10|11|12|13|14|15) ret=-22",
            ),
            post_wait=8.0,
            boot_timeout=180,
            timeout=900,
        ),
    ),
)

SCENARIOS["ai-core"] = Scenario(
    name="ai-core",
    description="standard RVV compute and benchmark on X100 and A100",
    build=BuildSpec("shell", 16),
    phases=(
        Phase(
            "compute",
            SHELL,
            post_commands=(
                "aicore",
                "ai /tests/aicore",
            ),
            required=(
                r"AI_OK .*vlenb=32",
                r"AI_OK .*vlenb=128",
                r"AI_DONE cpu=[0-7]",
                r"AI_DONE cpu=(8|9|10|11|12|13|14|15)",
                r"BENCH dot8 ",
                r"BENCH fma32 ",
                r"BENCH dot8_scalar ",
            ),
            forbidden=(
                r"AI_FAIL",
                r"AI_PIN_FAILED",
                r"panicked at",
            ),
            agree=(r"AI_OK sum8=(-?\d+)",),
            post_wait=25.0,
            boot_timeout=180,
            timeout=900,
        ),
    ),
)

SCENARIOS["ai-preempt"] = Scenario(
    name="ai-preempt",
    description="timer preemption of two vector tasks sharing one A100 hart",
    build=BuildSpec("shell", 16),
    phases=(
        Phase(
            "preempt",
            SHELL,
            post_commands=("ai /tests/aipreempt",),
            required=(
                r"PREEMPT_PID .*cpu=(8|9|10|11|12|13|14|15)",
                r"PREEMPT_DONE cpu=(8|9|10|11|12|13|14|15).*ok=1",
            ),
            forbidden=(
                r"PREEMPT_DONE .*ok=0",
                r"PREEMPT_PIN_FAILED",
                r"PREEMPT_FORK_FAILED",
                r"panicked at",
            ),
            post_wait=25.0,
            boot_timeout=180,
            timeout=900,
        ),
    ),
)

SCENARIOS["ime-core"] = Scenario(
    name="ime-core",
    description="hand-encoded SpacemiT IME int8 GEMM on A100",
    build=BuildSpec("shell", 16),
    phases=(
        Phase(
            "ime",
            SHELL,
            post_commands=("ai /tests/imecore",),
            required=(
                # The UART occasionally replaces a space with a stray byte.
                r"IME_CORE\W+cpu=(8|9|10|11|12|13|14|15)",
                r"vlenb=128",
                r"IME_GEMM .*bad=0",
                r"macs_s=",
                r"mib_s=",
                r"IME_DONE .*ok=1",
            ),
            counts=((r"IME_BENCH", 3),),
            forbidden=(
                r"IME_FAIL",
                r"IME_SKIP",
                r"IME_PIN_FAILED",
                r"panicked at",
            ),
            post_wait=20.0,
            boot_timeout=180,
            timeout=900,
        ),
    ),
)

SCENARIOS["ime-types"] = Scenario(
    name="ime-types",
    description="hand-encoded SpacemiT IME int4 and FP16 GEMM on A100",
    build=BuildSpec("shell", 16),
    phases=(
        Phase(
            "types",
            SHELL,
            post_commands=("ai /tests/imetypes",),
            required=(
                r"IME_CORE\W+cpu=(8|9|10|11|12|13|14|15)",
                r"IME_INT4 .*bad=0",
                r"IME_HALF .*bad=0",
                r"mib_s=",
                r"IME_DONE .*ok=1",
            ),
            forbidden=(
                r"IME_FAIL",
                r"IME_SKIP",
                r"IME_PIN_FAILED",
                r"panicked at",
            ),
            counts=((r"IME_BENCH", 4),),
            post_wait=25.0,
            boot_timeout=180,
            timeout=900,
        ),
    ),
)

SCENARIOS["ime-par"] = Scenario(
    name="ime-par",
    description="four-accumulator int4 GEMM and 1/2/4/8 hart scaling",
    build=BuildSpec("shell", 16),
    phases=(
        Phase(
            "parallel",
            SHELL,
            post_commands=("ai /tests/imepar",),
            required=(
                r"PAR_IMPL .* w4_ratio_x100=.* w8_macs_s=",
                r"PAR_KERNEL sweep",
                r"PAR_SCALE name=1 harts=1 ",
                r"PAR_SCALE name=2 harts=2 ",
                r"PAR_SCALE name=4same harts=4 ",
                r"PAR_SCALE name=4spread harts=4 ",
                r"PAR_SCALE name=8 harts=8 .*bad=0",
                r"PAR_DONE .*harts=8 .*bad=0 ok=1",
            ),
            forbidden=(
                r"PAR_FAIL",
                r"PAR_SKIP",
                r"PAR_PIN_FAILED",
                r"PAR_FORK_FAIL",
                r"PAR_PIPE_FAIL",
                r"PAR_CHILD_FAIL",
                r"panicked at",
            ),
            counts=((r"PAR_SCALE", 5),),
            post_wait=30.0,
            boot_timeout=180,
            timeout=900,
        ),
    ),
)

SCENARIOS["storage-write"] = Scenario(
    name="storage-write",
    description="write, reconnect, verify and remove /mnt/SDWRITE.TXT",
    build=BuildSpec("shell", 2, sd_write=True),
    phases=(
        Phase(
            "write",
            SHELL,
            post_commands=(
                "echo K3_SDW_DATA > /mnt/SDWRITE.TXT",
                "mapfile -t lines < /mnt/SDWRITE.TXT; "
                "echo K3_SDW_READ=${lines[0]}",
            ),
            required=(r"K3_SDW_READ=K3_SDW_DATA",),
        ),
        Phase(
            "persist",
            SHELL,
            post_commands=(
                "mapfile -t lines < /mnt/SDWRITE.TXT; "
                "echo K3_SDW_PERSIST=${lines[0]}",
            ),
            required=(r"K3_SDW_PERSIST=K3_SDW_DATA",),
        ),
    ),
    cleanup_phases=(
        Phase(
            "cleanup",
            SHELL,
            pre_commands=("fatrm mmc 0:1 SDWRITE.TXT",),
            post_commands=(
                "[ -e /mnt/SDWRITE.TXT ] && echo K3_SDW_STILL "
                "|| echo K3_SDW_GONE",
            ),
            required=(r"K3_SDW_GONE",),
        ),
    ),
    requires_sd_write=True,
)

ALIASES = {
    "all": [
        "diag-2",
        "shell-2",
        "shell-8",
        "storage-read",
        "pcie-fallback",
    ],
}


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "scenarios",
        nargs="*",
        default=["shell-2"],
        help="scenario names (default: shell-2)",
    )
    parser.add_argument("--list", action="store_true", help="list scenarios")
    parser.add_argument(
        "--build",
        action="store_true",
        help="rebuild selected images before running",
    )
    parser.add_argument(
        "--no-build",
        action="store_true",
        help="require existing images and never build",
    )
    parser.add_argument(
        "--allow-sd-write",
        action="store_true",
        help="allow storage-write to modify /mnt on the SD card",
    )
    parser.add_argument(
        "--attempts",
        type=int,
        default=3,
        help="attempts for transient boot failures (default: 3)",
    )
    parser.add_argument(
        "--board",
        default=os.environ.get("BOARD_TYPE", "BananaPi"),
        help="ostool board type (default: %(default)s)",
    )
    parser.add_argument(
        "--log-dir",
        type=Path,
        default=ROOT / "logs" / "tests",
        help="directory for board logs (default: %(default)s)",
    )
    args = parser.parse_args()
    if args.build and args.no_build:
        parser.error("--build and --no-build are mutually exclusive")
    if args.attempts < 1:
        parser.error("--attempts must be at least 1")
    return args


def resolve(names: list[str]) -> list[Scenario]:
    resolved: list[Scenario] = []
    for name in names:
        if name in ALIASES:
            resolved.extend(SCENARIOS[item] for item in ALIASES[name])
        elif name in SCENARIOS:
            resolved.append(SCENARIOS[name])
        else:
            raise SystemExit(f"unknown scenario: {name}")
    return resolved


def clean_text(raw: bytes) -> str:
    return ANSI.sub(b"", raw).replace(b"\r", b"").decode("utf-8", "replace")


def read_log(path: Path) -> str:
    try:
        return clean_text(path.read_bytes())
    except FileNotFoundError:
        return ""


def build_matches(spec: BuildSpec) -> bool:
    if not spec.image.is_file():
        return False
    info = spec.out_dir / "build-info"
    if not info.is_file():
        return False
    values = dict(
        line.split("=", 1) for line in info.read_text().splitlines() if "=" in line
    )
    return (
        values.get("PLATFORM") == "k3"
        and values.get("MODE") == spec.mode
        and values.get("SMP") == str(spec.smp)
        and values.get("SD_WRITE", "0") == ("1" if spec.sd_write else "0")
    )


def build_image(spec: BuildSpec, log_dir: Path, stamp: str) -> None:
    if shutil.which("cargo") is None:
        raise RuntimeError("cargo not found; run this script inside nix develop")
    command = [
        str(BUILD),
        "--mode",
        spec.mode,
        "--smp",
        str(spec.smp),
        "--out",
        str(spec.out_dir),
    ]
    env = os.environ.copy()
    if spec.sd_write:
        env["K3_SD_WRITE"] = "1"
    print(
        f"build: {spec.label} -> {spec.out_dir}",
        flush=True,
    )
    result = subprocess.run(
        command,
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
    )
    log_path = log_dir / f"{stamp}-build-{spec.label}.log"
    log_path.write_text(result.stdout + result.stderr)
    if result.returncode != 0:
        print((result.stdout + result.stderr)[-3000:], file=sys.stderr)
        raise RuntimeError(f"build failed: {log_path}")


def boot_phase(
    scenario: Scenario,
    phase: Phase,
    log_path: Path,
    board: str,
) -> tuple[bool, tuple[str, ...], str]:
    command = [
        sys.executable,
        str(BOOT),
        "--image",
        str(scenario.build.image),
        "--marker",
        phase.marker,
        "--boot-timeout",
        str(phase.boot_timeout),
        "--timeout",
        str(phase.timeout),
        "--post-wait",
        str(phase.post_wait),
        "--board",
        board,
        "--log",
        str(log_path),
    ]
    for item in phase.pre_commands:
        command.extend(["--pre-command", item])
    for item in phase.post_commands:
        command.extend(["--post-command", item])

    result = subprocess.run(
        command,
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    runner_log = log_path.with_suffix(".runner.log")
    runner_log.write_text(result.stdout + result.stderr)
    text = read_log(log_path) + "\n" + result.stdout + "\n" + result.stderr
    problems = tuple(
        f"missing {pattern}"
        for pattern in phase.required
        if not re.search(pattern, text, re.M)
    )
    problems += tuple(
        f"forbidden {pattern}"
        for pattern in phase.forbidden
        if re.search(pattern, text, re.M)
    )
    for pattern in phase.agree:
        values = re.findall(pattern, text, re.M)
        if len(values) < 2 or len(set(values)) != 1:
            problems += (f"disagreement {pattern}: {values}",)
    for pattern, minimum in phase.counts:
        found = len(re.findall(pattern, text, re.M))
        if found < minimum:
            problems += (f"count({pattern})={found} < {minimum}",)
    marker_seen = result.returncode == 0
    return marker_seen, problems, text


def run_phase(
    scenario: Scenario,
    phase: Phase,
    args: argparse.Namespace,
    stamp: str,
) -> None:
    for attempt in range(1, args.attempts + 1):
        log_path = (
            args.log_dir
            / f"{stamp}-alien-isolation-{scenario.name}-{phase.name}-a{attempt}.log"
        )
        print(
            f"  phase {phase.name}: attempt {attempt}/{args.attempts}",
            flush=True,
        )
        marker_seen, problems, text = boot_phase(
            scenario, phase, log_path, args.board
        )
        if marker_seen and not problems:
            print(f"  phase {phase.name}: PASS ({log_path})", flush=True)
            return
        if marker_seen and problems:
            detail = ", ".join(problems)
            raise RuntimeError(
                f"{scenario.name}/{phase.name}: {detail}; log: {log_path}"
            )
        transient = bool(TRANSIENT.search(text))
        if attempt < args.attempts:
            print(
                f"  phase {phase.name}: retry after boot failure "
                f"(transient={transient}); log: {log_path}",
                file=sys.stderr,
                flush=True,
            )
            time.sleep(10)
            continue
        raise RuntimeError(
            f"{scenario.name}/{phase.name}: boot failed after "
            f"{args.attempts} attempt(s); log: {log_path}"
        )


def run_scenario(
    scenario: Scenario,
    args: argparse.Namespace,
    stamp: str,
) -> None:
    if scenario.requires_sd_write and not args.allow_sd_write:
        print(
            f"SKIP {scenario.name}: requires --allow-sd-write",
            flush=True,
        )
        return
    if not build_matches(scenario.build):
        raise RuntimeError(
            f"image is missing or was built with different settings: "
            f"{scenario.build.image}; rerun with --build"
        )

    print(
        f"\n[{scenario.name}] {scenario.description}\n"
        f"  image: {scenario.build.image}",
        flush=True,
    )
    failure: Exception | None = None
    try:
        for phase in scenario.phases:
            run_phase(scenario, phase, args, stamp)
    except Exception as error:  # noqa: BLE001
        failure = error
    finally:
        for phase in scenario.cleanup_phases:
            try:
                run_phase(scenario, phase, args, stamp)
            except Exception as error:  # noqa: BLE001
                print(
                    f"cleanup failed for {scenario.name}: {error}",
                    file=sys.stderr,
                    flush=True,
                )
                if failure is None:
                    failure = error
    if failure is not None:
        raise failure


def print_scenarios() -> None:
    for name, scenario in SCENARIOS.items():
        flags = " [requires --allow-sd-write]" if scenario.requires_sd_write else ""
        print(
            f"{name:14s} {scenario.build.mode:5s} smp={scenario.build.smp}  "
            f"{scenario.description}{flags}"
        )
    print(f"{'all':14s} {', '.join(ALIASES['all'])}")


def main() -> int:
    args = parse_args()
    if args.list:
        print_scenarios()
        return 0

    scenarios = resolve(args.scenarios)
    if shutil.which("ostool") is None:
        raise SystemExit("ostool not found; run this script inside nix develop")
    args.log_dir.mkdir(parents=True, exist_ok=True)
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")

    selected = [
        scenario
        for scenario in scenarios
        if not scenario.requires_sd_write or args.allow_sd_write
    ]
    specs: list[BuildSpec] = []
    for scenario in selected:
        if scenario.build not in specs:
            specs.append(scenario.build)

    for spec in specs:
        if args.build or not build_matches(spec):
            if args.no_build:
                raise SystemExit(
                    f"image is missing or stale: {spec.image}; "
                    "rerun without --no-build"
                )
            build_image(spec, args.log_dir, stamp)

    failures: list[str] = []
    for scenario in scenarios:
        try:
            run_scenario(scenario, args, stamp)
        except Exception as error:  # noqa: BLE001
            failures.append(scenario.name)
            print(f"FAIL {scenario.name}: {error}", file=sys.stderr, flush=True)
        else:
            if scenario.requires_sd_write and not args.allow_sd_write:
                continue
            print(f"PASS {scenario.name}", flush=True)

    if failures:
        print(
            f"FAIL alien-isolation k3 board: {len(failures)} scenario(s): "
            f"{', '.join(failures)}",
            file=sys.stderr,
        )
        return 1
    print("PASS alien-isolation k3 board")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
