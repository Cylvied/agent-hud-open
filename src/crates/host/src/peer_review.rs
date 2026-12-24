//! Opt-in human-reviewed file mailbox. It only stages and reviews text. No
//! watchers or network listeners; separately opted-in agent drafts stay local.
pub(crate) mod agent_drafts;
mod approval;
mod config;
mod native_delivery;
mod protocol;
mod sftp;
mod transport;
#[cfg(test)]
use config::private_root;
use config::{config_at, config_path, init_private, ledger_path, Config};
use protocol::{Envelope, ReviewReceipt, MAX_ENVELOPE};
use ring::hmac;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::Manager;

static LOCK: Mutex<()> = Mutex::new(());

type Result<T> = std::result::Result<T, String>;
fn io_err(_: std::io::Error) -> String {
    "Peer mailbox file operation failed".into()
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn read(path: &Path, max: usize) -> Result<Vec<u8>> {
    let m = fs::symlink_metadata(path).map_err(io_err)?;
    if !m.is_file() || m.file_type().is_symlink() || m.len() > max as u64 {
        return Err("Invalid mailbox file".into());
    }
    let f = fs::File::open(path).map_err(io_err)?;
    let mut out = Vec::new();
    f.take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(io_err)?;
    if out.len() > max {
        return Err("Mailbox file too large".into());
    }
    Ok(out)
}
fn directory(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() || !fs::symlink_metadata(path).map_err(io_err)?.is_dir() {
        return Err("Mailbox directory must exist and be local or mounted".into());
    }
    fs::canonicalize(path).map_err(io_err)
}
fn file(folder: &Path, id: &str, suffix: &str) -> Result<PathBuf> {
    if !protocol::id(id) {
        return Err("Invalid message ID".into());
    }
    Ok(folder.join(format!("{id}.{suffix}")))
}
fn local_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path).map_err(io_err)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(io_err)
}
fn publish(folder: &Path, id: &str, bytes: &[u8]) -> Result<()> {
    // A filesystem that cannot create an exclusive link fails closed. A
    // partially written temp is never read as an inbox message.
    let target = file(folder, id, "json")?;
    let temp = folder.join(format!(".pending-{}", uuid::Uuid::new_v4()));
    local_write(&temp, bytes)?;
    let result = fs::hard_link(&temp, &target).map_err(io_err);
    let _ = fs::remove_file(&temp);
    result
}
fn decode_envelope(
    raw: &[u8],
    id: &str,
    key: &hmac::Key,
    at: i64,
    historical: bool,
) -> Result<Envelope> {
    let m: Envelope = serde_json::from_slice(raw).map_err(|_| "Invalid peer envelope")?;
    m.verify(
        key,
        if historical {
            at.min(m.expires_at_ms.saturating_sub(1))
        } else {
            at
        },
    )?;
    if m.msg_id != id {
        return Err("Peer ID mismatch".into());
    }
    Ok(m)
}
fn read_envelope(path: &Path, key: &hmac::Key, at: i64, historical: bool) -> Result<Envelope> {
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Invalid peer filename")?;
    decode_envelope(&read(path, MAX_ENVELOPE)?, id, key, at, historical)
}
fn remote_envelope(
    remote: &transport::Remote,
    id: &str,
    key: &hmac::Key,
    at: i64,
) -> Result<Envelope> {
    decode_envelope(&remote.get(transport::MESSAGES, id)?, id, key, at, false)
}
fn envelope(path: &Path, key: &hmac::Key, at: i64) -> Result<Envelope> {
    read_envelope(path, key, at, false)
}
fn correlate_reply(m: &Envelope, c: &Config, local: &Path, key: &hmac::Key, at: i64) -> Result<()> {
    if let Some(parent) = &m.reply_to {
        let original = read_envelope(&file(local, parent, "json")?, key, at, true)?;
        if !c.route(&original, false)
            || status(local, parent)? != "queued"
            || original.msg_id != *parent
        {
            return Err("Reply parent was not published by this host".into());
        }
    }
    Ok(())
}
fn status(local: &Path, id: &str) -> Result<&'static str> {
    for (suffix, status) in [
        ("queued", "queued"),
        ("reviewed", "accepted"),
        ("rejected", "rejected"),
        ("attempt", "unknown"),
        ("decision", "unknown"),
    ] {
        let path = file(local, id, suffix)?;
        if path.exists() {
            return Ok(status);
        }
    }
    Ok("pending")
}
fn encode(m: &Envelope) -> Result<Vec<u8>> {
    let raw = serde_json::to_vec(m).map_err(|_| "Invalid peer envelope")?;
    if raw.len() > MAX_ENVELOPE {
        return Err("Encoded peer envelope exceeds the mailbox limit".into());
    }
    Ok(raw)
}
fn mark(local: &Path, id: &str, suffix: &str) -> Result<()> {
    local_write(&file(local, id, suffix)?, b"")
}

fn process(root: &Path, method: &str, params: &Value) -> Result<Value> {
    let config_path = config_path(root);
    let Some(c) = config_at(&config_path)? else {
        return if method == "state" {
            Ok(json!({"enabled":false,"config_path":config_path}))
        } else {
            Err("Peer mailbox is disabled".into())
        };
    };
    let key = protocol::key(&c.key_hex)?;
    let local = init_private(&ledger_path(root))?;
    let remote = if method == "stage" {
        None
    } else {
        Some(transport::Remote::from_config(&c, &local)?)
    };
    let remote = || {
        remote
            .as_ref()
            .ok_or("Mailbox not available for this operation".to_string())
    };
    let at = now();
    let mid = || {
        params["id"]
            .as_str()
            .ok_or("Message ID required".to_string())
    };
    match method {
        "approval_preview" => {
            let op = params["operation"]
                .as_str()
                .ok_or("Approval operation required")?;
            if !matches!(op, "publish" | "review" | "reject") {
                return Err("Invalid approval operation".into());
            }
            let incoming = op != "publish";
            let id = mid()?;
            let m = if incoming {
                remote_envelope(remote()?, id, &key, at)?
            } else {
                envelope(&file(&local, id, "json")?, &key, at)?
            };
            if !c.route(&m, incoming)
                || status(&local, id)? != "pending"
                || params["sig"].as_str() != Some(m.sig.as_str())
            {
                return Err("Message is no longer pending".into());
            }
            if incoming {
                correlate_reply(&m, &c, &local, &key, at)?;
            }
            Ok(json!({"envelope":m}))
        }
        "state" => {
            let mut rows = Vec::new();
            let mut candidates = Vec::new();
            for (id, raw) in remote()?.collect(transport::MESSAGES)? {
                if let Some(raw) = raw {
                    if let Ok(m) = decode_envelope(&raw, &id, &key, at, true) {
                        candidates.push((m, true));
                    }
                }
            }
            for (n, ent) in fs::read_dir(&local).map_err(io_err)?.enumerate() {
                if n >= 4096 {
                    return Err("Private ledger requires archiving".into());
                }
                let path = ent.map_err(io_err)?.path();
                if path.extension().and_then(|s| s.to_str()) == Some("json") {
                    if let Ok(m) = read_envelope(&path, &key, at, true) {
                        candidates.push((m, false));
                    }
                }
            }
            let receipt_rows = remote()?.collect(transport::RECEIPTS)?;
            for (m, incoming) in candidates {
                if !c.route(&m, incoming)
                    || (incoming && correlate_reply(&m, &c, &local, &key, at).is_err())
                {
                    continue;
                }
                let mut s = status(&local, &m.msg_id)?;
                // Local review must continue referring to the exact
                // authenticated row; replacement cannot inherit approval.
                if incoming && matches!(s, "accepted" | "rejected") {
                    let suffix = if s == "accepted" {
                        "reviewed"
                    } else {
                        "rejected"
                    };
                    if read(&file(&local, &m.msg_id, suffix)?, MAX_ENVELOPE).ok()
                        != Some(encode(&m)?)
                    {
                        s = "unknown";
                    }
                }
                if !incoming && s == "queued" {
                    if let Some(Some(raw)) = receipt_rows.get(&m.msg_id) {
                        if let Ok(r) = serde_json::from_slice::<ReviewReceipt>(raw) {
                            if r.verify(&m, &key, at).is_ok() {
                                agent_drafts::cache_receipt(&local, &m, raw)?;
                                s = if r.status == "accepted" {
                                    "accepted"
                                } else {
                                    "rejected"
                                };
                            }
                        }
                    }
                }
                rows.push(json!({"direction":if incoming{"inbound"}else{"outbound"},"status":if m.expires_at_ms<=at{"expired"}else{s},"retained_status":s,"native_status":native_delivery::state(&local,&m.msg_id),"agent_origin":if incoming{None}else{agent_drafts::origin(&local,&m)?},"envelope":m}));
            }
            Ok(
                json!({"enabled":true,"local_host":c.local_host,"local_alias":c.local_alias,"peer_host":c.peer_host,"peer_alias":c.peer_alias,"approved_target":c.approved_target,"rows":rows}),
            )
        }
        "stage" => {
            let text = params["text"]
                .as_str()
                .ok_or("Message text required")?
                .to_owned();
            let reply_to = params["reply_to"].as_str().map(str::to_owned);
            if let Some(parent) = &reply_to {
                let old: Envelope = serde_json::from_slice(&read(
                    &file(&local, parent, "reviewed")?,
                    MAX_ENVELOPE,
                )?)
                .map_err(|_| "Invalid reviewed parent")?;
                old.verify(&key, at)?;
                if old.msg_id != *parent {
                    return Err("Reviewed parent ID mismatch".into());
                }
                if !c.route(&old, true) || status(&local, parent)? != "accepted" {
                    return Err("Review original message before preparing a reply".into());
                }
            }
            let m = Envelope::draft(
                c.local_host,
                c.local_alias,
                c.peer_host,
                c.peer_alias,
                text,
                reply_to,
                at,
                &key,
            )?;
            local_write(&file(&local, &m.msg_id, "json")?, &encode(&m)?)?;
            Ok(
                json!({"id":m.msg_id,"status":"pending","row":{"direction":"outbound","status":"pending","envelope":m}}),
            )
        }
        "publish" => {
            let id = mid()?;
            let m = envelope(&file(&local, id, "json")?, &key, at)?;
            if params["sig"].as_str() != Some(m.sig.as_str())
                || !c.route(&m, false)
                || status(&local, id)? != "pending"
            {
                return Err("Message is no longer pending".into());
            }
            mark(&local, id, "attempt")?; // durable one-shot claim before I/O
            if remote()?
                .publish(transport::MESSAGES, id, &encode(&m)?)
                .is_err()
            {
                return Ok(json!({"status":"unknown"}));
            }
            if mark(&local, id, "queued").is_err() {
                return Ok(json!({"status":"unknown"}));
            }
            Ok(json!({"status":"queued"}))
        }
        "review" | "reject" => {
            let id = mid()?;
            let m = remote_envelope(remote()?, id, &key, at)?;
            correlate_reply(&m, &c, &local, &key, at)?;
            if params["sig"].as_str() != Some(m.sig.as_str())
                || !c.route(&m, true)
                || status(&local, id)? != "pending"
            {
                return Err("Message is no longer pending".into());
            }
            // A review records the exact authenticated envelope locally; it
            // does not invoke an agent or claim that an agent consumed it.
            // A shared exclusive local claim binds both outcomes, including
            // across independently launched instances. A partial decision is
            // uncertain; another call must not try the opposite result.
            mark(&local, id, "decision")?;
            local_write(
                &file(
                    &local,
                    id,
                    if method == "review" {
                        "reviewed"
                    } else {
                        "rejected"
                    },
                )?,
                &encode(&m)?,
            )?;
            let result = if method == "review" {
                "accepted"
            } else {
                "rejected"
            };
            let receipt = ReviewReceipt::create(&m, result, &key, at)?;
            let raw = serde_json::to_vec(&receipt).map_err(|_| "Invalid review receipt")?;
            // Do not retry a potentially published receipt. Local reviewed state
            // remains recorded and visible even when peer acknowledgement fails.
            let sent = remote()?.publish(transport::RECEIPTS, id, &raw).is_ok();
            Ok(json!({"status":result,"peer_receipt":if sent{"queued"}else{"unknown"}}))
        }
        _ => Err("Unknown peer mailbox operation".into()),
    }
}

#[tauri::command]
pub(crate) async fn native_peer_review(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    method: String,
    params: Value,
) -> Result<Value> {
    if window.label() != "main" {
        return Err("Peer messages may only be reviewed in Settings".into());
    }
    if app.state::<crate::AppState>().demo {
        return Ok(json!({"enabled":false,"demo":true}));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = LOCK.lock().map_err(|_| "Peer mailbox lock unavailable")?;
        let root = agent_hud_runtime::local_tools_directory()?;
        if method == "prepare_native_delivery" {
            return native_delivery::preview(&root, &params).and_then(|p| {
                serde_json::to_value(p).map_err(|_| "Invalid native delivery preview".into())
            });
        }
        if method == "confirm_native_delivery" {
            return native_delivery::confirm_and_submit(&app, &root, &params);
        }
        if method == "recover_native_receipt" {
            return native_delivery::recover(&app, &root, &params);
        }
        if matches!(method.as_str(), "publish" | "review" | "reject") {
            let preview = process(
                &root,
                "approval_preview",
                &json!({"operation":method,"id":params["id"],"sig":params["sig"]}),
            )?;
            let envelope: Envelope = serde_json::from_value(preview["envelope"].clone())
                .map_err(|_| "Invalid approval preview")?;
            if !approval::confirm(
                &app,
                &method,
                &envelope,
                if method == "publish" {
                    agent_drafts::origin(&ledger_path(&root), &envelope)?
                } else {
                    None
                },
            )? {
                return Err("Peer review cancelled".into());
            }
        }
        process(&root, &method, &params)
    })
    .await
    .map_err(|_| "Peer review worker failed".to_string())?
}

#[cfg(test)]
mod tests;
