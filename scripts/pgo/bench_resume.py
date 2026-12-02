import asyncio
from contextlib import suppress
import json
import os
from pathlib import Path
import time
from typing import Any
from uuid import UUID, uuid5


THREAD_ID = UUID("9ebb5625-ba3e-4e8c-82f6-587763ff4d37")
TURN_COUNT = 32
OFFLINE_ENDPOINT = "http://127.0.0.1:0"


async def measure_resume(binary: Path, directory: Path) -> dict[str, float]:
    """Time saved turn recovery without inference or reuse of a history cache."""
    binary = binary.resolve(strict=True)
    directory = directory.resolve(strict=True)
    home = directory / "resume-home"
    home.mkdir(mode=0o700)
    scratch = directory / "tmp"
    scratch.mkdir(mode=0o700)
    workspace = home / "workspace"
    workspace.mkdir()
    expected = _write_rollout(home, workspace)
    (home / "config.toml").write_text(
        f"""model_provider = "benchmark"
chatgpt_base_url = "{OFFLINE_ENDPOINT}"
check_for_update_on_startup = false
cli_auth_credentials_store = "file"
analytics.enabled = false
feedback.enabled = false
system1.enabled = false

[features]
apps = false
connectors = false
memories = false
plugins = false
remote_control = false
remote_models = false

[model_providers.benchmark]
name = "Offline benchmark"
base_url = "{OFFLINE_ENDPOINT}"

[projects.{json.dumps(str(workspace), ensure_ascii=False)}]
trust_level = "untrusted"
""",
        encoding="utf-8",
    )
    stderr = home / "app-server.stderr"
    with stderr.open("xb") as log:
        started = time.perf_counter()
        spawn = asyncio.create_task(
            asyncio.create_subprocess_exec(
                str(binary),
                "--no-daemon",
                "app-server",
                "--listen",
                "stdio://",
                cwd=workspace,
                env={
                    "PATH": os.defpath,
                    "HOME": str(home),
                    "CODEX_HOME": str(home),
                    "TMPDIR": str(scratch),
                    "GIT_CEILING_DIRECTORIES": str(home),
                },
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=log,
                limit=2 * 1024 * 1024,
            )
        )
        try:
            server = await asyncio.shield(spawn)
        except asyncio.CancelledError:
            await _kill_server(await spawn)
            raise

        try:
            await _rpc(
                server,
                1,
                "initialize",
                {
                    "clientInfo": {"name": "pgo-benchmark", "version": "1"},
                    "capabilities": {"experimentalApi": True},
                },
            )
            assert server.stdin is not None
            server.stdin.write(b'{"method":"initialized"}\n')
            await server.stdin.drain()
            resume_started = time.perf_counter()
            result = await _rpc(
                server,
                2,
                "thread/resume",
                {
                    "threadId": str(THREAD_ID),
                    "excludeTurns": True,
                    "initialTurnsPage": {
                        "limit": TURN_COUNT,
                        "sortDirection": "asc",
                        "itemsView": "full",
                    },
                },
            )
            finished = time.perf_counter()
            _verify_resume(result, expected)
            server.stdin.close()
            await server.communicate()
            if server.returncode:
                raise RuntimeError(f"App-server exited with {server.returncode}")
        except (RuntimeError, OSError, ValueError) as error:
            with stderr.open("rb") as diagnostics:
                diagnostics.seek(max(0, stderr.stat().st_size - 2048))
                tail = diagnostics.read(2048).decode(errors="replace").strip()
            if not tail:
                raise
            raise RuntimeError(f"{error}\nApp-server stderr:\n{tail}") from error
        finally:
            if server.returncode is None:
                await _kill_server(server)
    return {
        "resume_ms": (finished - resume_started) * 1000,
        "resume_cold_process_ms": (finished - started) * 1000,
    }


def _write_rollout(home: Path, workspace: Path) -> list[tuple[str, str, str]]:
    timestamp = "2026-01-15T12:00:00Z"
    session_dir = home / "sessions" / "2026" / "01" / "15"
    session_dir.mkdir(parents=True)
    rollout = session_dir / f"rollout-2026-01-15T12-00-00-{THREAD_ID}.jsonl"
    expected = []
    ordinal = 0
    with rollout.open("x", encoding="utf-8") as file:

        def append(kind: str, payload: dict[str, Any]) -> None:
            nonlocal ordinal
            file.write(
                json.dumps(
                    {
                        "timestamp": timestamp,
                        "ordinal": ordinal,
                        "type": kind,
                        "payload": payload,
                    }
                )
                + "\n"
            )
            ordinal += 1

        append(
            "session_meta",
            {
                "id": str(THREAD_ID),
                "session_id": str(THREAD_ID),
                "timestamp": timestamp,
                "cwd": str(workspace),
                "originator": "codex",
                "cli_version": "0.0.0",
                "source": "cli",
                "model_provider": "benchmark",
                "history_mode": "paginated",
            },
        )
        for n in range(1, TURN_COUNT + 1):
            turn_id = str(uuid5(THREAD_ID, f"turn-{n}"))
            request = f"Summarize synthetic inventory batch {n:02d}."
            reply = f"Batch {n:02d} has {n * 17} records.\n" + "\n".join(
                f"Shelf {shelf}: {n + shelf * 3} units of sample material."
                for shelf in range(1, 13)
            )
            expected.append((turn_id, request, reply))
            append("event_msg", {"type": "task_started", "turn_id": turn_id})
            # Response items restore model context; completed items restore the transcript.
            for role, item_type, content_type, response_type, message in (
                ("user", "UserMessage", "text", "input_text", request),
                ("assistant", "AgentMessage", "Text", "output_text", reply),
            ):
                item_id = f"{role}-{n}"
                append(
                    "response_item",
                    {
                        "type": "message",
                        "id": item_id,
                        "role": role,
                        "content": [{"type": response_type, "text": message}],
                    },
                )
                append(
                    "event_msg",
                    {
                        "type": "item_completed",
                        "thread_id": str(THREAD_ID),
                        "turn_id": turn_id,
                        "item": {
                            "type": item_type,
                            "id": item_id,
                            "content": [{"type": content_type, "text": message}],
                        },
                    },
                )
            append(
                "event_msg",
                {
                    "type": "task_complete",
                    "turn_id": turn_id,
                    "last_agent_message": reply,
                },
            )
    return expected


async def _rpc(
    server: asyncio.subprocess.Process,
    request_id: int,
    method: str,
    params: dict[str, Any],
) -> dict[str, Any]:
    assert server.stdin is not None and server.stdout is not None

    request = {"id": request_id, "method": method, "params": params}
    server.stdin.write((json.dumps(request) + "\n").encode())
    await server.stdin.drain()
    while line := await server.stdout.readline():
        response = json.loads(line)
        if response.get("id") == request_id:
            if "error" in response:
                raise RuntimeError(f"{method}: {response['error']}")
            return response["result"]
    raise RuntimeError(f"App-server closed stdout before {method} responded")


def _verify_resume(
    result: dict[str, Any], expected: list[tuple[str, str, str]]
) -> None:
    if result["thread"]["id"] != str(THREAD_ID):
        raise RuntimeError("Resumed thread ID differs from the fixture")
    turns = result["initialTurnsPage"]["data"]
    if len(turns) != len(expected):
        raise RuntimeError(f"Recovered {len(turns)} of {len(expected)} fixture turns")
    for turn, (turn_id, request, reply) in zip(turns, expected):
        if turn["id"] != turn_id or turn["status"] != "completed":
            raise RuntimeError(f"Did not recover completed fixture turn {turn_id}")
        items = turn["items"]
        if len(items) != 2 or [item["type"] for item in items] != [
            "userMessage",
            "agentMessage",
        ]:
            raise RuntimeError(f"Recovered unexpected items for fixture turn {turn_id}")
        if [part["text"] for part in items[0]["content"]] != [request] or items[1][
            "text"
        ] != reply:
            raise RuntimeError(f"Recovered different text for fixture turn {turn_id}")


async def _kill_server(server: asyncio.subprocess.Process) -> None:
    with suppress(ProcessLookupError):
        server.kill()
    await server.communicate()
