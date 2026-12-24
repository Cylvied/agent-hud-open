"""Bounded filesystem mailbox + durable local claim ledger (opt-in tests)."""
import json
import os
from pathlib import Path
import sqlite3
import tempfile
import uuid
from protocol import canonical, now_ms, signed, validate, STATUSES

MAX_ENVELOPE = 24 * 1024
TRANSITIONS = {'queued': {'accepted','rejected','unknown'}, 'accepted': {'consumed','replied','unknown'}, 'consumed': {'replied','unknown'}}

def _pairs(pairs):
    d={}
    for k,v in pairs:
        if k in d: raise ValueError('duplicate_field')
        d[k]=v
    return d

def decode(raw):
    if len(raw)>MAX_ENVELOPE: raise ValueError('oversize_envelope')
    return json.loads(raw.decode('utf-8'), object_pairs_hook=_pairs, parse_constant=lambda _: (_ for _ in ()).throw(ValueError('invalid_json_constant')))

def _id(msg_id):
    if not isinstance(msg_id,str) or str(uuid.UUID(msg_id)) != msg_id: raise ValueError('invalid_id')
    return msg_id

class Mailbox:
    def __init__(self, root, key, allowed_routes):
        self.root=Path(root).resolve(strict=True)
        if not self.root.is_dir(): raise ValueError('invalid_root')
        self.key=key; self.allowed_routes=allowed_routes
        for sub in ('messages','receipts'):
            path=self.root/sub
            path.mkdir(mode=0o700,exist_ok=True)
            if path.is_symlink() or not path.is_dir(): raise ValueError('invalid_mailbox_directory')
    def _store(self, folder, msg_id, value):
        target=self.root/folder/(_id(msg_id)+'.json')
        raw=canonical(value)
        if len(raw)>MAX_ENVELOPE: raise ValueError('oversize_envelope')
        fd,temp=tempfile.mkstemp(prefix='.pending-',dir=target.parent)
        try:
            with os.fdopen(fd,'wb') as f: f.write(raw); f.flush(); os.fsync(f.fileno())
            try: os.link(temp,target)
            except FileExistsError:
                if target.is_symlink() or self._read(target)!=raw: raise ValueError('id_conflict')
        finally: os.unlink(temp)
        return target
    @staticmethod
    def _read(path):
        if path.is_symlink() or not path.is_file(): raise ValueError('invalid_mailbox_file')
        with path.open('rb') as f: raw=f.read(MAX_ENVELOPE+1)
        if len(raw)>MAX_ENVELOPE: raise ValueError('oversize_envelope')
        return raw
    def put(self,message):
        validate(message,self.key,allowed_routes=self.allowed_routes)
        return self._store('messages',message['msg_id'],message)
    def read(self,msg_id,at_ms=None):
        value=decode(self._read(self.root/'messages'/(_id(msg_id)+'.json')))
        if value.get('msg_id')!=msg_id: raise ValueError('id_mismatch')
        return validate(value,self.key,allowed_routes=self.allowed_routes,at_ms=at_ms)
    def publish_receipt(self,msg_id,status,detail_code,updated_at_ms=None):
        if status not in STATUSES or not isinstance(detail_code,str) or not detail_code.isascii() or len(detail_code)>128: raise ValueError('invalid_receipt')
        receipt=signed(dict(msg_id=_id(msg_id),status=status,detail_code=detail_code,updated_at_ms=now_ms() if updated_at_ms is None else updated_at_ms),self.key)
        # Distinct immutable receipt files; state transitions enforced by local ledger.
        return self._store('receipts',str(uuid.uuid5(uuid.UUID(msg_id),status)),receipt)

class Ledger:
    """Local DB, never use SQLite directly on the remote share. Claim before send.
    Crash after claim leaves unknown; never release or automatically replay.
    """
    def __init__(self,path):
        self.db=sqlite3.connect(path, timeout=5, isolation_level=None)
        self.db.execute('CREATE TABLE IF NOT EXISTS claims(id TEXT PRIMARY KEY, fingerprint BLOB NOT NULL, status TEXT NOT NULL, updated INTEGER NOT NULL)')
    def claim(self,message):
        import hashlib
        msg_id=_id(message['msg_id']); fingerprint=hashlib.sha256(canonical(message)).digest()
        cur=self.db.execute('INSERT OR IGNORE INTO claims VALUES (?,?,?,?)',(msg_id,fingerprint,'queued',now_ms()))
        if cur.rowcount==1:return True
        old=self.db.execute('SELECT fingerprint FROM claims WHERE id=?',(msg_id,)).fetchone()[0]
        if old!=fingerprint:raise ValueError('id_conflict')
        return False
    def advance(self,msg_id,status):
        current=self.status(msg_id)
        if status not in TRANSITIONS.get(current,set()): raise ValueError('invalid_transition')
        cur=self.db.execute('UPDATE claims SET status=?,updated=? WHERE id=? AND status=?',(status,now_ms(),msg_id,current))
        if cur.rowcount!=1:raise ValueError('transition_race')
    def status(self,msg_id):
        row=self.db.execute('SELECT status FROM claims WHERE id=?',(_id(msg_id),)).fetchone()
        return row[0] if row else None
