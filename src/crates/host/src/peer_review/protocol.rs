//! Authenticated human-reviewed mailbox envelopes. No agent execution.
use ring::hmac;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(super) const MAX_ENVELOPE: usize = 24 * 1024;
const MAX_TEXT: usize = 8192;
const TTL: i64 = 600_000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Envelope {
    pub version: u8,
    pub msg_id: String,
    pub reply_to: Option<String>,
    pub from_host: String,
    pub from_alias: String,
    pub to_host: String,
    pub to_alias: String,
    pub kind: String,
    pub text: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub sig: String,
}

pub(super) fn alias(value: &str) -> bool {
    let b = value.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|v| v.is_ascii_alphanumeric() || *v == b'_' || *v == b'-')
}

pub(super) fn id(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|u| u.to_string() == value)
}

pub(super) fn key(value: &str) -> Result<hmac::Key, String> {
    let raw = unhex(value).ok_or("Invalid private mailbox key")?;
    if raw.len() != 32 {
        return Err("Invalid private mailbox key".into());
    }
    Ok(hmac::Key::new(hmac::HMAC_SHA256, &raw))
}

pub(super) fn unhex(value: &str) -> Option<Vec<u8>> {
    if !value.is_ascii() || value.len() % 2 != 0 {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).ok())
        .collect()
}

fn canonical(envelope: &impl Serialize) -> Result<Vec<u8>, String> {
    let value = serde_json::to_value(envelope).map_err(|_| "Invalid envelope")?;
    let map = value.as_object().ok_or("Invalid envelope")?;
    let sorted: BTreeMap<_, _> = map.iter().filter(|(k, _)| k.as_str() != "sig").collect();
    serde_json::to_vec(&sorted).map_err(|_| "Invalid envelope".into())
}

impl Envelope {
    pub fn draft(
        from_host: String,
        from_alias: String,
        to_host: String,
        to_alias: String,
        text: String,
        reply_to: Option<String>,
        now: i64,
        key: &hmac::Key,
    ) -> Result<Self, String> {
        let mut m = Self {
            version: 1,
            msg_id: uuid::Uuid::new_v4().to_string(),
            kind: if reply_to.is_some() {
                "reply"
            } else {
                "request"
            }
            .into(),
            reply_to,
            from_host,
            from_alias,
            to_host,
            to_alias,
            text,
            created_at_ms: now,
            expires_at_ms: now + TTL,
            sig: String::new(),
        };
        m.sig = hmac::sign(key, &canonical(&m)?)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        m.verify(key, now)?;
        Ok(m)
    }

    pub fn verify(&self, key: &hmac::Key, now: i64) -> Result<(), String> {
        if self.version != 1
            || !id(&self.msg_id)
            || self
                .reply_to
                .as_ref()
                .is_some_and(|p| !id(p) || p == &self.msg_id)
            || !matches!(
                (self.kind.as_str(), self.reply_to.is_some()),
                ("request", false) | ("reply", true)
            )
            || ![
                &self.from_host,
                &self.from_alias,
                &self.to_host,
                &self.to_alias,
            ]
            .iter()
            .all(|v| alias(v))
            || self.text.trim().is_empty()
            || self.text.len() > MAX_TEXT
            || self.created_at_ms > now.saturating_add(30_000)
            || self.expires_at_ms <= now
            || !self
                .expires_at_ms
                .checked_sub(self.created_at_ms)
                .is_some_and(|x| x > 0 && x <= TTL)
        {
            return Err("Invalid or expired peer envelope".into());
        }
        let sig = unhex(&self.sig).ok_or("Invalid peer signature")?;
        if sig.len() != 32 || self.sig.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err("Invalid peer signature".into());
        }
        hmac::verify(key, &canonical(self)?, &sig).map_err(|_| "Invalid peer signature".into())
    }
}

/// Review-only receipt. A peer may acknowledge review/rejection, never claim
/// native consumption or automatic execution through this protocol.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewReceipt {
    pub version: u8,
    pub msg_id: String,
    pub envelope_sig: String,
    pub status: String,
    pub reviewer_host: String,
    pub reviewer_alias: String,
    pub updated_at_ms: i64,
    pub sig: String,
}
impl ReviewReceipt {
    pub fn create(m: &Envelope, status: &str, key: &hmac::Key, at: i64) -> Result<Self, String> {
        let mut r = Self {
            version: 1,
            msg_id: m.msg_id.clone(),
            envelope_sig: m.sig.clone(),
            status: status.into(),
            reviewer_host: m.to_host.clone(),
            reviewer_alias: m.to_alias.clone(),
            updated_at_ms: at,
            sig: String::new(),
        };
        r.sig = hmac::sign(key, &canonical(&r)?)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        r.verify(m, key, at)?;
        Ok(r)
    }
    pub fn verify(&self, m: &Envelope, key: &hmac::Key, at: i64) -> Result<(), String> {
        if self.version != 1
            || self.msg_id != m.msg_id
            || self.envelope_sig != m.sig
            || self.reviewer_host != m.to_host
            || self.reviewer_alias != m.to_alias
            || !matches!(self.status.as_str(), "accepted" | "rejected")
            || self.updated_at_ms < m.created_at_ms
            || self.updated_at_ms > at.saturating_add(30_000)
        {
            return Err("Invalid peer review receipt".into());
        }
        let sig = unhex(&self.sig).ok_or("Invalid review receipt signature")?;
        if sig.len() != 32 || self.sig.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err("Invalid review receipt signature".into());
        }
        hmac::verify(key, &canonical(self)?, &sig)
            .map_err(|_| "Invalid review receipt signature".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_matches_python_utf8_fixture() {
        let k = key(&"ab".repeat(32)).unwrap();
        let e:Envelope=serde_json::from_value(serde_json::json!({"version":1,"msg_id":"aaaaaaaa-0000-4000-8000-000000000001","reply_to":null,"from_host":"mac","from_alias":"review","to_host":"win","to_alias":"review","kind":"request","text":"中文🌱\r\n\"quote\" \\ path","created_at_ms":1000,"expires_at_ms":601000,"sig":"cb01013d233a4c79c782cc7e4b0ab3656b3bc77c83b30e0104a588b344557ccc"})).unwrap();
        assert!(e.verify(&k, 1000).is_ok());
    }
    #[test]
    fn rejects_mutation_expiry_and_duplicate_fields() {
        let k = key(&"ab".repeat(32)).unwrap();
        let mut e = Envelope::draft(
            "mac".into(),
            "review".into(),
            "win".into(),
            "review".into(),
            "test".into(),
            None,
            1000,
            &k,
        )
        .unwrap();
        assert!(e.verify(&k, 1000).is_ok());
        assert!(e.verify(&k, 601_000).is_err());
        e.text = "changed".into();
        assert!(e.verify(&k, 1000).is_err());
        let mut json = serde_json::to_string(&e).unwrap();
        json.insert_str(1, "\"version\":1,");
        assert!(serde_json::from_str::<Envelope>(&json).is_err());
    }
}
