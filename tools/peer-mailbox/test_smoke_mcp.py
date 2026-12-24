import unittest
from smoke_mcp import handle
class Gate:
    def reply(self,p,m,meta):
        if meta!={'antigravity.google/conversation_id':'expected'}:raise ValueError('caller_or_parent_denied')
        return {'status':'queued'}
class MCPTest(unittest.TestCase):
    def test_only_exact_tool_and_meta(self):
        gate=Gate();req={'jsonrpc':'2.0','id':1,'method':'tools/call','params':{'name':'peer_reply','arguments':{'parent_id':'p','marker':'m'}}}
        self.assertTrue(handle(req,gate)['result']['isError']);req['params']['_meta']={'antigravity.google/conversation_id':'expected'}
        self.assertNotIn('isError',handle(req,gate)['result']);req['params']['arguments']['to']='other';self.assertTrue(handle(req,gate)['result']['isError'])
if __name__=='__main__':unittest.main()
