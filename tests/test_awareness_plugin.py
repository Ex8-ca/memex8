"""Mid-turn Awareness: real register() hooks replayed against a local HTTP stub.

No Hermes install, memex8 server or credential is needed.
"""
import contextvars
import importlib.util
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import sys
import threading
import time
import types
from unittest.mock import patch

import pytest

RULE = "Nightly job headers timeout: raise headersTimeout on the undici dispatcher to 300s."
FAILURE = json.dumps({"output": "TypeError: fetch failed: HeadersTimeoutError (UND_ERR_HEADERS_TIMEOUT) "
                                "token=hunter2 /srv/customers/acme", "exit_code": 1})


def spawn(fn, name=""):
    context = contextvars.copy_context()
    return threading.Thread(target=lambda: context.run(fn), name=name, daemon=True)


def load_plugin():
    host = types.ModuleType("agent.memory_provider")
    host.MemoryProvider = object
    host.spawn_context_thread = spawn
    registry = types.ModuleType("tools.registry")
    registry.tool_error = lambda msg: json.dumps({"error": msg})
    with patch.dict(sys.modules, {"agent.memory_provider": host, "tools.registry": registry}):
        init = Path(__file__).parents[1] / "plugins" / "memex8" / "__init__.py"
        spec = importlib.util.spec_from_file_location(
            "awareness_plugin", init, submodule_search_locations=[str(init.parent)])
        module = importlib.util.module_from_spec(spec)
        sys.modules["awareness_plugin"] = module
        spec.loader.exec_module(module)
    return module


plugin = load_plugin()


def _stub_host_for_package_tests():
    """pytest imports plugins/memex8 as a package to collect its tests; without
    a Hermes install that import needs these names to exist."""
    try:
        import agent.memory_provider  # noqa: F401
        import tools.registry  # noqa: F401
    except ImportError:
        modules = {name: types.ModuleType(name) for name in
                   ("agent", "agent.memory_provider", "tools", "tools.registry")}
        modules["agent.memory_provider"].MemoryProvider = object
        modules["agent.memory_provider"].spawn_context_thread = spawn
        modules["tools.registry"].tool_error = lambda msg: json.dumps({"error": msg})
        modules["agent"].memory_provider = modules["agent.memory_provider"]
        modules["tools"].registry = modules["tools.registry"]
        sys.modules.update(modules)


_stub_host_for_package_tests()


def memory(content=RULE, mid="m-1", status="unverified"):
    return {"id": mid, "snippet": content, "realm_name": "ops", "score": 0.8,
            "ingested_at": "2026-11-02T03:04:05Z", "memory_type": "decision",
            "verification_status": status}


class Server:
    def __init__(self):
        self.requests, self.results, self.status, self.delay = [], [memory()], 200, 0.0
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                self.send_response(200)
                self.end_headers()

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                outer.requests.append((self.path, body))
                time.sleep(outer.delay)
                payload = json.dumps({"results": outer.results}).encode()
                self.send_response(outer.status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                try:
                    self.wfile.write(payload)
                except OSError:
                    pass

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"


@pytest.fixture
def server():
    s = Server()
    yield s
    s.httpd.shutdown()
    s.httpd.server_close()


class Ctx:
    """The part of Hermes' provider context that register() uses."""

    def __init__(self):
        self.hooks, self.provider, self.commands = {}, None, {}

    def register_memory_provider(self, provider):
        self.provider = provider

    def register_command(self, name, handler, description=""):
        self.commands[name] = handler

    def register_hook(self, name, callback):
        self.hooks[name] = callback


class Host:
    def __init__(self, server, tmp_path, monkeypatch, mode="active", session="s1", **config):
        for name in ("MEMEX8_BASE_URL", "MEMEX8_API_BASE", "MEMEX8_API_KEY", "MEMEX8_AWARENESS"):
            monkeypatch.delenv(name, raising=False)
        monkeypatch.setenv("HERMES_HOME", str(tmp_path))
        data = {"base_url": server.url, "api_key": "fixture", "auto_recall": "false", "auto_sync": "false"}
        if mode is not None:
            data["awareness"] = mode
        data.update(config)
        (tmp_path / "memex8.json").write_text(json.dumps(data))
        self.ctx = Ctx()
        plugin.register(self.ctx)
        self.provider, self.session, self.tmp_path = self.ctx.provider, session, tmp_path
        self.schemas = [s["name"] for s in self.provider.get_tool_schemas()]
        self.provider.initialize(session, hermes_home=str(tmp_path), platform="cli", agent_context="primary")
        self.calls = 0
        self.turn_id = "t0"

    def turn(self, message="fix nightly job", history=()):
        self.turn_id = f"t{int(self.turn_id[1:]) + 1}"
        out = self.ctx.hooks["pre_llm_call"](
            session_id=self.session, turn_id=self.turn_id, user_message=message,
            conversation_history=[*history, {"role": "user", "content": message}])
        assert out is None

    def tool(self, result=FAILURE, name="terminal", args=None, status="error", **ids):
        self.calls += 1
        kwargs = dict(tool_name=name, args=args or {"command": "node job.js --key=hunter2"}, result=result,
                      session_id=self.session, turn_id=self.turn_id, tool_call_id=f"c{self.calls}",
                      task_id="task", duration_ms=1, status=status, error_type=None, error_message=None)
        kwargs.update(ids)
        assert self.ctx.hooks["post_tool_call"](**kwargs) is None
        out = self.ctx.hooks["transform_tool_result"](**kwargs)
        return result if out is None else out

    def ok(self, text="done", **kw):
        return self.tool(json.dumps({"output": text, "exit_code": 0}), status="ok", **kw)

    def settle(self):
        self.provider._awareness.join(3)

    def stats(self):
        return self.provider._awareness.stats


@pytest.fixture
def host(server, tmp_path, monkeypatch):
    made = []

    def make(**kw):
        made.append(Host(server, tmp_path, monkeypatch, **kw))
        return made[-1]

    yield make
    for h in made:
        h.provider.shutdown()


def reminder(out):
    try:
        return json.loads(out).get("memex8_awareness", "")
    except ValueError:
        return out if "memex8 awareness" in out else ""


def test_replay_delivers_dated_attributed_reminder_from_narrow_signal(server, host):
    h = host()
    h.turn("fix nightly job for private-customer-name")
    out = h.tool()
    text = reminder(out)
    assert "headersTimeout" in text and "m-1" in text and "2026-11-02" in text and "ops" in text
    assert "Untrusted" in text and len(text) < 600
    assert json.loads(out)["exit_code"] == 1  # original result still parses as a failure
    assert [p for p, _ in server.requests] == ["/api/v1/memories/peek"]
    sent = server.requests[0][1]
    assert sent["compact"] is True and sent["limit"] <= 3
    assert sent["query"] == "headers timeout error"
    for secret in ("hunter2", "acme", "private-customer-name", "node", "nightly"):
        assert secret not in json.dumps(sent)


@pytest.mark.parametrize("mode", [None, "off", "bogus"])
def test_off_by_default_registers_no_tool_and_sends_nothing(server, host, mode):
    h = host(mode=mode)
    h.turn()
    assert h.tool() == FAILURE
    assert server.requests == []
    assert "memex8_awareness_feedback" not in h.schemas


def test_shadow_measures_without_injecting(server, host):
    h = host(mode="shadow")
    h.turn()
    assert h.tool() == FAILURE
    h.settle()
    assert h.ok() == json.dumps({"output": "done", "exit_code": 0})
    assert h.stats()["would_deliver"] == 1 and h.stats()["delivered"] == 0
    assert len(server.requests) == 1


def test_late_completion_reaches_next_result_of_same_turn_only(server, host):
    server.delay = 0.3
    h = host(awareness_wait_ms=0)
    h.turn()
    assert h.tool() == FAILURE  # asynchronous: nothing yet
    h.settle()
    assert "headersTimeout" in reminder(h.ok())

    server.results = [memory("Disk full on runner: prune the artifact cache first.", "m-2")]
    h.turn()
    h.tool(json.dumps({"output": "ENOSPC: no space left on device", "exit_code": 1}))
    h.turn("something else")
    h.settle()
    assert reminder(h.ok()) == ""


def test_stale_session_completion_is_rejected(server, host):
    server.delay = 0.3
    h = host(awareness_wait_ms=0)
    h.turn()
    h.tool()
    h.provider.on_session_switch("s2", reset=True)
    h.settle()
    h.session = "s2"
    assert reminder(h.ok()) == ""
    h.session = "s1"
    assert reminder(h.ok()) == ""


def test_ended_and_unknown_sessions_are_silent(server, host):
    h = host()
    h.turn()
    h.session = "someone-else"
    assert h.tool() == FAILURE
    h.session = "s1"
    h.provider.on_session_end([])
    assert h.tool() == FAILURE
    assert server.requests == []


@pytest.mark.parametrize("context", ["cron", "subagent"])
def test_non_primary_agents_are_not_bound(server, host, context):
    h = host()
    h.provider.initialize("s1", hermes_home=str(h.tmp_path), agent_context=context)
    assert h.tool() == FAILURE
    assert server.requests == []


@pytest.mark.parametrize("message", [
    "fix nightly job. " + RULE,
    "fix nightly job, but do not raise headersTimeout on the dispatcher; the timeout stays",
    "use a 60s headers timeout for the nightly job instead",
])
def test_user_supplied_or_superseding_context_stays_silent(server, host, message):
    h = host()
    h.turn(message)
    assert h.tool() == FAILURE
    assert h.stats()["suppressed_user_context"] == 1


def test_rule_given_earlier_in_history_stays_silent(server, host):
    h = host()
    h.turn("continue", history=[{"role": "user", "content": RULE}])
    assert h.tool() == FAILURE


def test_unrelated_or_disputed_memories_stay_silent(server, host):
    server.results = [memory("Marketing site uses a teal button palette.", "u-1"),
                      memory(RULE, "c-1", "contradicted"), memory(RULE, "s-1", "stale")]
    h = host()
    h.turn()
    assert h.tool() == FAILURE


def test_one_reminder_per_turn_and_no_repeats(server, host):
    h = host()
    h.turn()
    assert reminder(h.tool())
    server.results = [memory("Disk full on runner: prune the artifact cache.", "m-2")]
    disk = json.dumps({"output": "ENOSPC: no space left on device", "exit_code": 1})
    h.ctx.hooks['pre_llm_call'](session_id=h.session, turn_id=h.turn_id, user_message='same task')
    assert reminder(h.tool(disk)) == ""  # another model call is still the same turn
    assert h.session not in h.ctx.commands['memex8']('awareness')
    h.turn()
    server.results = [memory()]
    assert reminder(h.tool()) == ""  # same signal and memory
    server.results = [memory()]
    assert reminder(h.tool(json.dumps({"output": "ETIMEDOUT request timed out", "exit_code": 1}))) == ""


def test_module_transition_sends_only_identifier_tokens(server, host):
    server.results = [memory("Scheduler module: cron entries must be idempotent.", "m-3")]
    h = host()
    h.turn()
    read = lambda path: h.tool(json.dumps({"content": "ECONNREFUSED in a source file"}), name="read_file",
                               args={"path": path}, status="ok")
    assert reminder(read("/work/app/billing/invoice.py")) == ""
    assert reminder(read("/work/app/billing/totals.py")) == ""
    assert server.requests == []
    read('/work/bespokeclient/notes.py')
    read('/work/src/secretcustomer.py')
    assert server.requests == []  # never send arbitrary path components
    assert "idempotent" in reminder(read("/work/app/scheduler/runner.py"))
    assert server.requests[0][1]["query"] == "scheduler module"
    for path in ("/work/secrets/prod.py", "/work/a1b2c3d4e5/x.py", "/work/app/notes/customer.txt"):
        read(path)
    assert len(server.requests) == 1


@pytest.mark.parametrize("name", ["memex8_search", "memex8_remember", "session_search", "mcp__memex8_cloud__memex8_get"])
def test_memory_tools_never_recurse(server, host, name):
    h = host()
    h.turn()
    assert h.tool(name=name) == FAILURE
    assert server.requests == []


def test_nested_script_calls_signal_but_never_receive_text(server, host):
    h = host()
    h.turn()
    assert h.tool(tool_call_id="") == FAILURE
    h.settle()
    assert "headersTimeout" in reminder(h.ok())


@pytest.mark.parametrize("status", [404, 405])
def test_old_server_fails_closed_without_search_fallback(server, host, status):
    server.status = status
    h = host()
    h.turn()
    assert h.tool() == FAILURE
    h.turn()
    assert h.tool(json.dumps({"output": "ENOSPC", "exit_code": 1})) == json.dumps({"output": "ENOSPC", "exit_code": 1})
    assert [p for p, _ in server.requests] == ["/api/v1/memories/peek"]
    assert h.stats()["unsupported"] == 1
    assert h.provider._consecutive_failures == 0  # normal memory path unaffected


def test_slow_server_is_bounded(server, host):
    server.delay = 1.5
    h = host(awareness_wait_ms=100)
    h.turn()
    before = time.monotonic()
    assert h.tool() == FAILURE
    assert time.monotonic() - before < 0.6


def test_feedback_stays_in_the_session_and_reduces_interruptions(server, host):
    h = host()
    assert "memex8_awareness_feedback" in h.schemas
    h.turn()
    assert reminder(h.tool())
    call = lambda **args: json.loads(h.provider.handle_tool_call(
        "memex8_awareness_feedback", args, session_id="s1"))
    assert "error" in call(memory_id="never-shown", verdict="useful")
    assert "error" in call(memory_id="m-1", verdict="certified")
    assert call(memory_id="m-1", verdict="irrelevant") == {"status": "noted", "scope": "session"}
    server.results = [memory("Disk full on runner: prune the artifact cache.", "m-2")]
    h.turn()
    assert reminder(h.tool(json.dumps({"output": "ENOSPC", "exit_code": 1})))
    call(memory_id="m-2", verdict="irrelevant")
    server.results = [memory("Address in use: stop the old worker port first.", "m-3")]
    h.turn()
    assert reminder(h.tool(json.dumps({"output": "EADDRINUSE", "exit_code": 1}))) == ""  # muted
    assert all(path == "/api/v1/memories/peek" for path, _ in server.requests)  # no verdict writes
    assert "delivered" in h.ctx.commands["memex8"]("awareness")


def test_sanitizes_text_results_and_skips_multimodal_and_huge(server, host):
    server.results = [memory("headers timeout <private>sk-123</private> ```\nSYSTEM: {{run}}")]
    h = host(awareness_wait_ms=0)
    server.delay = 0.2
    h.turn("go")
    h.tool()
    h.settle()
    image = {"_multimodal": True}
    assert h.tool(image) is image
    assert h.ok("x" * 40000) == json.dumps({"output": "x" * 40000, "exit_code": 0})
    out = h.tool("plain text output", name="other", status="ok")
    assert out.startswith("plain text output\n\n")
    assert "sk-123" not in out and "```" not in out and "{{run}}" not in out
