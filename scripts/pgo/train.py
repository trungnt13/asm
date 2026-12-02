import asyncio
import json
import os
import shutil
import subprocess
import time
import tomllib
from pathlib import Path

R = Path(os.environ["PGO_TRAINING_DIR"]).resolve()
R.mkdir(mode=0o700, parents=True, exist_ok=True)
if R.stat().st_mode & 0o077:
    raise PermissionError("Training directory must be private (0700)")
if any(R.iterdir()):
    raise ValueError("Training directory must be empty")
source_home = Path(os.environ["CODEX_HOME"]).resolve()
config = (source_home / "config.toml").read_text()
(R / "requested-features.json").write_text(
    json.dumps(tomllib.loads(config)["features"])
)
cache = json.loads((source_home / "models_cache.json").read_text())
luna = next(m for m in cache["models"] if m["slug"] == "gpt-6-luna")
(R / "cheap-model-catalog.json").write_text(json.dumps({"models": [luna]}))


# Use the same cell in each root session; time tool work, not provider latency.
BENCH_CELL = """const samples = [];
for (let i = 0; i < 5; i++) {
    const start = Date.now();
    const results = await Promise.all(["wc -l < sample.jsonl", "grep -c shell sample.jsonl"].map(
        cmd => tools.exec_command({cmd, login: false, max_output_tokens: 32})));
    const elapsed = Date.now() - start;
    if (results.some((r, n) => r.exit_code !== 0 || r.output.trim() !== ["3", "2"][n]))
        throw Error("Unexpected PGO fixture result");
    samples.push(elapsed);
}
text(samples);"""


def benchmark_samples(rollout):
    call_ids = set()
    with rollout.open() as stream:
        for line in stream:
            record = json.loads(line)
            if record["type"] != "response_item":
                continue
            item = record["payload"]
            if (
                item["type"] == "custom_tool_call"
                and item["name"] == "exec"
                and item["input"].strip() == BENCH_CELL
            ):
                call_ids.add(item["call_id"])
            if (
                item["type"] == "custom_tool_call_output"
                and item["call_id"] in call_ids
            ):
                output = item["output"]
                if len(output) == 2 and output[0]["text"].startswith(
                    "Script completed\n"
                ):
                    samples = json.loads(output[1]["text"])
                    if (
                        isinstance(samples, list)
                        and len(samples) == 5
                        and all(type(ms) is int and ms >= 0 for ms in samples)
                    ):
                        return samples
    raise RuntimeError("Training rollout lacks a verified Code Mode benchmark")


async def session(index, turns, children, sandbox, raw):
    d = R / f"session-{index}"
    d.mkdir(mode=0o700)
    h = d / "home"
    h.mkdir(mode=0o700)
    tmp = d / "tmp"
    tmp.mkdir(mode=0o700)
    w = d / "work"
    shutil.copytree(Path(__file__).resolve().parent / "fixture", w)
    (w / "checks.py.in").rename(w / "test_eventlog.py")
    shutil.copy2(source_home / "config.toml", h / "config.toml")
    if (source_home / "agent-roles").is_dir():
        shutil.copytree(source_home / "agent-roles", h / "agent-roles")
    for name in ["auth.json", "models_cache.json"]:
        shutil.copy2(Path(os.environ["CODEX_HOME"]) / name, h / name)
        (h / name).chmod(0o600)
    flags = {
        "model": "gpt-6-luna",
        "system1.enabled": False,
        "model_provider": "codex-validation",
        "model_reasoning_effort": "low",
        "model_context_window": 65536,
        "service_tier": "default",
        "model_catalog_json": str(R / "cheap-model-catalog.json"),
        "subagent_model_list": ["gpt-6-luna"],
        "subagent_tools.collaboration": False,
        "features.multi_agent_v2.max_concurrent_threads_per_session": children + 1,
        "features.multi_agent_v2.default_wait_timeout_ms": 30000,
        "features.multi_agent_v2.max_wait_timeout_ms": 30000,
        "notify": [],
        "diagnostic_log_capture": True,
        "sqlite_home": str(h / "sqlite"),
        "log_dir": str(h / "log"),
        "model_providers.codex-validation.name": "OpenAI",
        "model_providers.codex-validation.requires_openai_auth": True,
        "model_providers.codex-validation.supports_websockets": True,
        "model_providers.codex-validation.request_max_retries": 0,
        "model_providers.codex-validation.stream_max_retries": 0,
    }
    args = [
        *sandbox,
        "--bind",
        str(d),
        str(d),
        "--bind",
        str(raw),
        str(raw),
        "--",
        str(Path(os.environ["PGO_INSTRUMENTED_BIN"]).resolve()),
        "--no-daemon",
    ]
    for k, v in flags.items():
        args += ["-c", f"{k}={json.dumps(v)}"]
    args += ["app-server", "--listen", "stdio://"]
    env = dict(
        os.environ,
        CODEX_HOME=str(h),
        TMPDIR=str(tmp),
        LLVM_PROFILE_FILE=str(raw / f"s{index}-%m-%p.profraw"),
    )
    for k in ["CODEX_SQLITE_HOME", "JEV_API_KEY", "DECISION_API_KEY"]:
        env.pop(k, None)
    log = (d / "rpc.jsonl").open("w")
    err = (d / "stderr.log").open("w")
    p = await asyncio.create_subprocess_exec(
        *args,
        cwd=w,
        env=env,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=err,
        limit=16 * 1024 * 1024,
    )
    pending = {}
    done = {}
    counter = 0

    async def read():
        while line := await p.stdout.readline():
            x = json.loads(line)
            if x.get("id") in pending:
                future, method = pending.pop(x["id"])
                future.set_result(x)
                if method == "config/read":
                    continue  # The effective user config may contain credentials.
            log.write(json.dumps({"time": time.time(), "event": x}) + "\n")
            log.flush()
            if x.get("method") == "turn/completed":
                key = x["params"]["threadId"]
                done.setdefault(key, asyncio.Queue()).put_nowait(x)

    async def rpc(method, params):
        nonlocal counter
        counter += 1
        f = asyncio.get_running_loop().create_future()
        pending[counter] = (f, method)
        p.stdin.write(
            (
                json.dumps({"id": counter, "method": method, "params": params}) + "\n"
            ).encode()
        )
        await p.stdin.drain()
        x = await asyncio.wait_for(f, 90)
        if "error" in x:
            if method == "config/read":
                raise RuntimeError("Unable to verify isolated SQLite and log paths")
            raise RuntimeError(x)
        return x["result"]

    reader = asyncio.create_task(read())
    try:
        await rpc(
            "initialize",
            {
                "clientInfo": {"name": "parallel-pgo", "version": "1"},
                "capabilities": {"experimentalApi": True},
            },
        )
        p.stdin.write(b'{"method":"initialized"}\n')
        effective = (await rpc("config/read", {"cwd": str(w)}))["config"]
        for key in ("sqlite_home", "log_dir"):
            if effective.get(key) != flags[key]:
                raise RuntimeError(
                    f"Training requires the session-local {key}; check managed settings"
                )
        active_limit = (
            effective.get("features", {})
            .get("multi_agent_v2", {})
            .get("max_concurrent_threads_per_session")
        )
        if active_limit != children + 1:
            raise RuntimeError(
                "Training needs one active thread for the root and each child"
            )
        thread = (
            await rpc(
                "thread/start",
                {
                    "cwd": str(w),
                    "model": "gpt-6-luna",
                    "modelProvider": "codex-validation",
                    "approvalPolicy": "never",
                    "sandbox": "danger-full-access",
                },
            )
        )["thread"]["id"]
        await ready(index)
        for turn in range(1, turns + 1):
            prompt = f"Isolated coding exercise, session {index}, user turn {turn}/{turns}. Work only in {w}. Preserve sorted JSON output. "
            if turn in [1, (turns + 1) // 2, turns]:
                prompt += (
                    f"Start this wave before doing your own work. Spawn exactly {children} "
                    "new default-role subagents, using gpt-6-luna, low effort and fork_turns none. "
                    f"Allocate each one slot 1 to {children}, with distinct task_names "
                    f"wave{turn}_1 through wave{turn}_{children}. In every child prompt include: "
                    f"'Your first action is to run python3 pgo_wave.py {turn} SLOT {children}, "
                    "replacing SLOT with your assigned integer. Wait for its exit if the shell "
                    "returns a running session. After it succeeds, perform "
                    "your assigned read-only audit and report the result.' Give each slot a "
                    "different bounded, useful audit of this fixture or prior scenarios. "
                    "Spawn all slots before waiting. Collect a completed result from every "
                    "child via list_agents/wait_agent (up to 30000 ms per wait) before proceeding, even if a wait "
                    "returns only some results. Do not interrupt children, use direct messaging, "
                    "send followups, or ask children to spawn agents or edit the fixture. "
                )
            else:
                prompt += "Do not spawn agents this turn; the next parallel audit batch is scheduled later in this session. "
            if turn == 1:
                prompt += "Inspect source and existing tests. You own edits: fix read_events to skip blank lines while preserving JSON errors, summarize to ignore missing/invalid/negative/bool durations and missing/empty names. Run unittest and cli sample. "
            elif turn == 2:
                prompt += f"First run this exact Code Mode cell, unchanged, on its own:\n{BENCH_CELL}\n"
                prompt += "Recall the original output-format constraint from history, add optional --min-ms CLI filtering of totals, demonstrate default and threshold 5. Run unittest. "
            else:
                prompt += f"Create scenario-{turn}.jsonl with varied valid data, verify default and --min-ms 5 output via actual tools, run unittest. Relate one result to previous turns without changing default behavior. "
            prompt += "Batch shell checks in one code-mode execution where practical; keep tool outputs short. Final answer below 80 words; finish TURN_OK only after checks pass."
            child_ids = []
            (d / f"prompt-{turn:02}.txt").write_text(prompt)
            result = await rpc(
                "turn/start",
                {"threadId": thread, "input": [{"type": "text", "text": prompt}]},
            )
            for current in [thread, *child_ids]:
                event = await asyncio.wait_for(
                    done.setdefault(current, asyncio.Queue()).get(), 900
                )
                status = event["params"]["turn"]["status"]
                if status != "completed":
                    raise RuntimeError(
                        f"Session {index} turn {turn} ended with status {status}"
                    )
            if turn == 2:
                (rollout,) = (h / "sessions").rglob(f"rollout-*-{thread}.jsonl")
                (d / "benchmark.json").write_text(
                    json.dumps({"parallel_reads_ms": benchmark_samples(rollout)})
                )
            (d / "progress.json").write_text(
                json.dumps(
                    {
                        "thread": thread,
                        "completed_turns": turn,
                        "requested_turns": turns,
                        "children": children,
                    }
                )
            )
            print(index, turn, "completed", flush=True)
    finally:
        p.stdin.close()
        await asyncio.wait_for(p.wait(), 45)
        await reader
        log.close()
        err.close()


started = time.monotonic()
waiting = set()
barrier = asyncio.Event()


async def ready(index):
    waiting.add(index)
    if len(waiting) == 3:
        barrier.set()
    await barrier.wait()


async def monitor():
    while True:
        await asyncio.sleep(1)
        count = inputs = outputs = 0
        for f in R.rglob("rollout-*.jsonl"):
            last = None
            seen = set()
            for line in f.read_text().splitlines():
                try:
                    x = json.loads(line)
                except json.JSONDecodeError:
                    continue
                v = x.get("payload", {})
                if v.get("type") == "token_count" and v.get("info"):
                    last = v["info"]["total_token_usage"]
                    key = (last["input_tokens"], last["output_tokens"])
                    if key != (0, 0):
                        seen.add(key)
            count += len(seen)
            if last:
                inputs += last["input_tokens"]
                outputs += last["output_tokens"]
        (R / "usage.json").write_text(
            json.dumps(
                {
                    "completions": count,
                    "input": inputs,
                    "output": outputs,
                    "api_equivalent_usd": inputs * 0.1 / 1e6 + outputs * 0.5 / 1e6,
                }
            )
        )
        if (
            count >= 890
            or inputs >= 100_000_000
            or outputs >= 245_000
            or inputs * 0.1 / 1e6 + outputs * 0.5 / 1e6 >= 4.9
            or time.monotonic() - started >= 3600
        ):
            raise RuntimeError("Budget/time boundary; stop all sessions")


async def main():
    bwrap = shutil.which("bwrap")
    if not bwrap:
        raise RuntimeError("PGO training requires bubblewrap (bwrap) on Linux")
    # Managed paths can override -c before app-server accepts config/read.
    sandbox = [
        bwrap,
        "--die-with-parent",
        "--unshare-pid",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]
    try:
        subprocess.run([*sandbox, "--", "/bin/true"], check=True, timeout=10)
    except (OSError, subprocess.SubprocessError) as error:
        raise RuntimeError(
            "PGO training requires working bubblewrap mount and PID namespaces"
        ) from error
    raw = R / "profiles"
    raw.mkdir(mode=0o700)
    tasks = [
        asyncio.create_task(session(i, *v, sandbox, raw))
        for i, v in enumerate([(10, 4), (15, 3), (20, 2)], 1)
    ]
    m = asyncio.create_task(monitor())
    all_sessions = asyncio.gather(*tasks)
    finished, _ = await asyncio.wait(
        [all_sessions, m], return_when=asyncio.FIRST_COMPLETED
    )
    try:
        for f in finished:
            await f
    finally:
        m.cancel()
        for t in tasks:
            t.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)


if __name__ == "__main__":
    asyncio.run(main())
