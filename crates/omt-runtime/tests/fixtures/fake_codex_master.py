"""U17 fake harness. Test-only WS framing; production uses tungstenite."""
import base64
import hashlib
import json
import os
import signal
import socket
import struct
import subprocess
import sys
import time
import tomllib
from pathlib import Path

if "--version" in sys.argv:
    print("codex fake-u17")
    sys.exit(0)

root = Path(os.environ["OMT_U17_EVIDENCE"])
mode = os.environ.get("OMT_U17_MODE", "normal")

def record(name, value):
    path = root / name
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value))
    tmp.replace(path)

def mcp_call(server, variant="valid"):
    env = os.environ.copy()
    for key in ("OMT_MASTER_EXEC", "OMT_RUNTIME_DIR"):
        env.pop(key, None)
        if key in server.get("env_vars", []) and key in os.environ:
            env[key] = os.environ[key]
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
    record("stage.json", {"stage": "mcp", "variant": variant})
    result = subprocess.run([server["command"]] + args, input="".join(json.dumps(m)+"\n" for m in messages), text=True, capture_output=True, env=env, timeout=20)
    record("mcp-"+variant+".json", {"returncode": result.returncode})
    responses = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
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
        elif request.get("method") == "thread/start":
            print(json.dumps({"id": "approval-1", "method": "item/commandExecution/requestApproval", "params": {"command": "test-command"}}), flush=True)
            pending_thread = request["id"]
        elif request.get("id") == "approval-1":
            assert request["result"]["decision"] == "decline"
            record("approval.json", {"decision": "decline"})
            print(json.dumps({"id": pending_thread, "result": {"thread": {"id": "do-not-persist-u17"}}}), flush=True)
    if mode == "shutdown_stubborn":
        record("backend-shutdown.json", {"stdinClosed": True})
        time.sleep(120)
    sys.exit(0)

endpoint = sys.argv[sys.argv.index("--remote") + 1]
token = os.environ[sys.argv[sys.argv.index("--remote-auth-token-env") + 1]]
host, port = endpoint[len("ws://"):].split(":")
record("tui.json", {"pid": os.getpid(), "pgid": os.getpgrp(), "argv": sys.argv[1:], "config": config,
    "snapshot": os.environ.get("OMT_U17_SNAPSHOT"), "binary": os.environ.get("OMT_U17_BINARY"),
    "term": os.environ.get("TERM"), "colorterm": os.environ.get("COLORTERM"),
    "tokenHash": hashlib.sha256(token.encode()).hexdigest(), "isTTY": os.isatty(0), "worker": "OMT_EXEC_ID" in os.environ})
if mode == "unconnected_quit":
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
send({"id": 2, "method": "thread/start", "params": {"ephemeral": False}})
approval = receive()
assert approval["method"] == "item/commandExecution/requestApproval"
send({"id": approval["id"], "result": {"decision": "decline"}})
assert receive()["result"]["thread"]["id"] == "do-not-persist-u17"
record("ready.json", {"ready": True})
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
sys.exit(0)
