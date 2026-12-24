import json
import os
import pathlib
import sqlite3
import tempfile
import unittest
import uuid
from contextlib import closing
from windows_codex_adapter import WindowsCodexAdapter, WindowsConfig, now_ms


class AdapterTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = pathlib.Path(self.tmp.name)
        self.home = root / "codex"
        self.cwd = root / "disposable"
        self.sessions = self.home / "sessions"
        self.sessions.mkdir(parents=True)
        self.cwd.mkdir()
        self.thread = str(uuid.uuid4())
        self.rollout = self.sessions / f"rollout-{self.thread}.jsonl"
        self.rollout.write_text("", encoding="utf-8")
        with closing(sqlite3.connect(self.home / "state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE threads(id,archived,cwd,rollout_path,source)")
            db.execute("INSERT INTO threads VALUES (?,?,?,?,?)",
                       (self.thread,0,str(self.cwd),str(self.rollout),"vscode"))
        self.cfg = WindowsConfig("win", "disposable", self.thread, self.cwd,
                                 self.home, root/"codex.exe", root/"receipts.sqlite")
        self.calls = []
        self.wakes = []
        self.adapter = WindowsCodexAdapter(self.cfg, enqueue=self.enqueue, wake=self.wakes.append)

    def tearDown(self):
        self.tmp.cleanup()

    def enqueue(self, *args):
        self.calls.append(args)
        return True

    def msg(self, **changes):
        value = dict(version=1,msg_id=str(uuid.uuid4()),reply_to=None,from_host="mac",
                     from_alias="disposable",to_host="win",to_alias="disposable",
                     kind="request",text="marker",created_at_ms=now_ms(),
                     expires_at_ms=now_ms()+100000,sig="already-validated-by-mailbox")
        value.update(changes)
        return value

    def event(self, payload):
        with self.rollout.open("a",encoding="utf-8") as f:
            f.write(json.dumps({"type":"event_msg","payload":payload})+"\n")

    def test_deliver_once(self):
        m=self.msg()
        result=self.adapter.deliver(m)
        self.assertEqual(result["status"],"queued")
        self.assertEqual(self.adapter.deliver(m), result)
        self.assertEqual(len(self.calls),1)
        self.assertEqual(self.calls[0][0],self.thread)
        self.assertEqual(self.calls[0][1],"agent-hud-peer:"+m["msg_id"])
        self.assertEqual(self.wakes,[self.thread])
        self.assertEqual(self.adapter.deliver({**m,"text":"changed"})["detail_code"],"id_conflict")
        self.assertEqual(len(self.calls),1)

    def test_invalid_target_and_expiry_and_size(self):
        for m in [self.msg(to_alias="production"),self.msg(expires_at_ms=0),
                  self.msg(text="x"*4097),self.msg(kind="reply"),self.msg(msg_id="../bad")]:
            self.assertEqual(self.adapter.deliver(m)["status"],"rejected")
        self.assertEqual(self.calls,[])

    @unittest.skipUnless(os.name == "nt", "Windows extended path")
    def test_windows_extended_rollout_path(self):
        with closing(sqlite3.connect(self.home/"state_5.sqlite")) as db, db:
            db.execute("UPDATE threads SET rollout_path=?", ("\\\\?\\"+str(self.rollout),))
        self.assertEqual(self.adapter.deliver(self.msg())["status"],"queued")

    def test_outside_rollout_path(self):
        outside = self.cwd / self.rollout.name
        outside.write_text("", encoding="utf-8")
        with closing(sqlite3.connect(self.home/"state_5.sqlite")) as db, db:
            db.execute("UPDATE threads SET rollout_path=?", (str(outside),))
        self.assertEqual(self.adapter.deliver(self.msg())["status"],"rejected")
        self.assertEqual(self.calls,[])

    def test_wrong_cwd(self):
        with closing(sqlite3.connect(self.home/"state_5.sqlite")) as db, db:
            db.execute("UPDATE threads SET cwd=?",(str(self.home),))
        self.assertEqual(self.adapter.deliver(self.msg())["status"],"rejected")
        self.assertEqual(self.calls,[])

    def test_unknown_never_retries(self):
        def timeout(*args):
            self.calls.append(args)
            raise TimeoutError()
        adapter=WindowsCodexAdapter(self.cfg,enqueue=timeout,wake=self.wakes.append)
        m=self.msg()
        self.assertEqual(adapter.deliver(m)["status"],"unknown")
        self.assertEqual(self.adapter.deliver(m)["status"],"unknown")
        self.assertEqual(len(self.calls),1)
        self.assertEqual(self.wakes,[])

    def test_observed_reply_exact_native_turn(self):
        m=self.msg();self.adapter.deliver(m);mid=m["msg_id"]
        self.event({"type":"item_completed","turn_id":"unrelated","thread_id":self.thread,
                    "item":{"type":"AgentMessage"}})
        self.event({"type":"task_complete","turn_id":"unrelated"})
        self.assertEqual(self.adapter.status(mid)["status"],"queued")
        self.event({"type":"item_completed","turn_id":"right","thread_id":self.thread,
                    "item":{"type":"UserMessage","client_id":"agent-hud-peer:"+mid}})
        self.assertEqual(self.adapter.status(mid)["status"],"consumed")
        self.event({"type":"item_completed","turn_id":"wrong","thread_id":self.thread,
                    "item":{"type":"AgentMessage"}})
        self.event({"type":"task_complete","turn_id":"right"})
        self.assertEqual(self.adapter.status(mid)["status"],"consumed")
        self.event({"type":"item_completed","turn_id":"right","thread_id":self.thread,
                    "item":{"type":"AgentMessage","phase":"final_answer","content":[{"type":"Text","text":"reply"}]}})
        self.assertEqual(self.adapter.status(mid)["status"],"replied")

    def test_reply_with_valid_parent(self):
        self.assertEqual(self.adapter.deliver(self.msg(kind="reply",reply_to=str(uuid.uuid4())))["status"],"queued")

    def test_archived_rejected(self):
        with closing(sqlite3.connect(self.home/"state_5.sqlite")) as db, db:
            db.execute("UPDATE threads SET archived=1")
        self.assertEqual(self.adapter.deliver(self.msg())["status"],"rejected")
        self.assertEqual(self.calls,[])


if __name__ == "__main__":
    unittest.main()
