//! Local UI-only peer delivery boundary. The host must bind an immutable
//! pending message and exact local selected target to an explicit approval.
//! This module never exposes a network/MCP endpoint, starts a session, wakes
//! another app, takes a session over or runs a CLI resume.
use super::journal::{digest, read_attempt, write_attempt, Attempt};
use super::*;

/// Constructed in the local host after reviewing this exact message and
/// target. Deliberately not Deserialize; not a wire/request DTO.
#[derive(Clone, Debug)]
pub struct ReviewedPeerDelivery {
    pub message_id: String,
    pub session_id: String,
    pub thread_id: String,
    pub text: String,
}

fn canonical_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.to_string() == id)
}

impl LocalClients {
    /// Recovery/readback only; this never submits or consumes a message.
    pub fn reviewed_peer_receipt(&self, message_id: &str) -> Result<Option<Receipt>> {
        if !canonical_uuid(message_id) {
            return Err(Failure::InvalidInput(
                "Invalid reviewed peer message id".into(),
            ));
        }
        let journal = self.attempt_path(
            Provider::Codex,
            "peer-reviewed",
            &format!("peer-reviewed-{message_id}"),
        );
        read_attempt(&journal).map(|attempt| attempt.map(|attempt| attempt.receipt))
    }

    /// Submit a reviewed message once. Queued means native enqueue acceptance,
    /// not consumption or a reply. Missing/unverified owner fails before the
    /// attempt is journaled; after the attempt starts any ambiguous outcome is
    /// durable and must not be retried.
    pub fn submit_reviewed_peer(&self, approved: ReviewedPeerDelivery) -> Result<Receipt> {
        if !canonical_uuid(&approved.message_id)
            || !canonical_uuid(&approved.thread_id)
            || !canonical_uuid(&approved.session_id)
            || approved.text.trim().is_empty()
            || approved.text.len() > 8192
        {
            return Err(Failure::InvalidInput(
                "Invalid reviewed peer message or local target".into(),
            ));
        }
        let fingerprint = digest(
            &serde_json::to_vec(&(
                &approved.message_id,
                &approved.session_id,
                &approved.thread_id,
                &approved.text,
            ))
            .map_err(|error| Failure::Protocol(error.to_string()))?,
        );
        let request_id = format!("peer-reviewed-{}", approved.message_id);
        // One peer message has one durable identity even if a caller tries to
        // select a different target later. Distinct prefix avoids normal sends.
        let journal = self.attempt_path(Provider::Codex, "peer-reviewed", &request_id);
        let gate = self.gate(Provider::Codex, &approved.session_id);
        let _guard = gate
            .lock()
            .map_err(|_| Failure::Unavailable("session gate".into()))?;
        if let Some(existing) = read_attempt(&journal)? {
            if existing.fingerprint != fingerprint {
                return Err(Failure::IdentityConflict);
            }
            return Ok(existing.receipt);
        }
        check_open(
            self.access,
            Provider::Codex,
            Use::Messages,
            Asked {
                by: By::Here,
                agent: Some("codex"),
            },
        )?;
        let targets = self
            .targets
            .lock()
            .map_err(|_| Failure::Unavailable("session targets".into()))?;
        let matches = targets
            .iter()
            .filter(|target| {
                target.provider == Provider::Codex
                    && target.session_id == approved.session_id
                    && target.thread_id.as_deref() == Some(approved.thread_id.as_str())
                    && target.parent_id.is_none()
            })
            .count();
        if matches != 1 || self.taken_over(Provider::Codex, &approved.session_id) {
            return Err(Failure::Unavailable(
                "Reviewed target is missing, ambiguous, or not a native desktop session".into(),
            ));
        }
        // Share this gate with normal sends. Release the target projection
        // before asking the native owner; it must independently prove itself.
        drop(targets);
        self.codex
            .reviewed_queue_ready(&self.paths.codex_data, &approved.thread_id)?;
        let mut receipt = Receipt {
            provider: Provider::Codex,
            session_id: approved.session_id.clone(),
            thread_id: Some(approved.thread_id.clone()),
            request_id,
            client_request_id: format!("agent-hud-peer:{}", approved.message_id),
            turn_id: None,
            channel: None,
            owner_client_id: None,
            state: DeliveryState::Uncertain,
            at_ms: millis(SystemTime::now()),
            reason: Some("Reviewed peer attempt recorded; acceptance not confirmed".into()),
        };
        let mut attempt = Attempt {
            trace: None,
            fingerprint,
            receipt: receipt.clone(),
            settled: true,
        };
        // Exclusive create is the cross-process claim: no second target can
        // race it and enqueue the same peer message.
        write_attempt(&journal, &attempt, true)?;
        match self.codex.deliver_reviewed_queue(
            &self.paths.codex_data,
            &approved.thread_id,
            &approved.text,
            &receipt.client_request_id,
            self.timeout,
        ) {
            Ok(()) => {
                receipt.state = DeliveryState::Queued;
                receipt.channel = Some(agent_hud_agents::brand::Means::Queue);
                receipt.reason = None;
            }
            Err(_) => {
                // Never claim that an attempted mutation was not sent. The
                // final response may have been lost. No automatic retry.
                receipt.reason =
                    Some("Reviewed peer queue acceptance unknown; do not retry".into());
            }
        }
        attempt.receipt = receipt.clone();
        if write_attempt(&journal, &attempt, false).is_err() {
            receipt.state = DeliveryState::Uncertain;
            receipt.reason = Some("Reviewed peer receipt could not be saved; do not retry".into());
            receipt.channel = None;
        }
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::Path,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    const SESSION: &str = "00000000-0000-4000-8000-000000000001";
    const THREAD: &str = "00000000-0000-4000-8000-000000000002";
    const MESSAGE: &str = "00000000-0000-4000-8000-000000000003";
    const OTHER: &str = "00000000-0000-4000-8000-000000000004";
    #[derive(Default)]
    struct Stub {
        ready: AtomicBool,
        ambiguous: AtomicBool,
        sends: AtomicUsize,
    }
    impl CodexTransport for Stub {
        fn deliver(
            &self,
            _: &Path,
            _: &SessionTarget,
            _: &SendRequest,
            _: Duration,
        ) -> Result<Receipt> {
            panic!("ordinary delivery must never be reached by reviewed peers")
        }
        fn reviewed_queue_ready(&self, _: &Path, _: &str) -> Result<()> {
            if self.ready.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(Failure::Unavailable("fixture native owner not open".into()))
            }
        }
        fn deliver_reviewed_queue(
            &self,
            _: &Path,
            thread: &str,
            text: &str,
            id: &str,
            _: Duration,
        ) -> Result<()> {
            assert_eq!(thread, THREAD);
            assert_eq!(text, "fixture reviewed text");
            assert_eq!(id, format!("agent-hud-peer:{MESSAGE}"));
            self.sends.fetch_add(1, Ordering::SeqCst);
            if self.ambiguous.load(Ordering::SeqCst) {
                Err(Failure::TimedOut)
            } else {
                Ok(())
            }
        }
    }
    fn target(session: &str, thread: &str) -> SessionTarget {
        SessionTarget {
            provider: Provider::Codex,
            session_id: session.into(),
            thread_id: Some(thread.into()),
            parent_id: None,
        }
    }
    fn request() -> ReviewedPeerDelivery {
        ReviewedPeerDelivery {
            message_id: MESSAGE.into(),
            session_id: SESSION.into(),
            thread_id: THREAD.into(),
            text: "fixture reviewed text".into(),
        }
    }
    fn service(folder: &Path, targets: Vec<SessionTarget>, stub: Arc<Stub>) -> LocalClients {
        LocalClients::with_transport(
            LocalClientPaths {
                claude_channel: folder.join("claude"),
                codex_data: folder.join("codex"),
                receipts: folder.join("receipts"),
            },
            targets,
            stub,
            Duration::from_secs(2),
        )
        .unwrap()
    }

    #[test]
    fn reviewed_peer_queues_once_across_restart_and_conflicting_target() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Arc::new(Stub::default());
        stub.ready.store(true, Ordering::SeqCst);
        let targets = vec![target(SESSION, THREAD), target(OTHER, OTHER)];
        let client = service(dir.path(), targets.clone(), stub.clone());
        let a = client.submit_reviewed_peer(request()).unwrap();
        assert_eq!(a.state, DeliveryState::Queued);
        assert_eq!(a.channel, Some(agent_hud_agents::brand::Means::Queue));
        assert_eq!(stub.sends.load(Ordering::SeqCst), 1);
        drop(client);
        let client = service(dir.path(), targets, stub.clone());
        assert_eq!(
            client
                .reviewed_peer_receipt(MESSAGE)
                .unwrap()
                .unwrap()
                .state,
            DeliveryState::Queued
        );
        assert!(client.reviewed_peer_receipt(OTHER).unwrap().is_none());
        assert_eq!(
            client.submit_reviewed_peer(request()).unwrap().state,
            DeliveryState::Queued
        );
        assert!(matches!(
            client.submit_reviewed_peer(ReviewedPeerDelivery {
                session_id: OTHER.into(),
                thread_id: OTHER.into(),
                ..request()
            }),
            Err(Failure::IdentityConflict)
        ));
        assert!(matches!(
            client.submit_reviewed_peer(ReviewedPeerDelivery {
                text: "changed".into(),
                ..request()
            }),
            Err(Failure::IdentityConflict)
        ));
        assert_eq!(stub.sends.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn offline_child_wrong_thread_and_oversize_fail_before_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Arc::new(Stub::default());
        let client = service(dir.path(), vec![target(SESSION, THREAD)], stub.clone());
        assert!(client.submit_reviewed_peer(request()).is_err());
        stub.ready.store(true, Ordering::SeqCst);
        assert!(client
            .submit_reviewed_peer(ReviewedPeerDelivery {
                thread_id: OTHER.into(),
                ..request()
            })
            .is_err());
        assert!(client
            .submit_reviewed_peer(ReviewedPeerDelivery {
                text: "x".repeat(8193),
                ..request()
            })
            .is_err());
        client.update_targets(vec![SessionTarget {
            parent_id: Some(OTHER.into()),
            ..target(SESSION, THREAD)
        }]);
        assert!(client.submit_reviewed_peer(request()).is_err());
        assert_eq!(stub.sends.load(Ordering::SeqCst), 0);
        client.update_targets(vec![target(SESSION, THREAD)]);
        assert_eq!(
            client.submit_reviewed_peer(request()).unwrap().state,
            DeliveryState::Queued
        );
        assert_eq!(stub.sends.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn ambiguous_outcome_is_durable_and_never_retried() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Arc::new(Stub::default());
        stub.ready.store(true, Ordering::SeqCst);
        stub.ambiguous.store(true, Ordering::SeqCst);
        let client = service(dir.path(), vec![target(SESSION, THREAD)], stub.clone());
        assert_eq!(
            client.submit_reviewed_peer(request()).unwrap().state,
            DeliveryState::Uncertain
        );
        drop(client);
        stub.ambiguous.store(false, Ordering::SeqCst);
        let client = service(dir.path(), vec![target(SESSION, THREAD)], stub.clone());
        assert_eq!(
            client.submit_reviewed_peer(request()).unwrap().state,
            DeliveryState::Uncertain
        );
        assert_eq!(stub.sends.load(Ordering::SeqCst), 1);
    }
    /// Explicit, read-only local QA. This never calls queue/add, starts or
    /// resumes a session. The operator supplies the precise disposable ID.
    #[test]
    #[ignore = "read-only native desktop owner probe; requires explicit test thread"]
    fn native_owner_probe_only() {
        let thread =
            std::env::var("AGENTHUD_REVIEWED_PROBE_THREAD").expect("explicit disposable thread");
        assert!(canonical_uuid(&thread));
        let home = crate::os::home_dir().expect("local user home");
        let cfg = StartConfig::find(&home);
        let transport = NativeCodexTransport {
            queue: cfg.codex_queue(),
            requests: None,
        };
        transport
            .reviewed_queue_ready(&cfg.codex_data, &thread)
            .expect("exact local native owner");
    }
}
