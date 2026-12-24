"""Opt-in peer mailbox wire contract. No network or client access here."""
import hashlib
import hmac
import json
import re
import time
import uuid

FIELDS = frozenset(('version','msg_id','reply_to','from_host','from_alias','to_host','to_alias','kind','text','created_at_ms','expires_at_ms','sig'))
MAX_TEXT_BYTES = 8192
MAX_TTL_MS = 600_000
CLOCK_SKEW_MS = 30_000
ALIAS = re.compile(r'[A-Za-z0-9][A-Za-z0-9_-]{0,63}\Z')
STATUSES = frozenset(('queued','accepted','consumed','replied','rejected','unknown'))

def now_ms():
    return time.time_ns() // 1_000_000

def canonical(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(',', ':'), allow_nan=False).encode('utf-8')

def signed(value, key):
    if not isinstance(key, bytes) or len(key) < 32:
        raise ValueError('invalid_key')
    value = {k: v for k, v in value.items() if k != 'sig'}
    value['sig'] = hmac.new(key, canonical(value), hashlib.sha256).hexdigest()
    return value

def _uuid(value):
    return isinstance(value, str) and str(uuid.UUID(value)) == value

def validate(message, key, *, allowed_routes, at_ms=None):
    """Return exact envelope if authenticated, scoped and fresh; else ValueError.

    allowed_routes is a collection of (from_host, from_alias,to_host,to_alias)
    tuples. Each application's private config maps approved aliases to exact IDs.
    """
    if not isinstance(message, dict) or set(message) != FIELDS:
        raise ValueError('invalid_fields')
    if type(message['version']) is not int or message['version'] != 1:
        raise ValueError('invalid_version')
    try:
        message_id_ok = _uuid(message['msg_id'])
        reply_id_ok = message['reply_to'] is None or _uuid(message['reply_to'])
    except (ValueError, AttributeError):
        raise ValueError('invalid_id') from None
    if not message_id_ok or not reply_id_ok or message['msg_id'] == message['reply_to']:
        raise ValueError('invalid_id')
    if message['kind'] not in ('request','reply') or ((message['kind']=='reply') != (message['reply_to'] is not None)):
        raise ValueError('invalid_kind')
    route = tuple(message[k] for k in ('from_host','from_alias','to_host','to_alias'))
    if not all(isinstance(v,str) and ALIAS.fullmatch(v) for v in route) or route not in allowed_routes:
        raise ValueError('route_denied')
    text = message['text']
    if not isinstance(text,str) or not text.strip() or len(text.encode('utf-8')) > MAX_TEXT_BYTES:
        raise ValueError('invalid_text')
    c,e=message['created_at_ms'],message['expires_at_ms']; now=now_ms() if at_ms is None else at_ms
    if type(c) is not int or type(e) is not int or not (0 < e-c <= MAX_TTL_MS) or c > now+CLOCK_SKEW_MS or e <= now:
        raise ValueError('invalid_or_expired_time')
    sig=message['sig']
    if not isinstance(sig,str) or not re.fullmatch('[0-9a-f]{64}',sig) or not hmac.compare_digest(sig,signed(message,key)['sig']):
        raise ValueError('invalid_signature')
    return message


def make_message(key, *, from_host, from_alias, to_host, to_alias, text, reply_to=None, ttl_ms=MAX_TTL_MS):
    now=now_ms()
    return signed(dict(version=1,msg_id=str(uuid.uuid4()),reply_to=reply_to,from_host=from_host,from_alias=from_alias,to_host=to_host,to_alias=to_alias,kind='reply' if reply_to else 'request',text=text,created_at_ms=now,expires_at_ms=now+ttl_ms),key)
