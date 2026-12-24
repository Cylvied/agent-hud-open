//! Local-only opt-in draft staging. This is deliberately not a transport.
use super::*;
use serde::Serialize;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Caller {
    pub client: String,
    pub session_id: String,
}
impl Caller {
    fn valid(&self) -> bool {
        matches!(self.client.as_str(), "codex" | "antigravity") && protocol::id(&self.session_id)
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    caller: Caller,
    request_id: String,
    envelope: Envelope,
}
const ORIGIN_MAX: usize = MAX_ENVELOPE + 1024;
const NAMES: [&str; 3] = ["peer_stage", "peer_status", "peer_replies"];

pub(crate) fn answers(params: &Value) -> bool {
    params["name"].as_str().is_some_and(|n| NAMES.contains(&n))
}
fn schema(fields: Value, required: &[&str]) -> Value {
    json!({"type":"object","additionalProperties":false,"properties":fields,"required":required})
}
pub(crate) fn tools(root: &Path) -> Vec<Value> {
    if !config_at(&config_path(root))
        .ok()
        .flatten()
        .is_some_and(|c| valid_allowlist(&c.allowed_callers) && !c.allowed_callers.is_empty())
    {
        return vec![];
    }
    vec![
        json!({"name":NAMES[0],"description":"Prepare a local draft for a person to review. Does not publish or send to any agent. A reply_to is allowed only for a fresh reviewed inbound message explicitly handed to this exact caller. Use a stable request_id for an identical retry.","readOnly":false,"inputSchema":schema(json!({"request_id":{"type":"string","format":"uuid"},"text":{"type":"string","minLength":1,"maxLength":8192},"reply_to":{"type":"string","format":"uuid"}}), &["request_id","text"])}),
        json!({"name":NAMES[1],"description":"Read your own draft's local status. Human review receipts appear only after a person refreshes the app. Does not refresh the network or infer agent consumption.","readOnly":true,"inputSchema":schema(json!({"id":{"type":"string","format":"uuid"}}), &["id"])}),
        json!({"name":NAMES[2],"description":"Read only locally human-reviewed replies correlated to your own draft. Does not refresh or wait for messages.","readOnly":true,"inputSchema":schema(json!({"id":{"type":"string","format":"uuid"}}), &["id"])}),
    ]
}
pub(super) fn valid_allowlist(callers: &[Caller]) -> bool {
    callers.len() <= 16
        && callers
            .iter()
            .enumerate()
            .all(|(i, c)| c.valid() && !callers[..i].contains(c))
}
fn verified_caller(c: &Config, params: &Value, snapshot: &Value) -> Result<Caller> {
    let raw = &params["peer_caller"];
    let caller = Caller {
        client: raw["client"]
            .as_str()
            .ok_or("Peer caller unavailable")?
            .to_owned(),
        session_id: raw["sessionId"]
            .as_str()
            .ok_or("Peer caller unavailable")?
            .to_owned(),
    };
    if !caller.valid()
        || !valid_allowlist(&c.allowed_callers)
        || !c.allowed_callers.contains(&caller)
    {
        return Err("Peer caller not allowed".into());
    }
    if caller.client == "codex" && !raw["turnId"].as_str().is_some_and(protocol::id) {
        return Err("Peer caller turn unavailable".into());
    }
    let parent = params["parent"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p > 0)
        .ok_or("Peer caller process unavailable")?;
    if caller.client == "codex" {
        let stamp = agent_hud_platform::peer_process_stamp(parent)
            .ok_or("Peer caller process unavailable")?;
        match_codex_snapshot(
            &caller,
            snapshot,
            raw["turnId"]
                .as_str()
                .ok_or("Peer caller turn unavailable")?,
            parent,
            &stamp,
        )?;
    } else {
        let ancestry: Vec<_> = std::iter::once(parent)
            .chain(agent_hud_runtime::app_ancestors(parent))
            .collect();
        match_snapshot(&caller, snapshot, &ancestry)?;
    }
    Ok(caller)
}
fn exact_root<'a>(caller: &Caller, snapshot: &'a Value) -> Result<&'a Value> {
    let generated = snapshot["generatedAt"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .ok_or("Peer caller snapshot time unavailable")?;
    let age = now().saturating_sub(generated.timestamp_millis());
    if snapshot["mode"] != "live" || !(-30000..=60000).contains(&age) {
        return Err("Peer caller snapshot is not recent and live".into());
    }
    let sessions = snapshot["sessions"]
        .as_array()
        .ok_or("Peer caller snapshot unavailable")?;
    let prefixed = format!("{}:{}", caller.client, caller.session_id);
    let mut found = sessions.iter().filter(|s| {
        s["source"] == caller.client && (s["id"] == caller.session_id || s["id"] == prefixed)
    });
    let row = found.next().ok_or("Peer caller session unavailable")?;
    if found.next().is_some()
        || row["archived"] == true
        || row.get("parentId") != Some(&Value::Null)
    {
        return Err("Peer caller session not verified".into());
    }
    Ok(row)
}
fn match_codex_snapshot(
    caller: &Caller,
    snapshot: &Value,
    turn: &str,
    parent: u32,
    stamp: &str,
) -> Result<()> {
    let row = exact_root(caller, snapshot)?;
    let proof = &row["codexPeerCaller"];
    let parse = |v: &Value| {
        v.as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp_millis())
    };
    let at = parse(&proof["at"]).ok_or("Codex UserPromptSubmit evidence unavailable")?;
    let began =
        parse(&row["liveFacts"]["turnStartedAt"]).ok_or("Codex live turn evidence unavailable")?;
    if caller.client != "codex"
        || !protocol::id(turn)
        || stamp.is_empty()
        || parent == 0
        || row["state"] != "running"
        || row["liveFacts"]["turnId"] != turn
        || proof["turnId"] != turn
        || proof["pid"].as_u64() != Some(u64::from(parent))
        || proof["stamp"].as_str() != Some(stamp)
        || !(0..=600_000).contains(&now().saturating_sub(at))
        || at.abs_diff(began) > 30_000
    {
        return Err("Codex peer caller exact turn/process evidence not verified".into());
    }
    // A shared native server can host multiple root threads. Refuse when the
    // snapshot names another live root with the same process evidence; never
    // choose a thread based on a shared process alone.
    if snapshot["sessions"].as_array().is_some_and(|rows| {
        rows.iter().any(|s| {
            s["source"] == "codex"
                && s["id"] != row["id"]
                && s["state"] == "running"
                && s["codexPeerCaller"]["pid"] == proof["pid"]
                && s["codexPeerCaller"]["stamp"] == proof["stamp"]
        })
    }) {
        return Err("Codex shared native process has ambiguous active root sessions".into());
    }
    // Known active subagent rows cannot share this root's peer allowance. The
    // native metadata must still identify the root exactly, never a child id.
    if snapshot["sessions"].as_array().is_some_and(|rows| {
        rows.iter().any(|s| {
            s["source"] == "codex" && s["parentId"] == row["id"] && s["state"] == "running"
        })
    }) {
        return Err("Codex root has an ambiguous active subagent".into());
    }
    Ok(())
}
fn match_snapshot(caller: &Caller, snapshot: &Value, ancestry: &[u32]) -> Result<()> {
    let row = exact_root(caller, snapshot)?;
    if caller.client == "codex"
        || !(row["hooks"]["state"] == "running" || row["state"] == "running")
        || !row["hooks"]["pids"].as_array().is_some_and(|pids| {
            pids.iter().any(|pid| {
                pid.as_u64()
                    .is_some_and(|pid| ancestry.iter().any(|p| u64::from(*p) == pid))
            })
        })
    {
        return Err("Peer caller session or process not verified".into());
    }
    Ok(())
}
fn read_origin(local: &Path, id: &str) -> Result<Origin> {
    serde_json::from_slice(&read(&file(local, id, "agent-origin")?, ORIGIN_MAX)?)
        .map_err(|_| "Invalid draft origin".into())
}
fn own(
    local: &Path,
    id: &str,
    c: &Config,
    caller: &Caller,
    key: &hmac::Key,
    at: i64,
) -> Result<Envelope> {
    let owner = read_origin(local, id)?;
    let m = read_envelope(&file(local, id, "json")?, key, at, true)?;
    if &owner.caller != caller || owner.envelope != m || !c.route(&m, false) {
        return Err("Draft not owned by this caller".into());
    }
    Ok(m)
}
pub(super) fn origin(local: &Path, m: &Envelope) -> Result<Option<Value>> {
    let path = file(local, &m.msg_id, "agent-origin")?;
    if !path.try_exists().map_err(io_err)? {
        return Ok(None);
    }
    let owner = read_origin(local, &m.msg_id)?;
    if owner.envelope != *m || !owner.caller.valid() {
        return Err("Invalid draft origin".into());
    }
    Ok(Some(json!(owner.caller)))
}
fn cached_status(local: &Path, m: &Envelope, key: &hmac::Key, at: i64) -> Result<Value> {
    let mut s = status(local, &m.msg_id)?;
    if s == "queued" {
        if let Ok(raw) = read(&file(local, &m.msg_id, "agent-receipt")?, MAX_ENVELOPE) {
            if let Ok(r) = serde_json::from_slice::<ReviewReceipt>(&raw) {
                if r.verify(m, key, at).is_ok() {
                    s = if r.status == "accepted" {
                        "accepted"
                    } else {
                        "rejected"
                    };
                }
            }
        }
    }
    Ok(
        json!({"id":m.msg_id,"status":if m.expires_at_ms<=at{"expired"}else{s},"retained_status":s,"native_consumed":"unknown"}),
    )
}
pub(super) fn cache_receipt(local: &Path, m: &Envelope, bytes: &[u8]) -> Result<()> {
    // Only the human-facing state reader calls this after receipt verification.
    if origin(local, m)?.is_none() {
        return Ok(());
    }
    let path = file(local, &m.msg_id, "agent-receipt")?;
    if path.exists() {
        if read(&path, MAX_ENVELOPE)? == bytes {
            return Ok(());
        }
        return Err("Conflicting reviewed receipt".into());
    }
    local_write(&path, bytes)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    request_id: String,
    text: String,
    #[serde(default)]
    reply_to: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    id: String,
}
pub(crate) fn call(root: &Path, params: &Value, snapshot: &Value) -> Result<Value> {
    let _guard = LOCK.lock().map_err(|_| "Peer mailbox lock unavailable")?;
    let c = config_at(&config_path(root))?.ok_or("Peer mailbox disabled")?;
    let caller = verified_caller(&c, params, snapshot)?;
    local_call(root, &c, &caller, params)
}
fn local_call(root: &Path, c: &Config, caller: &Caller, params: &Value) -> Result<Value> {
    let key = protocol::key(&c.key_hex)?;
    let ledger = ledger_path(root);
    let local = if params["name"] == "peer_stage" {
        init_private(&ledger)?
    } else {
        agent_hud_platform::verify_peer_private_path(&ledger, true)?;
        directory(&ledger)?
    };
    let at = now();
    let args = params["arguments"].clone();
    match params["name"].as_str() {
        Some("peer_stage") => {
            let args: Stage =
                serde_json::from_value(args).map_err(|_| "Invalid draft arguments")?;
            let claim = file(&local, &args.request_id, "agent-request")?;
            if claim.exists() {
                let record: Origin = serde_json::from_slice(&read(&claim, ORIGIN_MAX)?)
                    .map_err(|_| "Draft attempt uncertain")?;
                if record.caller != *caller
                    || record.request_id != args.request_id
                    || record.envelope.text != args.text
                    || record.envelope.reply_to != args.reply_to
                {
                    return Err("Conflicting draft request ID".into());
                }
                let m = own(&local, &record.envelope.msg_id, c, caller, &key, at)?;
                return cached_status(&local, &m, &key, at);
            }
            let mut pending = 0;
            for (n, entry) in fs::read_dir(&local).map_err(io_err)?.enumerate() {
                if n >= 4093 {
                    return Err("Private ledger requires archiving".into());
                }
                let path = entry.map_err(io_err)?.path();
                if path.extension().and_then(|s| s.to_str()) != Some("agent-origin") {
                    continue;
                }
                let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let owner = read_origin(&local, id)?;
                if owner.caller == *caller
                    && owner.envelope.expires_at_ms > at
                    && status(&local, id)? == "pending"
                {
                    pending += 1;
                }
                if pending >= 8 {
                    return Err("Too many pending drafts for this caller".into());
                }
            }
            if let Some(parent) = args.reply_to.as_deref() {
                native_delivery::verify_reply_parent(&local, c, caller, parent, &key, at)?;
            }
            let m = Envelope::draft(
                c.local_host.clone(),
                c.local_alias.clone(),
                c.peer_host.clone(),
                c.peer_alias.clone(),
                args.text,
                args.reply_to,
                at,
                &key,
            )?;
            let record = Origin {
                caller: caller.clone(),
                request_id: args.request_id,
                envelope: m.clone(),
            };
            let raw = serde_json::to_vec(&record).map_err(|_| "Invalid draft origin")?;
            local_write(&claim, &raw)?;
            local_write(&file(&local, &m.msg_id, "agent-origin")?, &raw)?;
            local_write(&file(&local, &m.msg_id, "json")?, &encode(&m)?)?;
            cached_status(&local, &m, &key, at)
        }
        Some("peer_status" | "peer_replies") => {
            let args: Query =
                serde_json::from_value(args).map_err(|_| "Invalid query arguments")?;
            let m = own(&local, &args.id, c, caller, &key, at)?;
            if params["name"] == "peer_status" {
                return cached_status(&local, &m, &key, at);
            }
            let mut replies = vec![];
            for (n, ent) in fs::read_dir(&local).map_err(io_err)?.enumerate() {
                if n >= 4096 {
                    return Err("Private ledger requires archiving".into());
                }
                let path = ent.map_err(io_err)?.path();
                if path.extension().and_then(|s| s.to_str()) != Some("reviewed") {
                    continue;
                }
                if let Ok(r) = read_envelope(&path, &key, at, true) {
                    if r.kind == "reply"
                        && r.reply_to.as_deref() == Some(&m.msg_id)
                        && c.route(&r, true)
                        && status(&local, &m.msg_id)? == "queued"
                        && status(&local, &r.msg_id)? == "accepted"
                    {
                        replies.push(json!({"id":r.msg_id,"text":r.text,"review_status":"accepted","source_host":r.from_host,"source_alias":r.from_alias,"created_at_ms":r.created_at_ms}));
                    }
                }
            }
            replies.sort_by(|a, b| {
                b["created_at_ms"]
                    .as_i64()
                    .cmp(&a["created_at_ms"].as_i64())
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            });
            let truncated = replies.len() > 16;
            replies.truncate(16);
            Ok(
                json!({"id":m.msg_id,"replies":replies,"truncated":truncated,"agent_consumed":"unknown"}),
            )
        }
        _ => Err("Unsupported peer draft operation".into()),
    }
}

#[cfg(test)]
mod tests;
