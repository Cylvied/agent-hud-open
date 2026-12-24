import json,tempfile,unittest
from pathlib import Path
from types import SimpleNamespace
from mailbox import Mailbox, Ledger
from protocol import make_message
from test_protocol import KEY,ROUTES
from smoke_adapter import run_once

class AdapterTest(unittest.TestCase):
    def test_acceptance_not_reply_and_once(self):
        with tempfile.TemporaryDirectory() as p:
            box=Mailbox(p,KEY,ROUTES); ledger=Ledger(Path(p)/'local.db')
            msg=make_message(KEY,from_host='mac',from_alias='code',to_host='win',to_alias='review',text='HUD-TEST-001')
            box.put(msg);cid='aaaaaaaa-0000-4000-8000-000000000001'; calls=[]
            def invoke():
                calls.append(1);return SimpleNamespace(returncode=0,stdout=json.dumps({'response':{'sendMessage':{'recipientId':cid,'content':'Disposable connectivity smoke test only. Reply exactly HUD-TEST-001. Do not call tools, access files, or run commands.'}}}))
            self.assertEqual(run_once(box,ledger,msg['msg_id'],'review',cid,invoke)['status'],'accepted')
            self.assertEqual(run_once(box,ledger,msg['msg_id'],'review',cid,invoke)['status'],'accepted');self.assertEqual(len(calls),1)
            ledger.db.close()
if __name__=='__main__':unittest.main()
