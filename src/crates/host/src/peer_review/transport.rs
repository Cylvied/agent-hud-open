//! Human-triggered file transport. No listener or agent execution.
use super::*;
use std::collections::BTreeMap;

pub(super) const MESSAGES: &str = "messages";
pub(super) const RECEIPTS: &str = "review-receipts";

pub(super) fn basename_id(name: &str) -> Option<&str> {
    let base = name.strip_suffix(".json")?;
    let mut parts = base.split('.');
    let id = parts.next()?;
    if !protocol::id(id) {
        return None;
    }
    if let Some(nonce) = parts.next() {
        if !protocol::id(nonce) {
            return None;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    Some(id)
}
fn folder(name: &str) -> Result<&str> {
    if matches!(name, MESSAGES | RECEIPTS) {
        Ok(name)
    } else {
        Err("Unknown dedicated mailbox folder".into())
    }
}

pub(super) struct Mounted {
    shared: PathBuf,
}
impl Mounted {
    pub fn new(path: &Path, local: &Path) -> Result<Self> {
        let shared=directory(path).map_err(|_|"Dedicated peer mailbox unavailable. Mount the configured private share before refreshing; no message was sent.")?;
        if local.starts_with(&shared) || shared.starts_with(local) {
            return Err("Mailbox and private ledger must be separate".into());
        }
        let this = Self { shared };
        this.folder(MESSAGES)?;
        this.folder(RECEIPTS)?;
        Ok(this)
    }
    fn folder(&self, name: &str) -> Result<PathBuf> {
        let p = directory(&self.shared.join(folder(name)?))?;
        if p.parent() != Some(self.shared.as_path()) {
            return Err("Invalid mailbox subdirectory".into());
        }
        Ok(p)
    }
    fn list(&self, name: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (n, entry) in fs::read_dir(self.folder(name)?)
            .map_err(io_err)?
            .enumerate()
        {
            if n >= 1024 {
                return Err("Dedicated mailbox contains too many entries".into());
            }
            let entry = entry.map_err(io_err)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if basename_id(&name).is_some() {
                out.push(name);
            }
        }
        Ok(out)
    }
    fn read(&self, folder: &str, name: &str) -> Result<Vec<u8>> {
        if basename_id(name).is_none() {
            return Err("Invalid mailbox filename".into());
        }
        read(&self.folder(folder)?.join(name), MAX_ENVELOPE)
    }
    fn publish(&self, folder: &str, id: &str, bytes: &[u8]) -> Result<()> {
        publish(&self.folder(folder)?, id, bytes)
    }
}

pub(super) enum Remote {
    Mounted(Mounted),
}
impl Remote {
    pub fn from_config(c: &Config, local: &Path) -> Result<Self> {
        Ok(Self::Mounted(Mounted::new(&c.shared_dir, local)?))
    }
    fn list(&self, folder: &str) -> Result<Vec<String>> {
        match self {
            Self::Mounted(m) => m.list(folder),
        }
    }
    fn read(&self, folder: &str, name: &str) -> Result<Vec<u8>> {
        match self {
            Self::Mounted(m) => m.read(folder, name),
        }
    }
    pub fn publish(&self, folder: &str, id: &str, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Mounted(m) => m.publish(folder, id, bytes),
        }
    }
    /// Multiple unique transfer filenames may have the same ID. Only exactly
    /// identical bytes can be deduplicated. Any mismatch/unreadable sibling
    /// marks that ID unknown rather than permitting a partial review.
    pub fn collect(&self, folder: &str) -> Result<BTreeMap<String, Option<Vec<u8>>>> {
        let mut result: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        for name in self.list(folder)? {
            let Some(id) = basename_id(&name) else {
                continue;
            };
            let bytes = self.read(folder, &name).ok();
            result
                .entry(id.to_owned())
                .and_modify(|existing| {
                    if existing.as_ref() != bytes.as_ref() {
                        *existing = None;
                    }
                })
                .or_insert(bytes);
        }
        Ok(result)
    }
    pub fn get(&self, folder: &str, id: &str) -> Result<Vec<u8>> {
        if !protocol::id(id) {
            return Err("Invalid message ID".into());
        }
        let mut first: Option<Vec<u8>> = None;
        for name in self
            .list(folder)?
            .into_iter()
            .filter(|name| basename_id(name) == Some(id))
        {
            let data = self.read(folder, &name)?;
            if first.as_ref().is_some_and(|v| v != &data) {
                return Err("Conflicting mailbox identity".into());
            }
            first = Some(data);
        }
        first.ok_or("Mailbox message unavailable".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_basename_and_conflicting_nonce() {
        let id = "aaaaaaaa-0000-4000-8000-000000000001";
        let nonce = "aaaaaaaa-0000-4000-8000-000000000002";
        assert_eq!(basename_id(&format!("{id}.{nonce}.json")), Some(id));
        assert!(basename_id("../malicious.json").is_none());
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("share");
        let local = tmp.path().join("local");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(&local).unwrap();
        fs::create_dir(shared.join(MESSAGES)).unwrap();
        fs::create_dir(shared.join(RECEIPTS)).unwrap();
        let dir = shared.join(MESSAGES);
        fs::write(dir.join(format!("{id}.json")), b"one").unwrap();
        fs::write(dir.join(format!("{id}.{nonce}.json")), b"one").unwrap();
        let r = Remote::Mounted(Mounted::new(&shared, &local).unwrap());
        assert_eq!(r.get(MESSAGES, id).unwrap(), b"one");
        fs::write(dir.join(format!("{id}.{nonce}.json")), b"changed").unwrap();
        assert!(r.get(MESSAGES, id).is_err());
        assert_eq!(r.collect(MESSAGES).unwrap()[id], None);
    }
}
