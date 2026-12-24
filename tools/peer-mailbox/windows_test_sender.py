"""One-shot stdio MCP fixture for a single approved Windows test thread.

No model-supplied recipient, message, command or file path is accepted. A
local operator must explicitly configure this fixture. Production MCP config
is not modified by this module. It has no network listener.
"""
from __future__ import annotations

import argparse
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import sys
import uuid

from windows_codex_adapter import WindowsCodexAdapter, WindowsConfig, now_ms

TOOL = "peer_send_test"
SCHEMA = {
    "name": TOOL, "description": "Send the one configured harmless peer-mailbox smoke-test marker.",
    "inputSchema": {"type":"object","properties":{},"additionalProperties":False},
}


def active_turn(rollout: Path, turn_id: str) -> bool:
    """Do not mistake a stale, completed or unrelated turn for the sender."""
    current = None
    with rollout.open(encoding="utf-8") as f:
        for line in f:
            try:
                e = json.loads(line)
            except json.JSONDecodeError:
                continue
            if e.get("type") != "event_msg":
                continue
            p = e.get("payload") or {}
            if p.get("type") == "task_started":
                current = p.get("turn_id")
            elif p.get("type") in ("task_complete", "turn_aborted") and p.get("turn_id") == current:
                current = None
    return current == turn_id


class OneShotSender:
    def __init__(self, thread_id, state_path: Path, check_turn, make_message, put):
        self.thread_id = str(uuid.UUID(thread_id))
        self.state_path = state_path
        self.check_turn = check_turn
        self.make_message = make_message
        self.put = put
        state_path.parent.mkdir(parents=True, exist_ok=True)
        with closing(sqlite3.connect(state_path)) as db, db:
            db.execute("""CREATE TABLE IF NOT EXISTS one_shot(
                slot INTEGER PRIMARY KEY CHECK(slot=1), thread_id TEXT NOT NULL,
                turn_id TEXT NOT NULL, msg_id TEXT NOT NULL, status TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL)""")

    def call(self, params):
        if not isinstance(params, dict) or params.get("name") != TOOL:
            raise ValueError("unknown_tool")
        if params.get("arguments", {}) != {}:
            raise ValueError("arguments_not_allowed")
        meta = params.get("_meta")
        if not isinstance(meta, dict) or meta.get("threadId") != self.thread_id:
            raise ValueError("caller_thread_not_allowed")
        turn_id = meta.get("turnId")
        try:
            if not isinstance(turn_id,str) or str(uuid.UUID(turn_id)) != turn_id:
                raise ValueError("invalid_turn")
        except (ValueError, TypeError, AttributeError):
            raise ValueError("invalid_turn") from None
        if not self.check_turn(turn_id):
            raise ValueError("caller_turn_not_active")
        with closing(sqlite3.connect(self.state_path,timeout=5)) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute("SELECT thread_id,turn_id,msg_id,status FROM one_shot WHERE slot=1").fetchone()
            if row:
                if row[:2] != (self.thread_id,turn_id):
                    raise ValueError("test_already_used")
                return {"msg_id":row[2],"status":"unknown" if row[3]=="attempted" else row[3]}
            message = self.make_message()
            msg_id = message["msg_id"]
            db.execute("INSERT INTO one_shot VALUES (1,?,?,?,?,?)",
                       (self.thread_id,turn_id,msg_id,"attempted",now_ms()))
        # The local reservation is persisted before publishing; never resend
        # after crash/uncertain publication, even if a new model turn calls us.
        try:
            self.put(message)
            status = "published"
        except Exception:
            status = "unknown"
        with closing(sqlite3.connect(self.state_path,timeout=5)) as db, db:
            db.execute("UPDATE one_shot SET status=?,updated_at_ms=? WHERE slot=1",
                       (status,now_ms()))
        return {"msg_id":msg_id,"status":status}


def dispatch(request, sender):
    if request.get("jsonrpc") != "2.0":
        raise ValueError("invalid_request")
    method = request.get("method")
    if "id" not in request:
        return None
    if method == "initialize":
        result = {"protocolVersion":request.get("params",{}).get("protocolVersion","2024-11-05"),
                  "capabilities":{"tools":{"listChanged":False}},
                  "serverInfo":{"name":"agent-hud-peer-test","version":"1.0.0"}}
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        result = {"tools":[SCHEMA]}
    elif method == "tools/call":
        try:
            outcome = sender.call(request.get("params"))
            result = {"content":[{"type":"text","text":json.dumps(outcome)}],"isError":False}
        except ValueError as err:
            result = {"content":[{"type":"text","text":str(err)}],"isError":True}
    else:
        return {"jsonrpc":"2.0","id":request["id"],
                "error":{"code":-32601,"message":"Method not found"}}
    return {"jsonrpc":"2.0","id":request["id"],"result":result}


def main():
    # Shared mailbox/protocol are imported only for the explicit local launch,
    # so the sender's boundary/fixture remains testable independently.
    from protocol import make_message
    from mailbox import Mailbox
    parser = argparse.ArgumentParser()
    parser.add_argument("--config",required=True,type=Path)
    args = parser.parse_args()
    cfg = json.loads(args.config.read_text(encoding="utf-8"))
    # All paths/identity fields are operator-supplied local config, never MCP args.
    w = WindowsConfig(cfg["from_host"],cfg["from_alias"],cfg["thread_id"],
                      Path(cfg["cwd"]),Path(cfg["codex_home"]),Path(cfg["codex_executable"]),
                      Path(cfg["adapter_receipts"]))
    adapter = WindowsCodexAdapter(w)
    key = Path(cfg["key_file"]).read_bytes()
    route = (cfg["from_host"],cfg["from_alias"],cfg["to_host"],cfg["to_alias"])
    box = Mailbox(Path(cfg["mailbox_root"]),key,{route})
    marker = cfg["marker"]
    if not isinstance(marker,str) or not marker.startswith("HUD-WIN-TO-MAC-") or not marker.removeprefix("HUD-WIN-TO-MAC-").isalnum() or len(marker)>100:
        raise ValueError("invalid_test_marker")
    def make():
        return make_message(key,from_host=route[0],from_alias=route[1],
                            to_host=route[2],to_alias=route[3],text=marker,ttl_ms=120000)
    sender = OneShotSender(w.thread_id,Path(cfg["sender_state"]),
                           lambda turn:active_turn(adapter._rollout(),turn),make,box.put)
    for line in sys.stdin:
        try:
            request = json.loads(line)
            reply = dispatch(request,sender)
        except Exception:
            reply = {"jsonrpc":"2.0","id":None,"error":{"code":-32603,"message":"Fixture request failed"}}
        if reply is not None:
            print(json.dumps(reply),flush=True)


if __name__ == "__main__":
    main()
