import unittest
from protocol import make_message, signed, validate

KEY=b'fixture-only-key-not-a-real-secret-32-bytes'
ROUTES={('mac','code','win','review')}

class ProtocolTest(unittest.TestCase):
    def setUp(self):
        self.msg=make_message(KEY,from_host='mac',from_alias='code',to_host='win',to_alias='review',text='fixture')
    def check(self,m):
        return validate(m,KEY,allowed_routes=ROUTES,at_ms=self.msg['created_at_ms'])
    def test_valid(self): self.assertEqual(self.check(self.msg), self.msg)
    def test_tampered(self):
        with self.assertRaisesRegex(ValueError,'signature'): self.check(dict(self.msg,text='changed'))
    def test_scope(self):
        with self.assertRaisesRegex(ValueError,'route_denied'): self.check(signed(dict(self.msg,to_alias='other'),KEY))
    def test_expired(self):
        with self.assertRaisesRegex(ValueError,'expired'): validate(self.msg,KEY,allowed_routes=ROUTES,at_ms=self.msg['expires_at_ms'])
    def test_size_bytes(self):
        with self.assertRaisesRegex(ValueError,'invalid_text'): self.check(signed(dict(self.msg,text='中'*3000),KEY))
    def test_unknown_field(self):
        with self.assertRaisesRegex(ValueError,'invalid_fields'): self.check(signed(dict(self.msg,command='foo'),KEY))

if __name__=='__main__': unittest.main()
