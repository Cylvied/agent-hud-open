//! Restricted process lifetime for explicit human-reviewed SFTP mailbox operations.
use super::*;

fn peer_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value)
}
fn peer_sftp_folder(path: &str) -> bool {
    if !path.starts_with('/') || path.len() > 300 || !path.is_ascii() {
        return false;
    }
    let parts: Vec<_> = path[1..].split('/').collect();
    if parts.len() < 3
        || !matches!(parts[parts.len() - 1], "messages" | "review-receipts")
        || !matches!(
            parts[parts.len() - 2],
            "AgentHUD-peer-test" | "AgentHUD-peer-mailbox"
        )
    {
        return false;
    }
    parts.iter().enumerate().all(|(i, part)| {
        if i == 0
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
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    })
}
fn peer_sftp_json(path: &str) -> bool {
    let Some((folder, name)) = path.rsplit_once('/') else {
        return false;
    };
    if !peer_sftp_folder(folder) {
        return false;
    }
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    match stem.split_once('.') {
        None => peer_uuid(stem),
        Some((id, nonce)) => peer_uuid(id) && peer_uuid(nonce),
    }
}
fn peer_sftp_publish(from: &str, to: &str) -> bool {
    let (Some((folder, pending)), Some((next_folder, target))) =
        (from.rsplit_once('/'), to.rsplit_once('/'))
    else {
        return false;
    };
    if folder != next_folder || !peer_sftp_folder(folder) {
        return false;
    }
    let Some(stem) = target.strip_suffix(".json") else {
        return false;
    };
    let Some((id, nonce)) = stem.split_once('.') else {
        return false;
    };
    peer_uuid(id) && peer_uuid(nonce) && pending == format!(".pending-{id}-{nonce}")
}
/// Bounded, local OpenSSH SFTP batch operation. The caller builds only the
/// reviewed mailbox's fixed literal commands; this helper owns subprocess
/// lifetime/size bounds, never accepts peer wire commands or a remote shell.
pub fn run_scoped_peer_sftp(
    plan: &CommandPlan,
    download: Option<&Path>,
    max_download: u64,
) -> Result<ProcessOutput> {
    #[cfg(windows)]
    let system_sftp = Path::new(r"C:\Windows\System32\OpenSSH\sftp.exe");
    #[cfg(unix)]
    let system_sftp = Path::new("/usr/bin/sftp");
    if plan.executable != system_sftp
        || plan.timeout.is_zero()
        || plan.timeout > Duration::from_secs(30)
        || max_download > 24 * 1024
        || !plan.environment.is_empty()
    {
        return Err(Failure::InvalidInput(
            "Explicit bounded local system SFTP required".into(),
        ));
    }
    let folder = plan
        .directory
        .as_ref()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| Failure::InvalidInput("Private SFTP scratch required".into()))?;
    crate::verify_peer_private_path(folder, true).map_err(Failure::Io)?;
    const OPTIONS: &[&str] = &[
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
    ];
    let alias_ok = plan.arguments.last().is_some_and(|alias| {
        let bytes = alias.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 64
            && bytes[0].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && !alias.contains("..")
    });
    if plan.arguments.len() != OPTIONS.len() + 1
        || !alias_ok
        || !plan
            .arguments
            .iter()
            .take(OPTIONS.len())
            .zip(OPTIONS)
            .all(|(a, b)| a == b)
    {
        return Err(Failure::InvalidInput(
            "Unexpected SFTP batch arguments".into(),
        ));
    }
    let batch = folder.join("batch.txt");
    crate::verify_peer_private_path(&batch, false).map_err(Failure::Io)?;
    // This helper is intentionally not a general SFTP command runner. Only
    // literal path/name tokens and the fixed mailbox verbs may be present.
    let text = std::fs::read_to_string(&batch)?;
    let allowed = text.len() <= 2048
        && text.is_ascii()
        && text.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b' ' | b'\n' | b'/' | b':' | b'.' | b'-' | b'_')
        })
        && match text
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .collect::<Vec<_>>()
            .as_slice()
        {
            [line] => match line.as_slice() {
                ["ls", "-1", folder] => peer_sftp_folder(folder) && download.is_none(),
                ["ls", "-l", file] => peer_sftp_json(file) && download.is_none(),
                ["get", file, "payload.bin"] => peer_sftp_json(file) && download.is_some(),
                _ => false,
            },
            [put, rename] => matches!(put.as_slice(), ["put", "payload.bin", source]
                if download.is_none() && matches!(rename.as_slice(), ["rename", previous, target]
                    if previous == source && peer_sftp_publish(source, target))),
            _ => false,
        };
    if !allowed {
        return Err(Failure::InvalidInput(
            "Unexpected SFTP mailbox batch".into(),
        ));
    }
    if let Some(path) = download {
        if path.parent() != Some(folder.as_path())
            || path.file_name().and_then(|v| v.to_str()) != Some("payload.bin")
            || path.exists()
        {
            return Err(Failure::InvalidInput("Invalid SFTP download target".into()));
        }
    }
    let mut command = std::process::Command::new(system_sftp);
    command
        .args(&plan.arguments)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::os::configure_command(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let job = children::Job::new()?;
    let mut child = crate::os::spawn(&mut command)?;
    if let Err(error) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    if let Err(error) = children::prepare(&mut child, &stdout, &stderr) {
        children::cut(&mut child);
        let _ = child.wait();
        return Err(error);
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let began = Instant::now();
    let status = loop {
        let bounded = children::drain(&mut stdout, &mut out)
            .and_then(|_| children::drain(&mut stderr, &mut err));
        let too_large = out.len() >= 256 * 1024
            || err.len() >= 256 * 1024
            || download.is_some_and(|path| {
                std::fs::metadata(path).is_ok_and(|meta| meta.len() > max_download)
            });
        if bounded.is_err() || too_large || began.elapsed() >= plan.timeout {
            children::cut(&mut child);
            let _ = child.wait();
            return Err(Failure::TimedOut);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                children::cut(&mut child);
                let _ = child.wait();
                return Err(error.into());
            }
        }
    };
    children::drain(&mut stdout, &mut out)?;
    children::drain(&mut stderr, &mut err)?;
    if out.len() >= 256 * 1024
        || err.len() >= 256 * 1024
        || download
            .is_some_and(|path| std::fs::metadata(path).is_ok_and(|meta| meta.len() > max_download))
    {
        return Err(Failure::Protocol("SFTP transfer exceeded limits".into()));
    }
    // Windows Job kill-on-close ends any descendants; Unix group is explicitly
    // cut on timeout, normal sftp completion closes its own SSH child.
    drop(job);
    Ok(ProcessOutput {
        code: status.code(),
        stdout: out,
        stderr: err,
        timed_out: false,
    })
}

#[cfg(test)]
mod peer_sftp_scope_tests {
    use super::*;
    #[test]
    fn scope_checks_literal_dedicated_paths_and_correlated_publish_names() {
        let folder = "/D:/WinShare/AgentHUD-peer-test/messages";
        let id = "00000000-0000-4000-8000-000000000001";
        let nonce = "00000000-0000-4000-8000-000000000002";
        assert!(peer_sftp_folder(folder));
        assert!(!peer_sftp_folder("/D:/WinShare/messages"));
        assert!(!peer_sftp_folder("/D:/../AgentHUD-peer-test/messages"));
        assert!(peer_sftp_json(&format!("{folder}/{id}.json")));
        assert!(!peer_sftp_json(&format!("{folder}/../{id}.json")));
        assert!(peer_sftp_publish(
            &format!("{folder}/.pending-{id}-{nonce}"),
            &format!("{folder}/{id}.{nonce}.json")
        ));
        assert!(!peer_sftp_publish(
            &format!("{folder}/.pending-{id}-{nonce}"),
            &format!("{folder}/{nonce}.{id}.json")
        ));
    }
}
