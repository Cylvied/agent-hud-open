//! Runs client processes. Protocol decisions and retry identity stay with the
//! callers; a fixture runner can stand in without running a client.
use super::*;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::Instant,
};

mod errand;
mod printing;
mod stdio;
// Reading a child's pipes without blocking, and ending its descendants with
// it: non-blocking descriptors on macOS and Linux; `PeekNamedPipe` and a job
// object on Windows.
#[cfg(unix)]
#[path = "unix.rs"]
mod children;
#[cfg(windows)]
#[path = "windows.rs"]
mod children;
pub(super) use errand::{Errand, Silent};
pub(super) use stdio::StdioServer;

#[derive(Clone, Debug)]
pub struct CommandPlan {
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub directory: Option<PathBuf>,
    pub environment: BTreeMap<String, String>,
    pub timeout: Duration,
}
#[derive(Clone, Debug)]
pub struct ProcessOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}
pub trait ProcessRunner: Send + Sync {
    /// A remote or simulated runner cannot hand local child pipes to this process.
    fn local_stdio(&self) -> bool {
        false
    }
    fn run(&self, plan: &CommandPlan) -> Result<ProcessOutput>;
    fn open(&self, uri: &str) -> Result<()>;
    /// Starts `plan` and leaves it running on its own, past the app's exit,
    /// with `input` on its standard input, which then closes. The plan's
    /// timeout is not used: the process ends when its work does.
    fn launch(&self, plan: &CommandPlan, input: &str) -> Result<Launched>;
    /// `launch`, for a client that prints all through its work: what it has
    /// printed so far can be read while it runs (`Launched::printed`). It
    /// prints into files in `folder`, removed as soon as they are open,
    /// because a pipe would break when the app exits and end it with its
    /// next line.
    fn launch_printing(&self, plan: &CommandPlan, input: &str, folder: &Path) -> Result<Launched>;
}
/// A process `ProcessRunner::launch` started: what it has printed, where that
/// is read as it runs, and how it ended, once it did.
#[derive(Clone, Default)]
pub struct Launched {
    printed: Arc<Mutex<Vec<u8>>>,
    ended: Arc<Mutex<Option<ProcessOutput>>>,
}
/// Observes a launch without keeping its captured output alive after the watcher exits.
pub(super) struct Running(std::sync::Weak<Mutex<Option<ProcessOutput>>>);

impl Running {
    pub(super) fn active(&self) -> bool {
        self.0
            .upgrade()
            .is_some_and(|end| end.lock().is_ok_and(|status| status.is_none()))
    }
}

impl Launched {
    pub(super) fn running(&self) -> Running {
        Running(Arc::downgrade(&self.ended))
    }

    /// Its exit code and what it wrote; none while it still runs.
    pub fn ended(&self) -> Option<ProcessOutput> {
        self.ended.lock().ok().and_then(|ended| ended.clone())
    }
    /// Records how it ended: a native process's watcher, or a test's fake.
    pub fn end(&self, output: ProcessOutput) {
        if let Ok(mut ended) = self.ended.lock() {
            *ended = Some(output);
        }
    }
    /// The first of what it wrote on its standard output so far; empty
    /// unless `launch_printing` started it.
    pub fn printed(&self) -> Vec<u8> {
        self.printed
            .lock()
            .map(|printed| printed.clone())
            .unwrap_or_default()
    }
    /// Records what it has printed since: its watcher, or a test's fake.
    pub fn print(&self, more: &[u8]) {
        if let Ok(mut printed) = self.printed.lock() {
            printed.extend_from_slice(more);
        }
    }
}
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

pub struct NativeProcessRunner;
/// The links a start or a send may open: a Claude Code session in the
/// desktop app, a Codex thread to wake, and the DeepSeek Harness desktop app
/// itself, whose host a new session is then asked of.
fn opens(uri: &str) -> bool {
    uri.starts_with("claude://resume?session=")
        || uri.starts_with("codex://threads/wake/")
        || uri == "dsh://open"
}

impl ProcessRunner for NativeProcessRunner {
    fn local_stdio(&self) -> bool {
        true
    }
    fn run(&self, plan: &CommandPlan) -> Result<ProcessOutput> {
        if !plan.executable.is_absolute() || plan.timeout.is_zero() {
            return Err(Failure::InvalidInput(
                "Explicit executable and timeout required".into(),
            ));
        }
        let mut command = crate::os::engine_command(&plan.executable, &plan.arguments)
            .map_err(Failure::Unsupported)?;
        command
            .envs(&plan.environment)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(folder) = &plan.directory {
            command.current_dir(folder);
        }
        crate::os::configure_command(&mut command);
        let mut child = crate::os::spawn(&mut command)?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        children::prepare(&mut child, &stdout, &stderr)?;
        let mut out = Vec::new();
        let mut err = Vec::new();
        let began = Instant::now();
        let mut timed_out = false;
        let status = loop {
            children::drain(&mut stdout, &mut out)?;
            children::drain(&mut stderr, &mut err)?;
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if began.elapsed() >= plan.timeout {
                timed_out = true;
                let _ = child.kill();
                break child.wait()?;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // A successfully detached --bg worker can retain these descriptors.
        // Drain what is already buffered, then close; never await descendant EOF.
        children::drain(&mut stdout, &mut out)?;
        children::drain(&mut stderr, &mut err)?;
        Ok(ProcessOutput {
            code: status.code(),
            stdout: out,
            stderr: err,
            timed_out,
        })
    }
    fn open(&self, uri: &str) -> Result<()> {
        if !opens(uri) {
            return Err(Failure::InvalidInput("Unsupported client link".into()));
        }
        let (executable, arguments) = host::link_opener(uri)?;
        let output = self.run(&CommandPlan {
            executable,
            arguments,
            directory: None,
            environment: BTreeMap::new(),
            timeout: Duration::from_secs(15),
        })?;
        if output.code == Some(0) && !output.timed_out {
            Ok(())
        } else {
            Err(Failure::Unavailable(
                "Client link could not be opened".into(),
            ))
        }
    }
    fn launch(&self, plan: &CommandPlan, input: &str) -> Result<Launched> {
        if !plan.executable.is_absolute() {
            return Err(Failure::InvalidInput("Explicit executable required".into()));
        }
        // A Windows shim runs as the program it names, as `run` does.
        let mut command = crate::os::engine_command(&plan.executable, &plan.arguments)
            .map_err(Failure::Unsupported)?;
        command
            .envs(&plan.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(folder) = &plan.directory {
            command.current_dir(folder);
        }
        crate::os::configure_command(&mut command);
        children::detach(&mut command);
        let mut child = crate::os::spawn(&mut command)?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        children::prepare(&mut child, &stdout, &stderr)?;
        let launched = Launched::default();
        let watcher = launched.clone();
        let input = input.to_owned();
        // The input goes in from here too, so a process that never reads it
        // cannot hold the start. What it prints is read as it comes, so a
        // full pipe never stops it; only the first of it is kept.
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(input.as_bytes());
            drop(stdin);
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = loop {
                let _ = children::drain(&mut stdout, &mut out);
                let _ = children::drain(&mut stderr, &mut err);
                match child.try_wait() {
                    Ok(Some(status)) => break status.code(),
                    Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                    Err(_) => break None,
                }
            };
            let _ = children::drain(&mut stdout, &mut out);
            let _ = children::drain(&mut stderr, &mut err);
            watcher.end(ProcessOutput {
                code,
                stdout: out,
                stderr: err,
                timed_out: false,
            });
        });
        Ok(launched)
    }
    fn launch_printing(&self, plan: &CommandPlan, input: &str, folder: &Path) -> Result<Launched> {
        printing::launch(plan, input, folder)
    }
}

/// A notification consumes one JSON document and EOF. Its output is ignored.
/// Keep the deadline active even if the child never reads its input.
pub(crate) fn notify_plugin(
    path: &Path,
    folder: &Path,
    input: Vec<u8>,
    timeout: Duration,
) -> Result<bool> {
    use std::io::Write;
    let mut command = std::process::Command::new(path);
    command
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::os::configure_command(&mut command);
    children::detach(&mut command);
    let job = children::Job::new()?;
    let mut child = crate::os::spawn(&mut command)?;
    let mut pipe = child.stdin.take().expect("piped stdin");
    let result = (|| -> Result<bool> {
        job.assign(&child)?;
        let (written, result) = std::sync::mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let _ = written.send(pipe.write_all(&input).is_ok());
        })?;
        let began = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status.success()
                    && result
                        .recv_timeout(timeout.saturating_sub(began.elapsed()))
                        .unwrap_or(false));
            }
            if began.elapsed() >= timeout {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    if !matches!(child.try_wait(), Ok(Some(_))) {
        children::cut(&mut child);
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_clients_own_links_are_opened() {
        for link in [
            "claude://resume?session=11111111-2222-4333-8444-555555555555",
            "codex://threads/wake/abc",
            "dsh://open",
        ] {
            assert!(super::opens(link), "{link}");
        }
        for link in [
            "dsh://open/elsewhere",
            "https://example.com",
            "file:///etc/passwd",
        ] {
            assert!(!super::opens(link), "{link}");
        }
    }
}
