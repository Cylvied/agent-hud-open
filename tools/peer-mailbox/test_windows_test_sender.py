import json
import pathlib
import tempfile
import unittest
import uuid

from windows_test_sender import OneShotSender, TOOL, active_turn, dispatch


class SenderTests(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        root=pathlib.Path(self.tmp.name)
        self.state=root/"one-shot.sqlite"
        self.rollout=root/"test.jsonl"
        self.thread=str(uuid.uuid4())
        self.turn=str(uuid.uuid4())
        self.message=str(uuid.uuid4())
        self.sent=[]
        self.event("task_started",self.turn)
        self.sender=self.create(self.sent.append)

    def tearDown(self):
        self.tmp.cleanup()

    def event(self,kind,turn):
        with self.rollout.open("a",encoding="utf-8") as f:
            f.write(json.dumps({"type":"event_msg","payload":{"type":kind,"turn_id":turn}})+"\n")

    def create(self,put):
        return OneShotSender(self.thread,self.state,
                             lambda turn:active_turn(self.rollout,turn),
                             lambda:{"msg_id":self.message,"text":"HUD-WIN-TO-MAC-TEST"},put)

    def params(self,**extra):
        return {"name":TOOL,"arguments":{},"_meta":{"threadId":self.thread,"turnId":self.turn},**extra}

    def test_one_shot_restart(self):
        r=self.sender.call(self.params())
        self.assertEqual(r,{"msg_id":self.message,"status":"published"})
        self.assertEqual(self.create(self.sent.append).call(self.params()),r)
        self.assertEqual(len(self.sent),1)
        other=str(uuid.uuid4())
        self.event("task_complete",self.turn);self.event("task_started",other)
        with self.assertRaisesRegex(ValueError,"already_used"):
            self.sender.call(self.params(_meta={"threadId":self.thread,"turnId":other}))
        self.assertEqual(len(self.sent),1)

    def test_no_model_params_or_bad_identity(self):
        for p in [self.params(arguments={"text":"override"}),
                  self.params(_meta={"threadId":str(uuid.uuid4()),"turnId":self.turn}),
                  self.params(_meta={"threadId":self.thread,"turnId":"fake"}),
                  self.params(_meta={}),self.params(_meta={"threadId":self.thread,"turnId":str(uuid.uuid4())})]:
            with self.assertRaises(ValueError):
                self.sender.call(p)
        self.event("task_complete",self.turn)
        with self.assertRaisesRegex(ValueError,"not_active"):
            self.sender.call(self.params())
        self.assertEqual(self.sent,[])

    def test_uncertain_publication_no_retry(self):
        def ambiguous(message):
            self.sent.append(message)
            raise TimeoutError()
        r=self.create(ambiguous).call(self.params())
        self.assertEqual(r["status"],"unknown")
        self.assertEqual(self.sender.call(self.params())["status"],"unknown")
        self.assertEqual(len(self.sent),1)

    def test_dispatch_tool_listing_and_call(self):
        request={"jsonrpc":"2.0","id":1,"method":"tools/list"}
        self.assertEqual([x["name"] for x in dispatch(request,self.sender)["result"]["tools"]],[TOOL])
        request.update(method="tools/call",params=self.params())
        r=dispatch(request,self.sender)["result"]
        self.assertFalse(r["isError"])
        self.assertEqual(json.loads(r["content"][0]["text"])["msg_id"],self.message)


if __name__=="__main__":unittest.main()
