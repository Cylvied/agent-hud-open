"""Test-only correlated MCP reply contract; no target supplied by the model."""
import json
import uuid
from protocol import make_message, signed
from smoke_adapter import MARKER

class ReplyGate:
    def __init__(self,box,ledger):
        self.box=box; self.db=ledger.db
        self.db.execute('CREATE TABLE IF NOT EXISTS inbound_parent(id TEXT PRIMARY KEY, caller_id TEXT NOT NULL, envelope TEXT NOT NULL, reply TEXT)')
    def record_parent(self,message,caller_id):
        """Called by trusted local adapter after exact approved session validation."""
        if str(uuid.UUID(caller_id))!=caller_id: raise ValueError('invalid_caller')
        if message['kind']!='request': raise ValueError('not_request')
        record=json.dumps(message,sort_keys=True,separators=(',',':'))
        self.db.execute('INSERT OR IGNORE INTO inbound_parent VALUES (?,?,?,NULL)',(message['msg_id'],caller_id,record))
        row=self.db.execute('SELECT caller_id,envelope FROM inbound_parent WHERE id=?',(message['msg_id'],)).fetchone()
        if row!=(caller_id,record):raise ValueError('parent_conflict')
    def reply(self,parent_id,marker,meta):
        if not isinstance(marker,str) or not MARKER.fullmatch(marker): raise ValueError('invalid_marker')
        caller=meta.get('antigravity.google/conversation_id') if isinstance(meta,dict) else None
        row=self.db.execute('SELECT caller_id,envelope,reply FROM inbound_parent WHERE id=?',(parent_id,)).fetchone()
        if not row or caller!=row[0]: raise ValueError('caller_or_parent_denied')
        delivery=self.db.execute('SELECT status FROM claims WHERE id=?',(parent_id,)).fetchone()
        if not delivery or delivery[0] not in ('accepted','consumed','replied'):raise ValueError('parent_not_accepted')
        original=json.loads(row[1]); seen=row[2]
        if seen:
            result=json.loads(seen)
            if result['text']!=marker:raise ValueError('reply_conflict')
            # Previous uncertain write is not replayed.
            return {'status':'unknown','msg_id':result['msg_id'],'replayed':False}
        response=make_message(self.box.key,from_host=original['to_host'],from_alias=original['to_alias'],to_host=original['from_host'],to_alias=original['from_alias'],text=marker,reply_to=parent_id)
        # Reserve one exact reply before outbound file operation. Concurrent callers refused.
        encoded=json.dumps(response,sort_keys=True,separators=(',',':'))
        change=self.db.execute('UPDATE inbound_parent SET reply=? WHERE id=? AND reply IS NULL',(encoded,parent_id))
        if change.rowcount!=1:raise ValueError('reply_already_claimed')
        try:self.box.put(response)
        except (OSError,ValueError):return {'status':'unknown','msg_id':response['msg_id'],'replayed':False}
        return {'status':'queued','msg_id':response['msg_id'],'replayed':False}
