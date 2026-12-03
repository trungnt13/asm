import json
import threading
from collections.abc import Iterator
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

_TURNS = (
    ("sample.jsonl", {"read": 2, "shell": 10}),
    ("followup.jsonl", {"read": 4, "search": 5, "shell": 9, "write": 12}),
)
_PROMPTS = (
    "Audit sample.jsonl against the CLI. Report tools totaling at least 5 ms.",
    "Repeat the audit with followup.jsonl at the same threshold.",
)


@contextmanager
def scripted_workflow(work: Path) -> Iterator[tuple[str, tuple[str, ...]]]:
    """Serve deterministic model replies for a local Code Mode exercise.

    Normal exit requires verified tool output from every turn.
    """
    (work / "followup.jsonl").write_text(
        '{"tool":"search","duration_ms":3}\n'
        '{"tool":"shell","duration_ms":2}\n'
        '{"tool":"search","duration_ms":2}\n'
        '{"tool":"read","duration_ms":4}\n'
        '{"tool":"write","duration_ms":12}\n'
        '{"tool":"shell","duration_ms":7}\n',
        encoding="utf-8",
    )
    step = 0
    failure = None

    class Responses(BaseHTTPRequestHandler):
        timeout = 5

        def log_message(self, format, *args):
            pass

        def do_POST(self):
            nonlocal step, failure
            try:
                if self.path != "/v1/responses" or "Authorization" in self.headers:
                    raise ValueError("Expected an unauthenticated Responses request")
                length = int(self.headers["Content-Length"])
                item = _scripted_item(step, json.loads(self.rfile.read(length)))
            except (KeyError, OSError, TypeError, ValueError) as error:
                failure = failure or f"Scripted request {step + 1}: {error}"
                self.send_error(400, explain=failure)
                return
            response = {"id": f"pgo-response-{step + 1}"}
            events = (
                dict(type="response.created", response=response),
                dict(type="response.output_item.done", item=item),
                dict(type="response.completed", response=response),
            )
            body = "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            step += 1

    with HTTPServer(("127.0.0.1", 0), Responses) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.1,))
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1", _PROMPTS
        finally:
            server.shutdown()
            thread.join()
    if failure is not None:
        raise RuntimeError(failure)
    if step != 2 * len(_TURNS):
        raise RuntimeError(f"Verified only {step // 2} of {len(_TURNS)} scripted turns")


def _scripted_item(step: int, request: dict) -> dict:
    turn, returning_output = divmod(step, 2)
    if turn >= len(_TURNS):
        raise ValueError("Unexpected request after the last scripted turn")
    filename, totals = _TURNS[turn]
    call_id = f"pgo-audit-{turn + 1}"
    if not returning_output:
        if not any(
            t.get("type") == "custom" and t.get("name") == "exec"
            for t in request["tools"]
        ):
            raise ValueError("Code Mode exec was not advertised")
        # Each command waits for its peer before reading, so serial dispatch fails.
        wave = f"timeout 8s python3 -B pgo_wave.py {turn + 1}"
        commands = [
            f"{wave} 1 2 && cat {filename}",
            f"{wave} 2 2 && python3 -B cli.py {filename}",
        ]
        code = f"const commands = {json.dumps(commands)};\n"
        code += r"""
const [rows, summary] = await Promise.all(commands.map(
  cmd => tools.exec_command({ cmd, login: false, max_output_tokens: 256 })
));
if (rows.exit_code !== 0 || summary.exit_code !== 0) {
  throw new Error("Parallel JSONL audit commands did not finish successfully");
}
const parsed = Object.create(null);
for (const line of rows.output.trim().split("\n")) {
  const { tool, duration_ms } = JSON.parse(line);
  parsed[tool] = (parsed[tool] ?? 0) + duration_ms;
}
const cli = JSON.parse(summary.output);
const atLeastFive = Object.fromEntries(Object.entries(parsed).filter(([, ms]) => ms >= 5));
text(JSON.stringify({ parsed, cli, atLeastFive }));
"""
        return dict(type="custom_tool_call", name="exec", call_id=call_id, input=code)

    (output,) = [
        i["output"]
        for i in request["input"]
        if i.get("type") == "custom_tool_call_output" and i.get("call_id") == call_id
    ]
    header, result = output
    if not header["text"].startswith("Script completed\n"):
        raise ValueError(f"Code Mode did not complete {call_id}")
    filtered = {tool: ms for tool, ms in totals.items() if ms >= 5}
    expected = dict(parsed=totals, cli=totals, atLeastFive=filtered)
    if json.loads(result["text"]) != expected:
        raise ValueError(f"Incorrect JSONL audit totals for {call_id}")
    summary = ", ".join(f"{tool}: {ms} ms" for tool, ms in filtered.items())
    content = [dict(type="output_text", text=f"CLI agrees. At least 5 ms: {summary}.")]
    return dict(
        type="message", role="assistant", id=f"pgo-msg-{turn + 1}", content=content
    )
