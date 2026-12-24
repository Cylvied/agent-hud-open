//! Owner-local explicit peer pairing configuration.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) shared_dir: Option<PathBuf>,
    #[serde(default)]
    pub(super) sftp_alias: Option<String>,
    #[serde(default)]
    pub(super) sftp_dir: Option<String>,
    pub(super) local_host: String,
    pub(super) local_alias: String,
    pub(super) peer_host: String,
    pub(super) peer_alias: String,
    pub(super) key_hex: String,
    #[serde(default)]
    pub(super) approved_target: Option<native_delivery::ApprovedTarget>,
    #[serde(default)]
    pub(super) allowed_callers: Vec<agent_drafts::Caller>,
}

impl Config {
    pub(super) fn route(&self, m: &Envelope, incoming: bool) -> bool {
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
pub(super) fn private_root(root: &Path) -> PathBuf {
    root.join("peer-review-private")
}
pub(super) fn config_path(root: &Path) -> PathBuf {
    private_root(root).join("config.json")
}
pub(super) fn ledger_path(root: &Path) -> PathBuf {
    private_root(root).join("ledger")
}
pub(super) fn config_at(path: &Path) -> Result<Option<Config>> {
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
    agent_hud_platform::verify_peer_private_path(
        path.parent()
            .ok_or("Missing private configuration directory")?,
        true,
    )?;
    agent_hud_platform::verify_peer_private_path(path, false)?;
    let c: Config = serde_json::from_slice(&read(path, 16 * 1024)?)
        .map_err(|_| "Invalid private peer configuration")?;
    if !c.enabled {
        return Ok(None);
    }
    if ![&c.local_host, &c.local_alias, &c.peer_host, &c.peer_alias]
        .iter()
        .all(|s| protocol::alias(s))
        || c.local_host == c.peer_host
        || !agent_drafts::valid_allowlist(&c.allowed_callers)
    {
        return Err("Invalid peer endpoints".into());
    }
    Ok(Some(c))
}
pub(super) fn init_private(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(path).map_err(io_err)?;
        agent_hud_platform::delivery::private_dir(path)
            .map_err(|_| "Could not secure the new private peer directory")?;
    }
    agent_hud_platform::verify_peer_private_path(path, true)?;
    directory(path)
}
