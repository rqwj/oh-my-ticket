"""Fake Codex server/TUI and U19 workers. Production uses tungstenite."""
import base64
from contextlib import contextmanager
import hashlib
import json
import os
import re
import signal
import socket
import struct
import subprocess
import sys
import time
import tomllib
from pathlib import Path

def record(name, value):
    path = root / name
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value))
    tmp.replace(path)

def master_mcp_env(server):
    env = os.environ.copy()
    for key in ("OMT_MASTER_EXEC", "OMT_RUNTIME_DIR"):
        env.pop(key, None)
        if key in server.get("env_vars", []) and key in os.environ:
            env[key] = os.environ[key]
    return env

@contextmanager
def mcp_tools(server, env):
    """Keep the injected MCP bridge alive for dependent claim/report or start/stop calls."""
    with subprocess.Popen([server["command"], *server["args"]], env=env, text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as bridge:
        next_id = 0
        def request(method, params):
            nonlocal next_id
            next_id += 1
            print(json.dumps({"jsonrpc": "2.0", "id": next_id, "method": method,
                              "params": params}), file=bridge.stdin, flush=True)
            for line in bridge.stdout:
                reply = json.loads(line)
                if reply.get("id") == next_id:
                    return reply["result"]
            raise EOFError(f"MCP closed during {method}")

        def raw_call(name, **args):
            return request("tools/call", {"name": name, "arguments": args})

        def call(name, **args):
            result = raw_call(name, **args)
            assert result["isError"] is False, (name, result["content"])
            return json.loads(result["content"][0]["text"])

        call.raw = raw_call

        try:
            request("initialize", {"protocolVersion": "2024-11-05", "capabilities": {},
                                   "clientInfo": {"name": "u19-fixture", "version": "1"}})
            print('{"jsonrpc":"2.0","method":"notifications/initialized"}',
                  file=bridge.stdin, flush=True)
            yield call
        finally:
            bridge.stdin.close()
            try:
                bridge.wait(timeout=5)
            except subprocess.TimeoutExpired:
                bridge.kill()

def fake_worker(harness):
    claim_and_wait = harness == "pi_wait"
    if claim_and_wait:
        harness = "pi"
    if "--version" in sys.argv:
        print(f"{harness} fake-u19")
        return
    if "models" in sys.argv or "--list-models" in sys.argv:
        print({"omp": "fixture (1)\n│ test-model │ 1K │",
               "pi": "provider model context\nfixture test-model 1K",
               "opencode": "fixture/test-model"}[harness])
        return
    assert os.environ["OMT_EXEC_ID"] and "OMT_MASTER_EXEC" not in os.environ
    if claim_and_wait:
        prompt = next(arg for arg in sys.argv if "run__claim with homeId" in arg)
        home_id, run_id = re.search(r'run__claim with homeId "([^"]+)" and runId "([^"]+)"', prompt).groups()
        config = json.loads((Path.cwd() / ".pi/mcp.json").read_text())
        with mcp_tools(config["mcpServers"]["omt"], os.environ) as call:
            claim = call("run__claim", homeId=home_id, runId=run_id)
            assert claim["claimed"] is True, claim
            # Hold a real claimed item until the owning master stops this process.
            # No model service or user credentials are involved.
            time.sleep(120)
        return
    if harness == "claude":
        # Use the actual launch prompt and the worker's own injected MCP actor.
        prompt = next(arg for arg in sys.argv if "run__claim with homeId" in arg)
        home_id, run_id = re.search(r'run__claim with homeId "([^"]+)" and runId "([^"]+)"', prompt).groups()
        config = json.loads(Path(sys.argv[sys.argv.index("--mcp-config") + 1]).read_text())
        with mcp_tools(config["mcpServers"]["omt-exec"], os.environ) as call:
            target = {"homeId": home_id, "runId": run_id}
            claim = call("run__claim", **target)
            call("run__report", **target, nodeId=claim["item"]["nodeId"],
                 leaseToken=claim["lease"]["token"], outcome="done", note="U19 completed ticket")
        event = {"type": "assistant", "message": {"role": "assistant", "content": [
            {"type": "text", "text": "U19 completed ticket"}]}}
    elif harness == "pi":
        event = {"type": "agent_end", "messages": [{"role": "assistant", "stopReason": "error",
                  "errorMessage": "U19 simulated provider failure"}], "willRetry": False}
    elif harness == "omp":
        event = {"type": "message_update", "assistantMessageEvent": {
            "type": "text_end", "content": "U19 exiting without claim"}}
    else:
        assert harness == "opencode"
        event = {"type": "text", "part": {"type": "text", "text": "U19 waiting for stop"}}
    print(json.dumps(event), flush=True)
    if harness == "opencode":
        time.sleep(120)

if sys.argv[1:2] == ["worker"]:
    fake_worker(sys.argv[2])
    sys.exit(0)
if "--version" in sys.argv:
    print("codex fake-u17")
    sys.exit(0)

root = Path(os.environ["OMT_U17_EVIDENCE"])
mode = os.environ.get("OMT_U17_MODE", "normal")

def dispatch_worker(server):
    task = json.loads((root / "matrix-task.json").read_text())
    harness = task["harness"]
    with mcp_tools(server, master_mcp_env(server)) as call:
        listing = call("harness__list")
        discovered = next(entry for entry in listing["harnesses"] if entry["id"] == harness)
        models = call("harness__models", harness=harness)
        policy = call("exec__policy")
        worker = call("exec__start", **task)
        record("worker-result.json", worker)  # Panic-safe Rust fixture cleanup.
        target = {"execId": worker["execId"]}
        stopped = None
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            status = call("exec__status", **target)
            tail = call("exec__tail", **target)
            if not stopped and harness == "opencode" and any(
                event.get("text") == "U19 waiting for stop" for event in tail["events"]
            ):
                stopped = call("exec__stop", **target)
            if status["agent"]["status"] in ("exited", "failed", "killed") and tail["done"]:
                break
            time.sleep(.05)
        else:
            raise TimeoutError(f"{harness} did not settle")
        rows = call("exec__list", homeId=task["homeId"])["execs"]
        run_target = {"homeId": task["homeId"], "runId": worker["runId"]}
        run = call("run__get", **run_target)
        canceled = None
        if stopped:
            # Stopping a process preserves its pending run until explicitly canceled.
            call("run__control", **run_target, action="cancel")
            canceled = call("run__get", **run_target)["run"]["status"]
        record("matrix-result.json", {"discovered": discovered, "models": models["models"],
               "policy": policy["policy"], "status": status, "tail": tail, "stop": stopped,
               "listed": next(row for row in rows if row["execId"] == worker["execId"]),
               "run": run, "afterCancel": canceled})

def mcp_call(server, variant="valid"):
    env = master_mcp_env(server)
    if variant == "missing":
        env.pop("OMT_MASTER_EXEC", None)
    args = list(server["args"])
    if variant == "actor":
        args[args.index("--actor") + 1] = "master:exec-mismatched"
    messages = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "fake-codex", "version": "1"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
    ]
    if variant == "valid" and (root / "children.json").exists():
        children = json.loads((root / "children.json").read_text())
        for ident, tool, arguments in [(3, "exec__status", {"execId": children["own"]}), (4, "exec__stop", {"execId": children["own"]}), (5, "exec__stop", {"execId": children["other"]}), (6, "exec__list", {})]:
            messages.append({"jsonrpc": "2.0", "id": ident, "method": "tools/call", "params": {"name": tool, "arguments": arguments}})
    if variant == "valid" and (root / "worker-task.json").exists():
        if not (root / "worker-result.json").exists():
            messages.append({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"exec__start","arguments":json.loads((root / "worker-task.json").read_text())}})
        else:
            worker = json.loads((root / "worker-result.json").read_text())
            messages.extend([{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"exec__status","arguments":{"execId":worker["execId"]}}}, {"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"exec__list","arguments":{}}}])
            if (root / "stop-worker").exists():
                messages.append({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"exec__stop","arguments":{"execId":worker["execId"]}}})
    record("stage.json", {"stage": "mcp", "variant": variant})
    result = subprocess.run([server["command"]] + args, input="".join(json.dumps(m)+"\n" for m in messages), text=True, capture_output=True, env=env, timeout=20)
    record("mcp-"+variant+".json", {"returncode": result.returncode})
    responses = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
    if variant == "valid" and (root / "children.json").exists():
        record("children-" + os.environ["OMT_MASTER_EXEC"].split("/")[-1] + ".json", {str(r["id"]): r for r in responses if isinstance(r.get("id"), int) and r["id"] >= 3})
    if variant == "valid" and (root / "worker-task.json").exists():
        record("worker-check-" + os.environ["OMT_MASTER_EXEC"].split("/")[-1] + ".json", {str(r["id"]):r for r in responses if isinstance(r.get("id"),int) and r["id"] >= 7})
        started = next((r for r in responses if r.get("id") == 7), None)
        if started:
            assert started["result"].get("isError") is not True, started
            record("worker-result.json", json.loads(started["result"]["content"][0]["text"]))
    listing = next((r for r in responses if r.get("id") == 2), {})
    return [t["name"] for t in listing.get("result", {}).get("tools", [])]

def configuration():
    config = {}
    args = iter(sys.argv[1:])
    for arg in args:
        if arg in ("-c", "--config"):
            assignment = next(args)
        elif arg.startswith("--config="):
            assignment = arg[len("--config="):]
        else:
            continue
        key, value = assignment.split("=", 1)
        path = key.split(".")
        target = config
        for part in path[:-1]:
            target = target.setdefault(part, {})
        target[path[-1]] = tomllib.loads("v="+value)["v"]
    return config

config = configuration()
if "app-server" in sys.argv and "OMT_MASTER_EXEC" not in os.environ:
    calls = []
    for line in sys.stdin:
        request = json.loads(line)
        calls.append(request.get("method"))
        record("probe.json", {"calls": calls, "pid": os.getpid(), "worker": "OMT_EXEC_ID" in os.environ, "master": "OMT_MASTER_EXEC" in os.environ, "token": "OMT_CODEX_REMOTE_TOKEN" in os.environ, "hostThread": "CODEX_THREAD_ID" in os.environ, "hostMessaging": "CLAUDE_CODE_MESSAGING_TOKEN" in os.environ, "providerAuth": os.environ.get("OPENAI_API_KEY") == "fake-provider-auth"})
        if request.get("method") == "initialize":
            print(json.dumps({"id": request["id"], "result": {}}), flush=True)
        elif request.get("method") == "thread/read":
            reference = request["params"]["threadId"]
            saved = json.loads((root / "saved.json").read_text()) if (root / "saved.json").exists() else []
            if (root / "probe-timeout").exists(): time.sleep(120)
            if reference in saved and not (root / "probe-fail").exists():
                print(json.dumps({"id": request["id"], "result": {"thread": {"id": "wrong-thread" if (root / "probe-mismatch").exists() else reference, "ephemeral": (root / "probe-ephemeral").exists()}}}), flush=True)
            else:
                print(json.dumps({"id": request["id"], "error": {"code": -32600, "message": "SECRET_PROVIDER_ERROR"}}), flush=True)
    sys.exit(0)

if "app-server" in sys.argv:
    record("server.json", {"pid": os.getpid(), "pgid": os.getpgrp(), "argv": sys.argv[1:], "config": config,
        "snapshot": os.environ.get("OMT_U17_SNAPSHOT"), "binary": os.environ.get("OMT_U17_BINARY"),
        "term": os.environ.get("TERM"), "colorterm": os.environ.get("COLORTERM"),
        "master": os.environ.get("OMT_MASTER_EXEC"), "worker": "OMT_EXEC_ID" in os.environ,
        "hasToken": "OMT_CODEX_REMOTE_TOKEN" in os.environ, "hasHostThread": "CODEX_THREAD_ID" in os.environ})
    if mode == "stdin_stall":
        record("server-stalled.json", {"notReading": True})
        time.sleep(120)
    if mode == "server_exit":
        # Both processes must actually start before this intentional failure.
        # Otherwise a supervisor/configuration failure could mimic the case.
        deadline = time.monotonic() + 20
        while not (root / "tui.json").exists():
            assert time.monotonic() < deadline, "TUI did not start"
            time.sleep(.01)
        record("fault.json", {"mode": mode, "phase": "tui_started", "exitCode": 17})
        sys.exit(17)
    if mode in ("stubborn", "shutdown_stubborn"):
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        child = subprocess.Popen([sys.executable, "-c", "import signal,time; signal.signal(signal.SIGTERM,signal.SIG_IGN); signal.signal(signal.SIGHUP,signal.SIG_IGN); time.sleep(120)"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        record("grandchild.json", {"pid": child.pid})
    for line in sys.stdin:
        request = json.loads(line)
        if request.get("method") == "initialize":
            server = config["mcp_servers"]["omt-exec"]
            if mode == "bad_json":
                print("this-is-not-json ENV_VALUE_MUST_NOT_LEAK_731", flush=True)
                record("fault.json", {"mode": mode, "phase": "initialize", "requestId": request["id"]})
                continue
            if mode == "mcp_failure":
                assert server["required"] is True
                print(json.dumps({"id": request["id"], "error": {"code": -1, "message": "required MCP failed"}}), flush=True)
                record("fault.json", {"mode": mode, "phase": "initialize", "requestId": request["id"], "required": server["required"]})
                sys.exit(19)
            tools = {kind: mcp_call(server, kind) for kind in ("valid", "actor", "missing")}
            hook = config["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            completed = subprocess.run(hook, shell=True, input="{}", text=True, capture_output=True, timeout=10)
            record("tools.json", {"tools": tools, "hookCode": completed.returncode, "hook": json.loads(completed.stdout) if completed.returncode == 0 else None})
            print(json.dumps({"id": request["id"], "result": {"userAgent": "fake-codex"}}), flush=True)
        elif request.get("method") == "thread/resume":
            reference = request["params"]["threadId"]
            if (root / "resume-fail").exists():
                print(json.dumps({"id": request["id"], "error": {"code": -32600, "message": "SECRET_PROVIDER_ERROR"}}), flush=True)
            else:
                print(json.dumps({"id": request["id"], "result": {"thread": {"id": reference, "ephemeral": False}}}), flush=True)
        elif request.get("method") == "thread/unsubscribe":
            print(json.dumps({"id": request["id"], "result": {"status": "unsubscribed"}}), flush=True)
        elif request.get("method") == "turn/start":
            if mode == "u18_scope":
                try:
                    with mcp_tools(config["mcp_servers"]["omt-exec"], master_mcp_env(config["mcp_servers"]["omt-exec"])) as call:
                        results = [call.raw(item["tool"], **item.get("arguments", {}))
                                   for item in request["params"]["scopeCalls"]]
                    record("scope-" + request["params"]["scopeLabel"] + ".json",
                           {"master": os.environ["OMT_MASTER_EXEC"], "results": results})
                except Exception as error:
                    record("matrix-error.json", {"failure": str(error)})
                    raise
            elif mode.startswith("u19_"):
                try:
                    dispatch_worker(config["mcp_servers"]["omt-exec"])
                except Exception as error:
                    record("matrix-error.json", {"failure": str(error)})
                    raise
            else:
                record("aux-primary-turn.json", {"forwarded": True})
            print(json.dumps({"id": request["id"], "result": {}}), flush=True)
        elif request.get("method") == "thread/start":
            # U18/评审#4/#5：假服务显式回传辅助身份；仅记录是否错误转发超额请求。
            if request.get("params", {}).get("ephemeral") is True:
                if mode == "u18_aux_mcp_config":
                    override = request["params"].get("config", {})
                    record("aux-mcp-config.json", override)
                    if "mcp_servers" in override:
                        print(json.dumps({"id": request["id"], "error": {"code": -32600, "message": "invalid transport"}}), flush=True)
                        continue
                if request["id"] == 900:
                    record("aux-overflow-forwarded.json", {"forwarded": True})
                if (root / "aux-contradiction").exists():
                    record("aux-contradiction-sent.json", {"ephemeral": False})
                print(json.dumps({"id": request["id"], "result": {"thread": {"id": "aux-" + str(request["id"]), "ephemeral": not (root / "aux-contradiction").exists()}}}), flush=True)
                continue
            # U18/评审#1：后端证据证明请求已穿过真实 bridge，再由 TUI 关闭连接。
            if mode.startswith("u18_pending_") and request["id"] == 3:
                record("selection-pending.json", {"requestId": 3})
                continue
            if mode.startswith("u18_first_error_") or (mode.startswith("u18_rejected_switch_") and request["id"] == 3):
                print(json.dumps({"id": request["id"], "error": {"code": -32600, "message": "SECRET_PROVIDER_ERROR"}}), flush=True)
                continue
            print(json.dumps({"id": "approval-1", "method": "item/commandExecution/requestApproval", "params": {"command": "test-command"}}), flush=True)
            pending_thread = request["id"]
        elif request.get("id") == "approval-1":
            assert request["result"]["decision"] == "decline"
            record("approval.json", {"decision": "decline"})
            reference = "do-not-persist-u17"
            if mode.startswith("u18"):
                reference = "thread-" + os.environ["OMT_MASTER_EXEC"].split("/")[1]
                if (root / "switch").exists(): reference += "-new"
                if mode != "u18_empty" and not (root / "empty-switch").exists(): record("saved.json", [reference])
            print(json.dumps({"id": pending_thread, "result": {"thread": {"id": reference, "ephemeral": mode == "u18_ambiguous"}}}), flush=True)
    if mode == "shutdown_stubborn":
        record("backend-shutdown.json", {"stdinClosed": True})
        time.sleep(120)
    if (root / "delay-clean-quit").exists():
        record("backend-shutdown.json", {"stdinClosed": True})
    sys.exit(0)

endpoint = sys.argv[sys.argv.index("--remote") + 1]
token = os.environ[sys.argv[sys.argv.index("--remote-auth-token-env") + 1]]
host, port = endpoint[len("ws://"):].split(":")
record("tui.json", {"pid": os.getpid(), "pgid": os.getpgrp(), "argv": sys.argv[1:], "config": config,
    "snapshot": os.environ.get("OMT_U17_SNAPSHOT"), "binary": os.environ.get("OMT_U17_BINARY"),
    "term": os.environ.get("TERM"), "colorterm": os.environ.get("COLORTERM"),
    "tokenHash": hashlib.sha256(token.encode()).hexdigest(), "isTTY": os.isatty(0), "worker": "OMT_EXEC_ID" in os.environ})
if mode == "unconnected_quit" or (root / "resume-unconnected").exists():
    record("unconnected-quit.json", {"exitCode": 0, "connected": False})
    sys.exit(0)

def connect(credential, origin=False):
    stream = socket.create_connection((host, int(port)), timeout=20)
    stream.settimeout(25)
    headers = ["GET / HTTP/1.1", "Host: "+host+":"+port, "Upgrade: websocket", "Connection: Upgrade", "Sec-WebSocket-Version: 13", "Sec-WebSocket-Key: "+base64.b64encode(b"u17-test-ws-key!").decode()]
    if credential is not None:
        headers.append("Authorization: Bearer "+credential)
    if origin:
        headers.append("Origin: https://untrusted.example")
    stream.sendall(("\r\n".join(headers)+"\r\n\r\n").encode())
    response = b""
    while not response.endswith(b"\r\n\r\n"):
        part = stream.recv(1)
        if not part:
            raise EOFError("handshake closed")
        response += part
    return stream, response.split(b"\r\n")[0].decode()

results = []
for credential, origin in [(None, False), ("wrong", False), (token, True)]:
    stream, status = connect(credential, origin)
    results.append(status)
    stream.close()
stream, status = connect(token)
record("auth.json", {"rejected": results, "accepted": status})
assert "101" in status

def send(value, opcode=1):
    body = json.dumps(value).encode() if opcode == 1 else b""
    mask = b"u17!"
    head = bytes([0x80 | opcode])
    if len(body) < 126:
        head += bytes([0x80 | len(body)])
    elif len(body) <= 65535:
        head += bytes([0x80 | 126]) + struct.pack("!H", len(body))
    else:
        head += bytes([0x80 | 127]) + struct.pack("!Q", len(body))
    stream.sendall(head + mask + bytes(byte ^ mask[i % 4] for i, byte in enumerate(body)))

def exact(n):
    result = b""
    while len(result) < n:
        part = stream.recv(n-len(result))
        if not part:
            raise EOFError()
        result += part
    return result

def receive():
    head = exact(2)
    length = head[1] & 127
    if length == 126: length = struct.unpack("!H", exact(2))[0]
    if length == 127: length = struct.unpack("!Q", exact(8))[0]
    return json.loads(exact(length))

def selection_quit():
    record("selection-quit.json", {"mode": mode, "closeFrame": mode.endswith("_close"), "exitCode": 0})
    if mode.endswith("_close"):
        send(None, 8)
    stream.close()
    sys.exit(0)

if mode == "oversize":
    stream.sendall(bytes([0x81, 0xff]) + struct.pack("!Q", 8*1024*1024+1) + b"u17!")
    record("fault.json", {"mode": mode, "phase": "authenticated", "declaredBytes": 8*1024*1024+1})
    time.sleep(120)
if mode == "stdin_stall":
    send({"method": "stall", "params": {"payload": "x" * (512 * 1024)}})
    stream.close()
    record("stdin-stall.json", {"sentBytes": 512 * 1024, "disconnected": True})
    time.sleep(120)
send({"id": 1, "method": "initialize", "params": {}})
try:
    reply = receive()
except EOFError:
    if mode != "bad_json":
        raise
    # Keep the native-client stand-in alive so the supervisor reports the
    # malformed backend message rather than an incidental client exception.
    record("bad-json-disconnected.json", {"closed": True})
    time.sleep(120)
if "error" in reply:
    if mode == "mcp_failure":
        time.sleep(120)
    sys.exit(23)
send({"method": "initialized", "params": {}})
if "resume" in sys.argv:
    reference = sys.argv[sys.argv.index("resume") + 1]
    if (root / "aux-contradiction").exists():
        # U18/评审#4：首次确切恢复前，矛盾辅助响应必须断开且不能转发后续 turn。
        send({"id": 950, "method": "thread/start", "params": {"ephemeral": True}})
        try:
            receive()
            record("aux-contradiction-accepted.json", {"accepted": True})
        except (EOFError, json.JSONDecodeError, OSError):
            pass
        try:
            send({"id": 951, "method": "turn/start", "params": {"threadId": "aux-950"}})
        except OSError:
            pass
        record("aux-turn-attempted.json", {"attempted": True})
        sys.exit(0)
    send({"id": 2, "method": "thread/resume", "params": {"threadId": reference}})
    try:
        reply = receive()
        assert reply.get("result", {}).get("thread", {}).get("id") == reference
    except (EOFError, AssertionError):
        record("resume-rejected.json", {"rejected": True})
        sys.exit(0)  # supervisor must not misclassify this as successful resume
else:
    send({"id": 2, "method": "thread/start", "params": {"ephemeral": False}})
    approval = receive()
    if mode.startswith("u18_first_error_"):
        assert "error" in approval
        selection_quit()
    assert approval["method"] == "item/commandExecution/requestApproval"
    send({"id": approval["id"], "result": {"decision": "decline"}})
    try:
        reference = receive()["result"]["thread"]["id"]
    except EOFError:
        if mode == "u18_ambiguous": sys.exit(0)
        raise
record("ready.json", {"ready": True, "reference": reference})
if mode == "u18_aux_mcp_config":
    send({"id": 70, "method": "thread/start", "params": {"ephemeral": True, "config": {
        "mcp_servers": {"omt-exec": {"enabled": False}, "other": {"enabled": False}},
        "model_reasoning_effort": "low"}}})
    reply = receive()
    record("aux-mcp-result.json", {"success": reply.get("result", {}).get("thread", {}).get("ephemeral") is True})
if mode.startswith("u19_"):
    send({"id": 3, "method": "turn/start", "params": {"threadId": reference}})
    assert "result" in receive()
if mode.startswith(("u18_pending_", "u18_rejected_switch_")):
    send({"id": 3, "method": "thread/start", "params": {"ephemeral": False}})
    if mode.startswith("u18_pending_"):
        deadline = time.monotonic() + 20
        while not (root / "selection-pending.json").exists():
            assert time.monotonic() < deadline
            time.sleep(.01)
    else:
        assert "error" in receive()
    selection_quit()
if mode == "u18_aux_lifecycle":
    # U18/评审#5：真实认证桥上复用超过 64 次，再验证满额拒绝不终止主会话。
    for n in range(70):
        send({"id": 10 + n, "method": "thread/start", "params": {"ephemeral": True}})
        aux = receive()["result"]["thread"]["id"]
        send({"id": 200 + n, "method": "thread/unsubscribe", "params": {"threadId": aux}})
        assert receive()["result"]["status"] == "unsubscribed"
    for n in range(64):
        send({"id": 400 + n, "method": "thread/start", "params": {"ephemeral": True}})
        assert receive()["result"]["thread"]["ephemeral"] is True
    send({"id": 900, "method": "thread/start", "params": {"ephemeral": True}})
    assert "error" in receive()
    send({"id": 901, "method": "turn/start", "params": {"threadId": reference}})
    assert "result" in receive()
    record("aux-lifecycle.json", {"reused": 70, "active": 64, "locallyRejected": True})
if mode.startswith("u18"):
    while not (root / "quit").exists():
        if mode == "u18_scope" and (root / "scope-request.json").exists():
            scope = json.loads((root / "scope-request.json").read_text())
            (root / "scope-request.json").unlink()
            send({"id": 100, "method": "turn/start", "params": {
                "threadId": reference, "scopeLabel": scope["label"], "scopeCalls": scope["calls"]}})
            assert "result" in receive()
        if (root / "switch").exists() and not (root / "switched.json").exists():
            send({"id": 3, "method": "thread/start", "params": {"ephemeral": False}})
            approval = receive()
            send({"id": approval["id"], "result": {"decision": "decline"}})
            reference = receive()["result"]["thread"]["id"]
            record("switched.json", {"reference": reference})
        time.sleep(.02)
if mode == "abrupt_quit":
    stream.close()
    time.sleep(.1)
    sys.exit(0)
if mode == "disconnect":
    send(None, 8)
    stream.close()
    record("fault.json", {"mode": mode, "phase": "ready"})
    time.sleep(120)
elif mode in ("hold", "stubborn", "shutdown_stubborn"):
    while not (root / "quit").exists():
        time.sleep(.02)
else:
    time.sleep(.1)
send(None, 8)
stream.close()
if (root / "delay-clean-quit").exists():
    # Measure from the bridge dropping app-server stdin, so startup or
    # scheduling delays cannot shorten the TUI's simulated shutdown.
    deadline = time.monotonic() + 10
    while not (root / "backend-shutdown.json").exists():
        assert time.monotonic() < deadline, "bridge did not close app-server stdin"
        time.sleep(.01)
    time.sleep(.75)
sys.exit(0)
