import tempfile, unittest
from pathlib import Path
from protocol import make_message
from mailbox import Mailbox,Ledger
from smoke_reply import ReplyGate
from test_protocol import KEY,ROUTES

class ReplyTest(unittest.TestCase):
    def test_correlation(self):
        with tempfile.TemporaryDirectory() as p:
            box=Mailbox(p,KEY,ROUTES|{('win','review','mac','code')}); l=Ledger(Path(p)/'local.db'); gate=ReplyGate(box,l)
            x=make_message(KEY,from_host='mac',from_alias='code',to_host='win',to_alias='review',text='HUD-TEST-001'); cid='aaaaaaaa-0000-4000-8000-000000000001'; gate.record_parent(x,cid); l.claim(x); l.advance(x['msg_id'],'accepted')
            with self.assertRaisesRegex(ValueError,'caller_or_parent_denied'): gate.reply(x['msg_id'],'HUD-REPLY-001',{})
            meta={'antigravity.google/conversation_id':cid}; out=gate.reply(x['msg_id'],'HUD-REPLY-001',meta); self.assertEqual(out['status'],'queued')
            r=box.read(out['msg_id']); self.assertEqual(r['reply_to'],x['msg_id']);self.assertEqual(r['to_alias'],'code')
            self.assertEqual(gate.reply(x['msg_id'],'HUD-REPLY-001',meta)['status'],'unknown');l.db.close()
if __name__=='__main__':unittest.main()
