"""Measure Code Mode through the packaged CLI without a live model."""

import asyncio
import json
import os
import signal
from contextlib import suppress
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread
from time import perf_counter_ns


CELL_METRICS = ("first_cell_dispatch_ms", "warm_read_batch_ms")
CELL_OUTPUTS = [["cold"], ["cold", "alpha", "bravo", "charlie", "delta"]]
CELL_SOURCES = [
    """
const read = await tools.exec_command({cmd: 'cat cold.txt', max_output_tokens: 32, login: false});
if (read.exit_code !== 0 || read.session_id != null) throw Error(JSON.stringify(read));
store('cold', read.output);
text(JSON.stringify([read.output]));
""",
    """
const reads = await Promise.all(['alpha', 'bravo', 'charlie', 'delta'].map(name =>
    tools.exec_command({cmd: `cat ${name}.txt`, max_output_tokens: 32, login: false})));
if (reads.some(read => read.exit_code !== 0 || read.session_id != null)) throw Error(JSON.stringify(reads));
text(JSON.stringify([load('cold'), ...reads.map(read => read.output)]));
""",
]


async def measure_cells(binary: Path, directory: Path) -> dict[str, float]:
    """Time the first useful cell in a fresh CLI with host prewarm enabled.

    - The first result has separate timers for CLI launch and loopback dispatch.
    - The warm cell reuses the same session and starts four independent reads.
    - All timers end when the verified result arrives on loopback.
    """
    home = directory / "home"
    home.mkdir(mode=0o700)
    work = directory / "work"
    work.mkdir(mode=0o700)
    scratch = directory / "tmp"
    scratch.mkdir(mode=0o700)
    for marker in CELL_OUTPUTS[-1]:
        (work / f"{marker}.txt").write_text(marker)

    timings = {}
    errors = []
    call_started = None
    launch_started = None
    step = 0

    class Responses(BaseHTTPRequestHandler):
        timeout = 2

        def log_message(self, *_):
            pass

        def do_POST(self):
            nonlocal call_started, step
            try:
                if self.path != "/v1/responses" or self.headers.get("Authorization"):
                    raise ValueError("unexpected offline Responses request")
                body = self.rfile.read(int(self.headers["Content-Length"]))
                arrived = perf_counter_ns()
                request = json.loads(body)
                if call_started is None:
                    if not any(
                        tool.get("type") == "custom" and tool.get("name") == "exec"
                        for tool in request["tools"]
                    ):
                        raise ValueError(
                            "the CLI did not advertise the Code Mode exec tool"
                        )
                elif step < len(CELL_METRICS):
                    verify_output(request["input"], step)
                    timings[CELL_METRICS[step]] = (arrived - call_started) / 1e6
                    if step == 0:
                        assert launch_started is not None
                        timings["launch_to_first_cell_ms"] = (
                            arrived - launch_started
                        ) / 1e6
                    step += 1
                else:
                    raise ValueError("unexpected extra Responses continuation")
            except (KeyError, TypeError, ValueError) as error:
                errors.append(str(error))
                self.send_error(400, "Offline benchmark request verification failed")
                return

            response = scripted_response(step)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(response)))
            self.end_headers()
            if step < len(CELL_METRICS):
                call_started = perf_counter_ns()
            self.wfile.write(response)

    with HTTPServer(("127.0.0.1", 0), Responses) as server:
        url = f"http://127.0.0.1:{server.server_port}"
        # The fixture runs only fixed reads. Do not mix host sandbox setup into this timing.
        (home / "config.toml").write_text(f"""
model = "offline-benchmark"
model_provider = "offline"
approval_policy = "never"
sandbox_mode = "danger-full-access"
web_search = "disabled"
check_for_update_on_startup = false
chatgpt_base_url = "{url}"

[features]
code_mode = true
code_mode_only = true
code_mode_prewarm = true
plugins = false
shell_snapshot = false

[model_providers.offline]
name = "Offline benchmark fixture"
base_url = "{url}/v1"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
supports_websockets = false
""")
        worker = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01})
        worker.start()
        try:
            with (directory / "cli.log").open("wb") as log:
                launch_started = perf_counter_ns()
                process = await asyncio.create_subprocess_exec(
                    binary,
                    "--no-daemon",
                    "exec",
                    "--ephemeral",
                    "--skip-git-repo-check",
                    "--json",
                    "Read the local benchmark fixtures with Code Mode.",
                    cwd=work,
                    env={
                        "PATH": os.defpath,
                        "HOME": str(home),
                        "CODEX_HOME": str(home),
                        "TMPDIR": str(scratch),
                    },
                    stdin=asyncio.subprocess.DEVNULL,
                    stdout=log,
                    stderr=asyncio.subprocess.STDOUT,
                    start_new_session=True,
                )
                try:
                    status = await process.wait()
                finally:
                    if process.returncode is None:
                        # The host has its own process group and exits when its stdio closes.
                        with suppress(ProcessLookupError):
                            os.killpg(process.pid, signal.SIGKILL)
                        await process.wait()
        finally:
            server.shutdown()
            worker.join()

    if errors:
        raise RuntimeError(f"offline Code Mode verification failed: {errors[0]}")
    if status or step != len(CELL_METRICS):
        log_tail = (directory / "cli.log").read_text(errors="replace")[-3000:]
        raise RuntimeError(
            f"offline Code Mode CLI exited with status {status}:\n{log_tail}"
        )
    return timings


def verify_output(items, step):
    matching = [
        item["output"]
        for item in items
        if item.get("type") == "custom_tool_call_output"
        and item.get("call_id") == f"cell-{step}"
    ]
    if len(matching) != 1:
        raise ValueError(f"missing or duplicate output for cell {step}")
    output = matching[0]
    if (
        not isinstance(output, list)
        or len(output) != 2
        or not output[0].get("text", "").startswith("Script completed\n")
        or json.loads(output[1]["text"]) != CELL_OUTPUTS[step]
    ):
        raise ValueError(f"cell {step} returned unexpected output: {output!r}")


def scripted_response(step):
    if step < len(CELL_SOURCES):
        item = {
            "type": "custom_tool_call",
            "name": "exec",
            "call_id": f"cell-{step}",
            "input": CELL_SOURCES[step],
        }
    else:
        item = {
            "type": "message",
            "role": "assistant",
            "id": "fixture-complete",
            "content": [{"type": "output_text", "text": "Benchmark complete."}],
        }
    response = {"id": f"offline-{step}"}
    events = [
        {"type": "response.created", "response": response},
        {"type": "response.output_item.done", "item": item},
        {"type": "response.completed", "response": response},
    ]
    return "".join(
        f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events
    ).encode()
