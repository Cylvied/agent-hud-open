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
        json!({"name":NAMES[0],"description":"Prepare a local draft for a person to review. Does not publish or send to any agent. Use a stable request_id for an identical retry.","readOnly":false,"inputSchema":schema(json!({"request_id":{"type":"string","format":"uuid"},"text":{"type":"string","minLength":1,"maxLength":8192}}), &["request_id","text"])}),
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
    let ancestry: Vec<_> = std::iter::once(parent)
        .chain(agent_hud_runtime::app_ancestors(parent))
        .collect();
    match_snapshot(&caller, snapshot, &ancestry)?;
    Ok(caller)
}
fn match_snapshot(caller: &Caller, snapshot: &Value, ancestry: &[u32]) -> Result<()> {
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
    let local = init_private(&ledger_path(root))?;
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
            let m = Envelope::draft(
                c.local_host.clone(),
                c.local_alias.clone(),
                c.peer_host.clone(),
                c.peer_alias.clone(),
                args.text,
                None,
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
                    if r.reply_to.as_deref() == Some(&m.msg_id)
                        && c.route(&r, true)
                        && status(&local, &m.msg_id)? == "queued"
                        && status(&local, &r.msg_id)? == "accepted"
                    {
                        replies.push(json!({"id":r.msg_id,"text":r.text,"review_status":"accepted","source_host":r.from_host,"source_alias":r.from_alias}));
                    }
                }
            }
            Ok(json!({"id":m.msg_id,"replies":replies,"agent_consumed":"unknown"}))
        }
        _ => Err("Unsupported peer draft operation".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(root: &Path, shared: &Path) -> Config {
        fs::create_dir(root).unwrap();
        agent_hud_platform::delivery::private_dir(&super::super::config::private_root(root))
            .unwrap();
        local_write(&config_path(root),&serde_json::to_vec(&json!({"enabled":true,"shared_dir":shared,"local_host":"mac","local_alias":"review","peer_host":"windows","peer_alias":"review","key_hex":"ab".repeat(32),"allowed_callers":[{"client":"codex","session_id":"10000000-0000-4000-8000-000000000001"}]})).unwrap()).unwrap();
        config_at(&config_path(root)).unwrap().unwrap()
    }
    #[test]
    fn stage_own_status_and_reviewed_reply_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("private");
        let shared = tmp.path().join("share");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(shared.join("messages")).unwrap();
        fs::create_dir(shared.join("review-receipts")).unwrap();
        let c = fixture(&root, &shared);
        let caller = &c.allowed_callers[0];
        let args = json!({"name":"peer_stage","arguments":{"request_id":"20000000-0000-4000-8000-000000000001","text":"only a draft"}});
        let result = local_call(&root, &c, caller, &args).unwrap();
        assert_eq!(result["status"], "pending");
        assert_eq!(local_call(&root, &c, caller, &args).unwrap(), result);
        assert_eq!(fs::read_dir(shared.join("messages")).unwrap().count(), 0);
        let mut wrong = args.clone();
        wrong["arguments"]["text"] = json!("changed");
        assert!(local_call(&root, &c, caller, &wrong).is_err());
        wrong = args.clone();
        wrong["arguments"]["to_host"] = json!("other");
        assert!(local_call(&root, &c, caller, &wrong).is_err());
        let id = result["id"].as_str().unwrap();
        let read = json!({"name":"peer_status","arguments":{"id":id}});
        let other = Caller {
            client: "codex".into(),
            session_id: "10000000-0000-4000-8000-000000000002".into(),
        };
        assert!(local_call(&root, &c, &other, &read).is_err());
        assert_eq!(
            local_call(&root, &c, caller, &read).unwrap()["status"],
            "pending"
        );
        assert!(local_call(
            &root,
            &c,
            caller,
            &json!({"name":"publish","arguments":{"id":id}})
        )
        .is_err());
        let local = ledger_path(&root);
        let key = protocol::key(&c.key_hex).unwrap();
        let m = own(&local, id, &c, caller, &key, now()).unwrap();
        mark(&local, id, "queued").unwrap();
        let reply = Envelope::draft(
            "windows".into(),
            "review".into(),
            "mac".into(),
            "review".into(),
            "reviewed reply".into(),
            Some(id.into()),
            now(),
            &key,
        )
        .unwrap();
        let q = json!({"name":"peer_replies","arguments":{"id":id}});
        assert_eq!(
            local_call(&root, &c, caller, &q).unwrap()["replies"],
            json!([])
        );
        local_write(
            &file(&local, &reply.msg_id, "reviewed").unwrap(),
            &encode(&reply).unwrap(),
        )
        .unwrap();
        assert_eq!(
            local_call(&root, &c, caller, &q).unwrap()["replies"][0]["text"],
            "reviewed reply"
        );
        assert!(local_call(&root, &c, &other, &q).is_err());
        let receipt = ReviewReceipt::create(&m, "accepted", &key, now()).unwrap();
        cache_receipt(&local, &m, &serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert_eq!(
            local_call(&root, &c, caller, &read).unwrap()["retained_status"],
            "accepted"
        );
        assert_eq!(
            local_call(&root, &c, caller, &read).unwrap()["native_consumed"],
            "unknown"
        );
    }
    #[test]
    fn guarded_host_entry_disabled_and_wrong_identity_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("private");
        let shared = tmp.path().join("not-opened");
        assert!(tools(&root).is_empty());
        let c = fixture(&root, &shared);
        let caller = &c.allowed_callers[0];
        let args = json!({"name":"peer_stage","arguments":{"request_id":"20000000-0000-4000-8000-000000000002","text":"guarded entry"},"peer_caller":{"client":"codex","sessionId":caller.session_id,"turnId":"30000000-0000-4000-8000-000000000001"},"parent":std::process::id()});
        let snap = json!({"mode":"live","generatedAt":chrono::Utc::now().to_rfc3339(),"sessions":[{"source":"codex","id":caller.session_id,"parentId":null,"hooks":{"state":"running","pids":[std::process::id()]}}]});
        assert_eq!(tools(&root).len(), 3);
        let mut invalid = args.clone();
        invalid["peer_caller"] = Value::Null;
        assert!(call(&root, &invalid, &snap).is_err());
        invalid = args.clone();
        invalid["peer_caller"]["sessionId"] = json!("10000000-0000-4000-8000-000000000099");
        assert!(call(&root, &invalid, &snap).is_err());
        invalid = args.clone();
        invalid["peer_caller"]["turnId"] = Value::Null;
        assert!(call(&root, &invalid, &snap).is_err());
        assert!(!ledger_path(&root).exists());
        assert_eq!(call(&root, &args, &snap).unwrap()["status"], "pending");
        assert!(!shared.exists()); // transport unavailable yet stage remains local-only
    }
    #[test]
    fn caller_snapshot_requires_exact_root_and_matching_process() {
        let caller = Caller {
            client: "codex".into(),
            session_id: "10000000-0000-4000-8000-000000000001".into(),
        };
        let mut snap = json!({"mode":"live","generatedAt":chrono::Utc::now().to_rfc3339(),"sessions":[{"source":"codex","id":caller.session_id,"parentId":null,"hooks":{"state":"running","pids":[10]}}]});
        assert!(match_snapshot(&caller, &snap, &[10]).is_ok());
        assert!(match_snapshot(&caller, &snap, &[11]).is_err());
        snap["sessions"][0]["parentId"] = json!("parent");
        assert!(match_snapshot(&caller, &snap, &[10]).is_err());
        snap["sessions"][0]["parentId"] = Value::Null;
        let duplicate = snap["sessions"][0].clone();
        snap["sessions"].as_array_mut().unwrap().push(duplicate);
        assert!(match_snapshot(&caller, &snap, &[10]).is_err());
    }
}
