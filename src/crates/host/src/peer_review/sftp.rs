//! Explicit one-operation SFTP transport for a dedicated reviewed mailbox.
//! This is not an agent-callable tool, SSH shell, listener or background task.
//! The local owner sets an existing trusted SSH alias and one fixed remote
//! directory. Message names and folder names are never taken as command text.
use agent_hud_platform::delivery::process::{CommandPlan, run_scoped_peer_sftp};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, String>;
const MAX_ENVELOPE: usize = 24 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;
const MAX_ENTRIES: usize = 1024;
const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Sftp {
    alias: String,
    remote_dir: String,
    scratch: PathBuf,
}

fn canonical_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id)
}
fn safe_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    match stem.split_once('.') {
        None => canonical_uuid(stem),
        Some((id, nonce)) => canonical_uuid(id) && canonical_uuid(nonce),
    }
}
fn safe_alias(alias: &str) -> bool {
    let bytes = alias.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !alias.contains("..")
}
fn safe_directory(path: &str) -> bool {
    if !path.starts_with('/') || path.len() > 256 || !path.is_ascii() {
        return false;
    }
    let parts: Vec<_> = path[1..].split('/').collect();
    if parts.len() < 2
        || !parts
            .last()
            .is_some_and(|name| matches!(*name, "AgentHUD-peer-test" | "AgentHUD-peer-mailbox"))
    {
        return false;
    }
    parts.iter().enumerate().all(|(index, part)| {
        if index == 0
            && part.len() == 2
            && part.as_bytes()[0].is_ascii_alphabetic()
            && part.ends_with(':')
        {
            return true;
        }
        !part.is_empty()
            && !part.starts_with('.')
            && !part.starts_with('-')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    })
}
fn safe_folder(folder: &str) -> bool {
    matches!(folder, "messages" | "review-receipts")
}
fn io_err(_: std::io::Error) -> String {
    "SFTP mailbox I/O failed".into()
}

impl Sftp {
    pub(super) fn new(alias: &str, remote_dir: &str, scratch: &Path) -> Result<Self> {
        if !safe_alias(alias) || !safe_directory(remote_dir) {
            return Err(
                "SFTP requires a trusted SSH alias and dedicated absolute peer mailbox path".into(),
            );
        }
        agent_hud_platform::verify_peer_private_path(scratch, true)?;
        Ok(Self {
            alias: alias.into(),
            remote_dir: remote_dir.into(),
            scratch: scratch.to_path_buf(),
        })
    }

    fn remote_folder(&self, folder: &str) -> Result<String> {
        if !safe_folder(folder) {
            return Err("Invalid peer mailbox folder".into());
        }
        Ok(format!("{}/{folder}", self.remote_dir))
    }

    /// Return only safe JSON basenames. The host must validate signatures and
    /// deduplicate by envelope identity, not by these transport filenames.
    pub(super) fn list(&self, folder: &str) -> Result<Vec<String>> {
        let remote = self.remote_folder(folder)?;
        let dir = WorkDir::new(&self.scratch)?;
        let out = self.run(&dir, &format!("ls -1 {remote}\n"), false)?;
        list_names(&out, &remote)
    }

    pub(super) fn read(&self, folder: &str, name: &str) -> Result<Vec<u8>> {
        if !safe_name(name) {
            return Err("Invalid peer mailbox filename".into());
        }
        let remote = self.remote_folder(folder)?;
        let remote = format!("{remote}/{name}");
        let dir = WorkDir::new(&self.scratch)?;
        // A size/type preflight fails closed if the peer server's listing is
        // not understood. A changing file still cannot be parsed above the
        // cap, and the download is interrupted on observed excess growth.
        let listing = self.run(&dir, &format!("ls -l {remote}\n"), false)?;
        let size = listing_size(&listing, &remote, name)?;
        if size > MAX_ENVELOPE {
            return Err("Peer envelope too large".into());
        }
        self.run(&dir, &format!("get {remote} payload.bin\n"), true)?;
        let mut bytes = Vec::new();
        let path = dir.path.join("payload.bin");
        let meta = fs::symlink_metadata(&path).map_err(io_err)?;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() as usize > MAX_ENVELOPE {
            return Err("Invalid or oversized downloaded envelope".into());
        }
        fs::File::open(&path)
            .map_err(io_err)?
            .take(MAX_ENVELOPE as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(io_err)?;
        if bytes.len() > MAX_ENVELOPE {
            return Err("Peer envelope too large".into());
        }
        Ok(bytes)
    }

    /// Publish once per explicit caller action. Unique final name avoids
    /// overwriting an earlier logical message even on servers/clients with
    /// POSIX rename semantics. A failure is unknown, never a retry signal.
    pub(super) fn publish(&self, folder: &str, id: &str, bytes: &[u8]) -> Result<()> {
        if !canonical_uuid(id) || bytes.is_empty() || bytes.len() > MAX_ENVELOPE {
            return Err("Invalid peer envelope".into());
        }
        let remote = self.remote_folder(folder)?;
        let nonce = uuid::Uuid::new_v4();
        let temp = format!("{remote}/.pending-{id}-{nonce}");
        let final_name = format!("{remote}/{id}.{nonce}.json");
        let dir = WorkDir::new(&self.scratch)?;
        let path = dir.path.join("payload.bin");
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&path).map_err(io_err)?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(io_err)?;
        drop(file);
        self.run(
            &dir,
            &format!("put payload.bin {temp}\nrename {temp} {final_name}\n"),
            false,
        )
        .map(|_| ())
        .map_err(|_| "SFTP publication outcome unknown; do not retry this message".into())
    }

    fn run(&self, dir: &WorkDir, batch: &str, monitor_download: bool) -> Result<Vec<u8>> {
        if batch.len() > 2048 {
            return Err("SFTP request too large".into());
        }
        let executable = sftp_executable()?;
        let batch_path = dir.path.join("batch.txt");
        // The batch file is private, consists solely of the validated literal
        // paths built by this module, and is never supplied by a peer/caller.
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&batch_path).map_err(io_err)?;
        file.write_all(batch.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(io_err)?;
        drop(file);
        let mut arguments: Vec<String> = [
            "-q",
            "-b",
            "batch.txt",
            "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes",
            "-oUpdateHostKeys=no",
            "-oConnectTimeout=10",
            "-oServerAliveInterval=5",
            "-oServerAliveCountMax=2",
            "-oClearAllForwardings=yes",
            "-oForwardAgent=no",
            "-oPermitLocalCommand=no",
            "-oRequestTTY=no",
            "-oControlMaster=no",
            "-oControlPath=none",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        arguments.push(self.alias.clone());
        let download = monitor_download.then(|| dir.path.join("payload.bin"));
        let output = run_scoped_peer_sftp(
            &CommandPlan {
                executable,
                arguments,
                directory: Some(dir.path.clone()),
                environment: BTreeMap::new(),
                timeout: TIMEOUT,
            },
            download.as_deref(),
            MAX_ENVELOPE as u64,
        )
        .map_err(|_| "SFTP transfer failed or exceeded limits")?;
        if output.timed_out
            || output.code != Some(0)
            || output.stdout.len() >= MAX_OUTPUT
            || output.stderr.len() >= MAX_OUTPUT
        {
            return Err("SFTP transfer failed or output exceeded limit".into());
        }
        Ok(output.stdout)
    }
}

fn sftp_executable() -> Result<PathBuf> {
    #[cfg(windows)]
    let path = PathBuf::from(r"C:\Windows\System32\OpenSSH\sftp.exe");
    #[cfg(unix)]
    let path = PathBuf::from("/usr/bin/sftp");
    if !path.is_file() {
        return Err("System OpenSSH SFTP is not installed".into());
    }
    Ok(path)
}

fn list_names(output: &[u8], remote: &str) -> Result<Vec<String>> {
    let output = std::str::from_utf8(output).map_err(|_| "Invalid SFTP listing")?;
    let prefix = format!("{remote}/");
    let mut found = Vec::new();
    for line in output.lines() {
        let name = line.strip_prefix(&prefix).unwrap_or(line);
        if safe_name(name) {
            if found.len() >= MAX_ENTRIES {
                return Err("Mailbox listing too large".into());
            }
            found.push(name.to_owned());
        }
    }
    found.sort_unstable();
    found.dedup();
    Ok(found)
}

fn listing_size(output: &[u8], remote: &str, name: &str) -> Result<usize> {
    let output = std::str::from_utf8(output).map_err(|_| "Invalid SFTP metadata")?;
    let mut result = None;
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        // OpenSSH long listing: permissions, links, owner, group, size,
        // date fields, basename or full path. Reject symlinks/directories.
        if fields.len() >= 9
            && fields[0].starts_with('-')
            && matches!(fields.last(), Some(path) if *path == remote || *path == name)
        {
            let parsed = fields[4]
                .parse::<usize>()
                .map_err(|_| "Invalid SFTP file size")?;
            if result.replace(parsed).is_some() {
                return Err("Ambiguous SFTP file metadata".into());
            }
        }
    }
    result.ok_or_else(|| "SFTP file metadata cannot be verified".into())
}

struct WorkDir {
    path: PathBuf,
}
impl WorkDir {
    fn new(parent: &Path) -> Result<Self> {
        agent_hud_platform::verify_peer_private_path(parent, true)?;
        let path = parent.join(format!("sftp-{}", uuid::Uuid::new_v4()));
        #[allow(unused_mut)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).map_err(io_err)?;
        let dir = Self { path };
        // This path was just exclusively created by us; do not repair any
        // operator directories. On Windows give this new scratch child a
        // protected owner-only DACL rather than relying on inheritance flags.
        agent_hud_platform::delivery::private_dir(&dir.path)
            .map_err(|_| "Private scratch unavailable")?;
        agent_hud_platform::verify_peer_private_path(&dir.path, true)?;
        Ok(dir)
    }
}
impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.path.join("payload.bin"));
        let _ = fs::remove_file(self.path.join("batch.txt"));
        let _ = fs::remove_dir(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "00000000-0000-4000-8000-000000000001";
    const NONCE: &str = "00000000-0000-4000-8000-000000000002";
    #[test]
    fn fixed_alias_path_and_name_grammar() {
        assert!(safe_alias("test-peer"));
        for bad in [
            "-oProxyCommand=bad",
            "u@host",
            "host;bad",
            "",
            "..",
            "host\n",
        ] {
            assert!(!safe_alias(bad));
        }
        assert!(safe_directory("/D:/WinShare/AgentHUD-peer-test"));
        assert!(safe_directory("/Users/test/AgentHUD-peer-mailbox"));
        for bad in [
            "/D:/WinShare",
            "/D:/../AgentHUD-peer-test",
            "/D:/a b/AgentHUD-peer-test",
            "/D://AgentHUD-peer-test",
            "/D:/AgentHUD-peer-test/",
            "/D:/bad;path/AgentHUD-peer-test",
            "D:/WinShare/AgentHUD-peer-test",
        ] {
            assert!(!safe_directory(bad));
        }
        assert!(safe_name(&format!("{ID}.json")));
        assert!(safe_name(&format!("{ID}.{NONCE}.json")));
        for bad in [
            "../bad.json",
            ".pending-x",
            "test.json",
            "a/b.json",
            "x\n.json",
        ] {
            assert!(!safe_name(bad));
        }
        assert!(safe_folder("messages"));
        assert!(safe_folder("review-receipts"));
        assert!(!safe_folder("../messages"));
    }
    #[test]
    fn invalid_operations_fail_before_network_or_process_creation() {
        let scratch =
            std::env::temp_dir().join(format!("peer-sftp-fixture-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&scratch).unwrap();
        agent_hud_platform::delivery::private_dir(&scratch).unwrap();
        let result = (|| {
            assert!(Sftp::new("-unsafe", "/D:/WinShare/AgentHUD-peer-test", &scratch).is_err());
            assert!(Sftp::new("synthetic-peer", "/D:/WinShare", &scratch).is_err());
            let valid = Sftp::new(
                "synthetic-peer",
                "/D:/WinShare/AgentHUD-peer-test",
                &scratch,
            )
            .unwrap();
            assert!(valid.list("../messages").is_err());
            assert!(valid.read("messages", "../bad.json").is_err());
            assert!(valid.publish("messages", "../bad", b"x").is_err());
            assert!(
                valid
                    .publish("messages", ID, &vec![0u8; MAX_ENVELOPE + 1])
                    .is_err()
            );
            assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);
        })();
        fs::remove_dir(&scratch).unwrap();
        result
    }
    #[test]
    fn listing_has_only_safe_basenames() {
        let remote = "/D:/WinShare/AgentHUD-peer-test/messages";
        let text = format!(
            "sftp> ls -1 {remote}\n{remote}/{ID}.{NONCE}.json\n{ID}.json\n../bad.json\n.pending-x\n"
        );
        let found = list_names(text.as_bytes(), remote).unwrap();
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|name| safe_name(name)));
    }
    #[test]
    fn file_metadata_is_bounded_and_type_checked() {
        let remote = format!("/D:/WinShare/AgentHUD-peer-test/messages/{ID}.json");
        let name = format!("{ID}.json");
        let text =
            format!("sftp> ls -l {remote}\n-rw------- 1 owner group 100 Dec 24 09:00 {remote}\n");
        assert_eq!(listing_size(text.as_bytes(), &remote, &name).unwrap(), 100);
        let link = text.replace("-rw-------", "lrwx------");
        assert!(listing_size(link.as_bytes(), &remote, &name).is_err());
        assert!(listing_size(b"unknown", &remote, &name).is_err());
    }
}
