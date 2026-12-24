use super::*;
fn configure(root: &Path, shared: &Path, local: &str, peer: &str) {
    fs::create_dir(root).unwrap();
    agent_hud_platform::delivery::private_dir(&private_root(root)).unwrap();
    local_write(
        &config_path(root),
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
    assert!(process(&b, "review", &json!({"id":id,"sig":sig})).is_err());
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
    assert!(!ledger_path(&root).exists());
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

#[test]
fn correlation_and_exclusive_review_decision() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("share");
    fs::create_dir(&shared).unwrap();
    fs::create_dir(shared.join("messages")).unwrap();
    fs::create_dir(shared.join("review-receipts")).unwrap();
    let root = tmp.path().join("root");
    configure(&root, &shared, "local", "peer");
    let k = protocol::key(&"ab".repeat(32)).unwrap();
    let forged = Envelope::draft(
        "peer".into(),
        "review".into(),
        "local".into(),
        "review".into(),
        "orphan reply".into(),
        Some(uuid::Uuid::new_v4().to_string()),
        now(),
        &k,
    )
    .unwrap();
    fs::write(
        shared
            .join("messages")
            .join(format!("{}.json", forged.msg_id)),
        encode(&forged).unwrap(),
    )
    .unwrap();
    assert!(process(&root, "state", &json!({})).unwrap()["rows"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(process(
        &root,
        "review",
        &json!({"id":forged.msg_id,"sig":forged.sig})
    )
    .is_err());
    let wrong = Envelope::draft(
        "peer".into(),
        "review".into(),
        "local".into(),
        "other".into(),
        "wrong alias".into(),
        None,
        now(),
        &k,
    )
    .unwrap();
    fs::write(
        shared
            .join("messages")
            .join(format!("{}.json", wrong.msg_id)),
        encode(&wrong).unwrap(),
    )
    .unwrap();
    assert!(process(&root, "review", &json!({"id":wrong.msg_id,"sig":wrong.sig})).is_err());
    let m = Envelope::draft(
        "peer".into(),
        "review".into(),
        "local".into(),
        "review".into(),
        "valid message".into(),
        None,
        now(),
        &k,
    )
    .unwrap();
    fs::write(
        shared.join("messages").join(format!("{}.json", m.msg_id)),
        encode(&m).unwrap(),
    )
    .unwrap();
    let local = ledger_path(&root);
    mark(&local, &m.msg_id, "decision").unwrap();
    assert!(process(&root, "review", &json!({"id":m.msg_id,"sig":m.sig})).is_err());
    assert!(process(&root, "reject", &json!({"id":m.msg_id,"sig":m.sig})).is_err());
    assert_eq!(status(&local, &m.msg_id).unwrap(), "unknown");
    let old = Envelope::draft(
        "peer".into(),
        "review".into(),
        "local".into(),
        "review".into(),
        "expired".into(),
        None,
        now() - 700_000,
        &k,
    )
    .unwrap();
    fs::write(
        shared.join("messages").join(format!("{}.json", old.msg_id)),
        encode(&old).unwrap(),
    )
    .unwrap();
    let rows = process(&root, "state", &json!({})).unwrap()["rows"]
        .as_array()
        .unwrap()
        .clone();
    assert!(rows
        .iter()
        .any(|r| r["envelope"]["msg_id"] == old.msg_id && r["status"] == "expired"));
    assert!(process(&root, "review", &json!({"id":old.msg_id,"sig":old.sig})).is_err());
}

#[test]
fn native_preview_requires_accepted_exact_row_and_bound_target() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("share");
    fs::create_dir(&shared).unwrap();
    fs::create_dir(shared.join("messages")).unwrap();
    fs::create_dir(shared.join("review-receipts")).unwrap();
    let root = tmp.path().join("root");
    configure(&root, &shared, "local", "peer");
    let mut config: Value = serde_json::from_slice(&fs::read(config_path(&root)).unwrap()).unwrap();
    config["approved_target"] = json!({"client":"codex","session_id":"aaaaaaaa-0000-4000-8000-000000000001","thread_id":"aaaaaaaa-0000-4000-8000-000000000002"});
    fs::write(config_path(&root), serde_json::to_vec(&config).unwrap()).unwrap();
    let k = protocol::key(&"ab".repeat(32)).unwrap();
    let m = Envelope::draft(
        "peer".into(),
        "review".into(),
        "local".into(),
        "review".into(),
        "exact reviewed fixture".into(),
        None,
        now(),
        &k,
    )
    .unwrap();
    fs::write(
        shared.join("messages").join(format!("{}.json", m.msg_id)),
        encode(&m).unwrap(),
    )
    .unwrap();
    let params = json!({"id":m.msg_id,"sig":m.sig});
    assert!(native_delivery::preview(&root, &params).is_err());
    process(&root, "review", &params).unwrap();
    let p = native_delivery::preview(&root, &params).unwrap();
    assert!(p
        .exact_text
        .contains("Human-reviewed peer message from peer/review"));
    assert!(p.exact_text.contains(&m.msg_id));
    assert!(p.exact_text.ends_with("exact reviewed fixture"));
    assert_eq!(p.target.thread_id, "aaaaaaaa-0000-4000-8000-000000000002");
    assert!(native_delivery::preview(&root, &json!({"id":m.msg_id,"sig":"wrong"})).is_err());
    config["approved_target"]["thread_id"] = json!("aaaaaaaa-0000-4000-8000-000000000003");
    fs::write(config_path(&root), serde_json::to_vec(&config).unwrap()).unwrap();
    assert_ne!(native_delivery::preview(&root, &params).unwrap(), p);
    mark(&ledger_path(&root), &m.msg_id, "native-attempt").unwrap();
    assert!(native_delivery::preview(&root, &params).is_err());
}

/// Explicit, disposable integration test for the two owner-controlled test
/// computers. Never runs in the ordinary suite and never invokes an Agent.
#[test]
#[ignore = "requires an explicitly selected synthetic peer fixture root and message ID"]
fn review_explicit_synthetic_transport_fixture() {
    let root = PathBuf::from(std::env::var_os("AGENTHUD_PEER_FIXTURE_ROOT").expect("fixture root"));
    let id = std::env::var("AGENTHUD_PEER_FIXTURE_ID").expect("fixture id");
    assert!(root.is_absolute() && protocol::id(&id));
    let cfg = config_at(&config_path(&root)).unwrap().unwrap();
    assert_eq!(cfg.local_host, "fixture-windows");
    assert_eq!(cfg.peer_host, "fixture-mac");
    assert_eq!(cfg.local_alias, "review");
    assert_eq!(cfg.peer_alias, "review");
    assert_eq!(cfg.key_hex, "ab".repeat(32));
    assert!(cfg.approved_target.is_none());
    let state = process(&root, "state", &json!({})).unwrap();
    let row = state["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["envelope"]["msg_id"] == id)
        .expect("signed fixture received");
    assert_eq!(row["direction"], "inbound");
    assert_eq!(row["status"], "pending");
    assert_eq!(
        row["envelope"]["text"],
        "HUD-REVIEWED-MAILBOX-SFTP-FIXTURE-20261224"
    );
    let sig = row["envelope"]["sig"].as_str().unwrap();
    let result = process(&root, "review", &json!({"id":id,"sig":sig})).unwrap();
    assert_eq!(result["status"], "accepted");
    assert_eq!(result["peer_receipt"], "queued");
    assert!(process(&root, "review", &json!({"id":id,"sig":sig})).is_err());
}
