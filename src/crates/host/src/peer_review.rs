//! Opt-in human-reviewed file mailbox. It only stages and reviews text. No
//! watchers, runtime delivery, network listeners or agent-callable endpoints.
mod protocol;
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    enabled: bool,
    shared_dir: PathBuf,
    local_host: String,
    local_alias: String,
    peer_host: String,
    peer_alias: String,
    key_hex: String,
}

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
fn envelope(path: &Path, key: &hmac::Key, at: i64) -> Result<Envelope> {
    let m: Envelope =
        serde_json::from_slice(&read(path, MAX_ENVELOPE)?).map_err(|_| "Invalid peer envelope")?;
    m.verify(key, at)?;
    if path.file_stem().and_then(|s| s.to_str()) != Some(m.msg_id.as_str()) {
        return Err("Peer ID mismatch".into());
    }
    Ok(m)
}
impl Config {
    fn route(&self, m: &Envelope, incoming: bool) -> bool {
        let local = (&self.local_host, &self.local_alias);
        let peer = (&self.peer_host, &self.peer_alias);
        let (from, to) = if incoming {
            (peer, local)
        } else {
            (local, peer)
        };
        (&m.from_host, &m.from_alias) == from && (&m.to_host, &m.to_alias) == to
    }
}
fn config_at(path: &Path) -> Result<Option<Config>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(e)),
        Ok(m) => {
            if !m.is_file() || m.file_type().is_symlink() {
                return Err("Invalid private peer configuration".into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if m.permissions().mode() & 0o077 != 0 {
                    return Err("Peer configuration must be owner-only".into());
                }
            }
        }
    }
    let c: Config = serde_json::from_slice(&read(path, 16 * 1024)?)
        .map_err(|_| "Invalid private peer configuration")?;
    if !c.enabled {
        return Ok(None);
    }
    if ![&c.local_host, &c.local_alias, &c.peer_host, &c.peer_alias]
        .iter()
        .all(|s| protocol::alias(s))
        || c.local_host == c.peer_host
    {
        return Err("Invalid peer endpoints".into());
    }
    Ok(Some(c))
}
fn init_private(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(path).map_err(io_err)?;
    }
    directory(path)
}
fn status(local: &Path, id: &str) -> Result<&'static str> {
    for (suffix, status) in [
        ("queued", "queued"),
        ("reviewed", "accepted"),
        ("rejected", "rejected"),
        ("attempt", "unknown"),
    ] {
        let path = file(local, id, suffix)?;
        if path.exists() {
            return Ok(status);
        }
    }
    Ok("pending")
}
fn encode(m: &Envelope) -> Result<Vec<u8>> {
    serde_json::to_vec(m).map_err(|_| "Invalid peer envelope".into())
}
fn mark(local: &Path, id: &str, suffix: &str) -> Result<()> {
    local_write(&file(local, id, suffix)?, b"")
}

fn process(root: &Path, method: &str, params: &Value) -> Result<Value> {
    let config_path = root.join("peer-review.json");
    let Some(c) = config_at(&config_path)? else {
        return if method == "state" {
            Ok(json!({"enabled":false,"config_path":config_path}))
        } else {
            Err("Peer mailbox is disabled".into())
        };
    };
    let key = protocol::key(&c.key_hex)?;
    let local = init_private(&root.join("peer-review-ledger"))?;
    let shared = directory(&c.shared_dir).map_err(|_| "Dedicated peer mailbox is unavailable. Mount the configured private share before refreshing; no message was sent.")?;
    // Require a dedicated existing messages subfolder. Never enumerate the
    // rest of a user's share, and never create a missing remote directory.
    let remote = directory(&shared.join("messages"))?;
    let receipts = directory(&shared.join("review-receipts"))?;
    if remote.parent() != Some(shared.as_path())
        || receipts.parent() != Some(shared.as_path())
        || local.starts_with(&shared)
        || shared.starts_with(&local)
    {
        return Err("Mailbox and private ledger must be separate".into());
    }
    let at = now();
    let mid = || {
        params["id"]
            .as_str()
            .ok_or("Message ID required".to_string())
    };
    match method {
        "state" => {
            let mut rows = Vec::new();
            for (folder, incoming) in [(&remote, true), (&local, false)] {
                for ent in fs::read_dir(folder).map_err(io_err)?.take(1024) {
                    let ent = ent.map_err(io_err)?;
                    let path = ent.path();
                    if path.extension().and_then(|s| s.to_str()) != Some("json") {
                        continue;
                    }
                    let Ok(m) = envelope(&path, &key, at) else {
                        continue;
                    };
                    if !c.route(&m, incoming) {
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
                        if let Ok(raw) = read(&file(&receipts, &m.msg_id, "json")?, MAX_ENVELOPE) {
                            if let Ok(r) = serde_json::from_slice::<ReviewReceipt>(&raw) {
                                if r.verify(&m, &key, at).is_ok() {
                                    s = if r.status == "accepted" {
                                        "accepted"
                                    } else {
                                        "rejected"
                                    };
                                }
                            }
                        }
                    }
                    rows.push(json!({"direction":if incoming{"inbound"}else{"outbound"},"status":s,"envelope":m}));
                }
            }
            Ok(
                json!({"enabled":true,"local_host":c.local_host,"local_alias":c.local_alias,"peer_host":c.peer_host,"peer_alias":c.peer_alias,"rows":rows}),
            )
        }
        "stage" => {
            let text = params["text"]
                .as_str()
                .ok_or("Message text required")?
                .to_owned();
            let reply_to = params["reply_to"].as_str().map(str::to_owned);
            if let Some(parent) = &reply_to {
                let old = envelope(&file(&remote, parent, "json")?, &key, at)?;
                if !c.route(&old, true)
                    || status(&local, parent)? != "accepted"
                    || read(&file(&local, parent, "reviewed")?, MAX_ENVELOPE)? != encode(&old)?
                {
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
            Ok(json!({"id":m.msg_id,"status":"pending"}))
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
            if publish(&remote, id, &encode(&m)?).is_err() {
                return Ok(json!({"status":"unknown"}));
            }
            mark(&local, id, "queued")?;
            Ok(json!({"status":"queued"}))
        }
        "review" | "reject" => {
            let id = mid()?;
            let m = envelope(&file(&remote, id, "json")?, &key, at)?;
            if params["sig"].as_str() != Some(m.sig.as_str())
                || !c.route(&m, true)
                || status(&local, id)? != "pending"
            {
                return Err("Message is no longer pending".into());
            }
            // A review records the exact authenticated envelope locally; it
            // does not invoke an agent or claim that an agent consumed it.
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
            let sent = publish(&receipts, id, &raw).is_ok();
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
        process(
            &agent_hud_runtime::local_tools_directory()?,
            &method,
            &params,
        )
    })
    .await
    .map_err(|_| "Peer review worker failed".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn configure(root: &Path, shared: &Path, local: &str, peer: &str) {
        fs::create_dir(root).unwrap();
        local_write(
            &root.join("peer-review.json"),
            &serde_json::to_vec(&json!({
              "enabled":true,"shared_dir":shared,"local_host":local,"local_alias":"review",
              "peer_host":peer,"peer_alias":"review","key_hex":"ab".repeat(32)
            }))
            .unwrap(),
        )
        .unwrap();
    }
    #[test]
    fn human_review_roundtrip_duplicate_and_tamper() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("share");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(shared.join("messages")).unwrap();
        fs::create_dir(shared.join("review-receipts")).unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        configure(&a, &shared, "a", "b");
        configure(&b, &shared, "b", "a");
        let draft = process(&a, "stage", &json!({"text":"human-reviewed hello"})).unwrap();
        let id = draft["id"].as_str().unwrap();
        assert_eq!(
            process(&b, "state", &json!({})).unwrap()["rows"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let preview = process(&a, "state", &json!({})).unwrap();
        let sig = preview["rows"][0]["envelope"]["sig"].as_str().unwrap();
        assert!(process(&a, "publish", &json!({"id":id,"sig":"wrong"})).is_err());
        assert_eq!(
            process(&a, "publish", &json!({"id":id,"sig":sig})).unwrap()["status"],
            "queued"
        );
        assert!(process(&a, "publish", &json!({"id":id,"sig":sig})).is_err());
        let pending = process(&b, "state", &json!({})).unwrap();
        assert_eq!(pending["rows"][0]["status"], "pending");
        assert!(process(&b, "review", &json!({"id":id,"sig":"wrong"})).is_err());
        assert_eq!(
            process(&b, "review", &json!({"id":id,"sig":sig})).unwrap()["status"],
            "accepted"
        );
        assert!(process(&b, "review", &json!({"id":id,"sig":sig})).is_err());
        assert_eq!(
            process(&a, "state", &json!({})).unwrap()["rows"][0]["status"],
            "accepted"
        );
        let reply = process(&b, "stage", &json!({"text":"reply","reply_to":id})).unwrap();
        assert_ne!(reply["id"], id);
        let file = shared.join("messages").join(format!("{id}.json"));
        let mut changed: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        changed["text"] = json!("tamper");
        fs::write(file, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(process(&b, "stage", &json!({"text":"bad","reply_to":id})).is_err());
    }
    #[test]
    fn disabled_no_ledger_and_existing_destination_unknown() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        assert_eq!(
            process(&root, "state", &json!({})).unwrap()["enabled"],
            false
        );
        assert!(!root.join("peer-review-ledger").exists());
        let shared = tmp.path().join("share");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(shared.join("messages")).unwrap();
        fs::create_dir(shared.join("review-receipts")).unwrap();
        let a = tmp.path().join("a");
        configure(&a, &shared, "a", "b");
        let stage = process(&a, "stage", &json!({"text":"one shot"})).unwrap();
        let id = stage["id"].as_str().unwrap();
        let state = process(&a, "state", &json!({})).unwrap();
        let sig = state["rows"][0]["envelope"]["sig"].as_str().unwrap();
        fs::write(
            shared.join("messages").join(format!("{id}.json")),
            b"existing",
        )
        .unwrap();
        assert_eq!(
            process(&a, "publish", &json!({"id":id,"sig":sig})).unwrap()["status"],
            "unknown"
        );
        assert!(process(&a, "publish", &json!({"id":id,"sig":sig})).is_err());
    }
}
