"""Compare verified workflow timings for two Linux ASM packages without retraining."""

import argparse
import asyncio
import hashlib
import json
import platform
import signal
import statistics
import tempfile
from pathlib import Path

from bench_cells import measure_cells
from bench_resume import measure_resume


async def benchmark(args):
    asyncio.get_running_loop().add_signal_handler(
        signal.SIGTERM, asyncio.current_task().cancel
    )
    packages = {
        "baseline": args.baseline.resolve(),
        "candidate": args.candidate.resolve(),
    }
    identities = {}
    for label, binary in packages.items():
        hashes = {}
        components = [binary]
        if args.workload != "resume":
            host = binary.with_name("codex-code-mode-host")
            if binary.parent.name == "codex-resources":
                raise ValueError("Pass the packaged CLI from bin, not codex-resources")
            package = binary.parent.parent
            bundled = package / "codex-resources" / host.name
            if (
                binary.parent.name == "bin"
                and (package / "codex-package.json").is_file()
                and bundled.is_file()
            ):
                host = bundled
            components.append(host)
        for component in components:
            with component.open("rb") as stream:
                hashes[str(component)] = hashlib.file_digest(
                    stream, "sha256"
                ).hexdigest()
        identities[label] = {"binary": str(binary), "sha256": hashes}

    samples = []
    differences = {}
    for pair in range(args.pairs):
        order = (
            ["baseline", "candidate"] if pair % 2 == 0 else ["candidate", "baseline"]
        )
        timings = {}
        for label in order:
            values = {}
            for name, measure in (("cells", measure_cells), ("resume", measure_resume)):
                if args.workload not in (name, "all"):
                    continue
                with tempfile.TemporaryDirectory(prefix=f"asm-bench-{name}-") as tmp:
                    try:
                        async with asyncio.timeout(args.timeout):
                            values.update(await measure(packages[label], Path(tmp)))
                    except Exception as error:
                        raise RuntimeError(
                            f"pair {pair + 1}, {label}, {name}: {error!r}"
                        ) from error
            timings[label] = values
        for metric, baseline in timings["baseline"].items():
            differences.setdefault(metric, []).append(
                timings["candidate"][metric] - baseline
            )
        samples.append({"order": order, "ms": timings})

    return {
        "platform": platform.platform(),
        "packages": identities,
        "workload": args.workload,
        "pairs": samples,
        "candidate_minus_baseline_ms": {
            name: {
                "median": statistics.median(values),
                "min": min(values),
                "max": max(values),
            }
            for name, values in differences.items()
        },
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--baseline", type=Path, required=True, help="packaged CLI path"
    )
    parser.add_argument(
        "--candidate",
        type=Path,
        required=True,
        help="use the baseline path for a noise check",
    )
    parser.add_argument(
        "--pairs",
        type=int,
        default=6,
        help="paired runs; use an even count to balance order",
    )
    parser.add_argument(
        "--timeout", type=int, default=60, help="seconds per workload and binary"
    )
    parser.add_argument("--workload", choices=("all", "cells", "resume"), default="all")
    args = parser.parse_args()
    if args.pairs < 1 or args.timeout < 1:
        parser.error("--pairs and --timeout must be positive")
    print(json.dumps(asyncio.run(benchmark(args)), indent=2))
