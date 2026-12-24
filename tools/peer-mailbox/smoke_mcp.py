"""Minimal stdio MCP test server: only a scoped correlated marker reply."""
import json
import sys
from pathlib import Path
from mailbox import Mailbox, Ledger, decode
from smoke_reply import ReplyGate

TOOL={'name':'peer_reply','description':'Reply to the supplied authenticated disposable test parent using the given marker only. No destination parameter.','inputSchema':{'type':'object','properties':{'parent_id':{'type':'string'},'marker':{'type':'string'}},'required':['parent_id','marker'],'additionalProperties':False}}

def handle(request,gate):
    if not isinstance(request,dict):raise ValueError('invalid_request')
    if request.get('jsonrpc')!='2.0':raise ValueError('invalid_request')
    method=request.get('method');params=request.get('params',{}); req_id=request.get('id')
    if req_id is None:return None
    if method=='initialize':
        result={'protocolVersion':'2025-06-18','capabilities':{'tools':{}},'serverInfo':{'name':'agent-hud-peer-smoke','version':'0.1.0'}}
    elif method=='tools/list':result={'tools':[TOOL]}
    elif method=='ping':result={}
    elif method=='tools/call':
        try:
            args=params.get('arguments',{})
            if params.get('name')!='peer_reply' or not isinstance(args,dict) or set(args)!={'parent_id','marker'}:raise ValueError('invalid_tool_call')
            answer=gate.reply(args['parent_id'],args['marker'],params.get('_meta'))
            result={'content':[{'type':'text','text':json.dumps(answer)}]}
        except (ValueError,KeyError,TypeError):result={'content':[{'type':'text','text':'Reply refused by test caller or parent gate.'}],'isError':True}
    else:return {'jsonrpc':'2.0','id':req_id,'error':{'code':-32601,'message':'Method not found'}}
    return {'jsonrpc':'2.0','id':req_id,'result':result}

def main():
    cfg=json.loads(Path(sys.argv[1]).read_text())
    box=Mailbox(cfg['mailbox_dir'],bytes.fromhex(cfg['key_hex']),{tuple(r) for r in cfg['allowed_routes']})
    gate=ReplyGate(box,Ledger(cfg['ledger_path']))
    for line in sys.stdin.buffer:
        try: reply=handle(decode(line),gate)
        except (ValueError,TypeError,KeyError): reply={'jsonrpc':'2.0','id':None,'error':{'code':-32600,'message':'Invalid request'}}
        if reply is not None: print(json.dumps(reply),flush=True)
if __name__=='__main__':main()
