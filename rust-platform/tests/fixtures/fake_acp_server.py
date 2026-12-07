#!/usr/bin/env python3
"""Fake kiro-cli ACP agent (v3 engine) for Symphony tests.

Driven by a JSON script whose path is in FAKE_ACP_SCRIPT:

    {
      "init_delay": 0,                  # seconds before answering initialize
      "new_error": {"code": .., "message": ..},   # answer session/new with an error
      "record_env": ["NAME", ..],       # environment variables to record (null when unset)
      "prompt": [step, ..]              # what to do on session/prompt (default: end_turn)
    }

Steps:
    {"update": {...}, "session": "sid"}       session/update notification
    {"notify": "method", "params": {...}}     any other notification
    {"request": "method", "params": {...}, "save": "name", "timeout": 30}
                                              request to the client; the reply is
                                              recorded and saved under "name"
    {"background": [step, ..]}                run steps in a thread
    {"spawn": ["cmd", ..]}                    start a child process (same process group)
    {"sleep": 0.5}
    {"wait_cancel": 30}                       wait for session/cancel
    {"stop": "end_turn"}                      answer session/prompt with a stopReason
    {"error": {"code": .., "message": ..}}    answer session/prompt with an error
    {"exit": 3}                               exit the process

"linger": seconds to keep running after stdin is closed.
String values "$name.field" are replaced with field of the saved reply's result.

Everything received from the client, every reply to a request of this agent,
spawned pids, the working directory and recorded environment are appended to
FAKE_ACP_RECORD as JSON lines
{"kind": "in" | "reply" | "spawned" | "cwd" | "env", "msg": ...}.
"""
import json
import os
import subprocess
import sys
import threading
import time

SID = "sess_fake"
script = {}
if os.environ.get("FAKE_ACP_SCRIPT"):
    with open(os.environ["FAKE_ACP_SCRIPT"]) as f:
        script = json.load(f)
record_path = os.environ.get("FAKE_ACP_RECORD")
lock = threading.Lock()
out_lock = threading.Lock()
pending = {}
saved = {}
cancelled = threading.Event()
next_id = [100]


def record(kind, obj):
    if not record_path:
        return
    with lock:
        with open(record_path, "a") as f:
            f.write(json.dumps({"kind": kind, "msg": obj}) + "\n")


def out(obj):
    with out_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()


def request(method, params, timeout=30):
    with lock:
        next_id[0] += 1
        rid = next_id[0]
        ev = threading.Event()
        pending[rid] = [ev, None]
    out({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    ev.wait(timeout)
    with lock:
        return pending.pop(rid)[1]


def subst(v):
    if isinstance(v, str) and v.startswith("$"):
        name, _, field = v[1:].partition(".")
        result = (saved.get(name) or {}).get("result") or {}
        return result.get(field) if field else result
    if isinstance(v, dict):
        return {k: subst(x) for k, x in v.items()}
    if isinstance(v, list):
        return [subst(x) for x in v]
    return v


def run_steps(steps, prompt_id):
    for step in steps:
        if "sleep" in step:
            time.sleep(step["sleep"])
        elif "update" in step:
            out({"jsonrpc": "2.0", "method": "session/update",
                 "params": {"sessionId": step.get("session", SID), "update": subst(step["update"])}})
        elif "notify" in step:
            out({"jsonrpc": "2.0", "method": step["notify"], "params": subst(step.get("params", {}))})
        elif "request" in step:
            params = {"sessionId": SID}
            params.update(subst(step.get("params", {})))
            reply = request(step["request"], params, step.get("timeout", 30))
            record("reply", {"method": step["request"], "reply": reply})
            if "save" in step:
                saved[step["save"]] = reply
        elif "background" in step:
            threading.Thread(target=run_steps, args=(step["background"], None), daemon=True).start()
        elif "spawn" in step:
            p = subprocess.Popen(step["spawn"], stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            record("spawned", p.pid)
        elif "wait_cancel" in step:
            cancelled.wait(step["wait_cancel"])
        elif "exit" in step:
            sys.stdout.flush()
            os._exit(step["exit"])
        elif "stop" in step:
            out({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": step["stop"]}})
            return
        elif "error" in step:
            out({"jsonrpc": "2.0", "id": prompt_id, "error": step["error"]})
            return


def new_session(msg):
    reply = request("_kiro/terminal/shell_type", {"sessionId": SID})
    record("reply", {"method": "_kiro/terminal/shell_type", "reply": reply})
    out({"jsonrpc": "2.0", "id": msg["id"], "result": {"sessionId": SID}})


def main():
    record("cwd", os.getcwd())
    if script.get("record_env"):
        record("env", {k: os.environ.get(k) for k in script["record_env"]})
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        msg = json.loads(line)
        record("in", msg)
        method = msg.get("method")
        if method is None:
            with lock:
                slot = pending.get(msg.get("id"))
            if slot:
                slot[1] = msg
                slot[0].set()
        elif method == "initialize":
            time.sleep(script.get("init_delay", 0))
            out({"jsonrpc": "2.0", "id": msg["id"],
                 "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
        elif method == "session/new":
            if "new_error" in script:
                out({"jsonrpc": "2.0", "id": msg["id"], "error": script["new_error"]})
            else:
                threading.Thread(target=new_session, args=(msg,), daemon=True).start()
        elif method == "session/prompt":
            steps = script.get("prompt", [{"stop": "end_turn"}])
            threading.Thread(target=run_steps, args=(steps, msg["id"]), daemon=True).start()
        elif method == "session/cancel":
            cancelled.set()
        elif "id" in msg:
            out({"jsonrpc": "2.0", "id": msg["id"],
                 "error": {"code": -32601, "message": "method not found: " + method}})
    # stdin closed; "linger" simulates a harness that is slow to exit.
    time.sleep(script.get("linger", 0))


main()
