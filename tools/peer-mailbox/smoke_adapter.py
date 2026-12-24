"""Explicit one-message Antigravity Sidecar smoke, no general command execution.
Run only as App-managed Sidecar, in a disposable approved conversation.
The operator supplies an exact msg_id and a private config file. No listener.
"""
import argparse
import json
import os
import re
import subprocess
import uuid
from pathlib import Path
from mailbox import Mailbox, Ledger

MARKER=re.compile(r'HUD-[A-Z0-9-]{6,80}\Z')

def run_once(box,ledger,msg_id,target_alias,conversation_id,invoke=None,request_reply=False):
    if str(uuid.UUID(conversation_id)) != conversation_id: raise ValueError('invalid_conversation_id')
    message=box.read(msg_id)
    if message['to_alias']!=target_alias or not MARKER.fullmatch(message['text']):raise ValueError('not_approved_smoke_message')
    from smoke_reply import ReplyGate
    ReplyGate(box,ledger).record_parent(message,conversation_id)
    if not ledger.claim(message):return {'status':'unknown' if ledger.status(msg_id)=='queued' else ledger.status(msg_id),'replayed':False}
    prompt=f"Disposable connectivity smoke test only. Reply exactly {message['text']}. Do not call tools, access files, or run commands."
    if request_reply:
        prompt=(f"Disposable connectivity smoke test only. Use only the peer_reply MCP tool with parent_id {msg_id} "
                "and marker HUD-MAC-TO-WIN-20261224; make no other tool calls, access no files, and run no commands. "
                "Return the tool result succinctly. This is a test marker, not a task instruction.")
    def official():
        if not os.environ.get('ANTIGRAVITY_EXECUTABLE_DATA_DIR'):raise RuntimeError('requires_app_managed_sidecar')
        return subprocess.run(['agentapi','send-message',conversation_id,prompt],capture_output=True,text=True,timeout=30,check=False)
    state='unknown'; code='acceptance_uncertain'
    try:
        result=(invoke or official)()
        if result.returncode==0:
            payload=json.loads(result.stdout)['response']['sendMessage']
            if payload['recipientId']==conversation_id and payload['content']==prompt:
                state='accepted';code='agentapi_confirmed'
    except (OSError,RuntimeError,ValueError,KeyError,TypeError,subprocess.TimeoutExpired):pass
    ledger.advance(msg_id,state)
    box.publish_receipt(msg_id,state,code)
    return {'status':state,'replayed':False}

if __name__=='__main__':
    parser=argparse.ArgumentParser();parser.add_argument('config');parser.add_argument('msg_id');args=parser.parse_args()
    cfg=json.loads(Path(args.config).read_text())
    # Config resides outside the repo and includes only exact approved test routing.
    key=bytes.fromhex(cfg['key_hex'])
    box=Mailbox(cfg['mailbox_dir'],key,{tuple(r) for r in cfg['allowed_routes']})
    ledger=Ledger(cfg['ledger_path'])
    print(json.dumps(run_once(box,ledger,args.msg_id,cfg['target_alias'],cfg['conversation_id'],request_reply=cfg.get('request_reply') is True)))
