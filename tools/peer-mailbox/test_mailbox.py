import tempfile
import unittest
from pathlib import Path
from protocol import make_message, signed
from mailbox import Mailbox, Ledger, decode
from test_protocol import KEY, ROUTES

class MailboxTest(unittest.TestCase):
    def test_once_and_ledger(self):
        with tempfile.TemporaryDirectory() as path:
            m=Mailbox(path,KEY,ROUTES); l=Ledger(Path(path)/'local.db')
            x=make_message(KEY,from_host='mac',from_alias='code',to_host='win',to_alias='review',text='fixture')
            self.assertEqual(m.put(x),m.put(x)); self.assertEqual(m.read(x['msg_id']),x)
            self.assertTrue(l.claim(x)); self.assertFalse(l.claim(x))
            with self.assertRaisesRegex(ValueError,'id_conflict'):m.put(signed(dict(x,text='different'),KEY))
            l.advance(x['msg_id'],'unknown')
            self.assertFalse(l.claim(x))
            with self.assertRaisesRegex(ValueError,'invalid_transition'): l.advance(x['msg_id'],'accepted')
            l.db.close()
    def test_duplicate_json(self):
        with self.assertRaisesRegex(ValueError,'duplicate_field'):decode(b'{"x":1,"x":2}')
if __name__=='__main__':unittest.main()
