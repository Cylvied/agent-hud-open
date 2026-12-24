//! Local native confirmation, independent of the webview's supplied approval
//! parameters. The host revalidates the envelope after this one-shot prompt.
use super::protocol::Envelope;

pub(super) fn confirm(
    app: &tauri::AppHandle,
    operation: &str,
    message: &Envelope,
    origin: Option<serde_json::Value>,
) -> Result<bool, String> {
    let title = match operation {
        "publish" => "Publish this reviewed peer message?",
        "review" => "Mark this peer message reviewed?",
        "reject" => "Reject this peer message?",
        _ => return Err("Invalid peer approval operation".into()),
    }
    .to_owned();
    // Debug formatting makes non-printable characters evident in the native
    // alert and avoids rendering peer text as markup. Exact ID and endpoints
    // are also visible; this is not approval for any agent execution.
    let details = format!(
        "{}/{} → {}/{}\nMessage ID: {}\n\n{:?}\n\nThis changes only the reviewed peer mailbox.",
        message.from_host,
        message.from_alias,
        message.to_host,
        message.to_alias,
        message.msg_id,
        message.text
    );
    let details = match origin {
        Some(origin) => format!(
            "Local initiating session: {}/{}\n{}",
            origin["client"].as_str().unwrap_or("unknown"),
            origin["session_id"].as_str().unwrap_or("unknown"),
            details
        ),
        None => details,
    };
    confirm_text(app, title, details)
}

pub(super) fn confirm_text(
    app: &tauri::AppHandle,
    title: String,
    details: String,
) -> Result<bool, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = tx.send(native(&title, &details));
    })
    .map_err(|_| "Unable to show native peer approval")?;
    rx.recv_timeout(std::time::Duration::from_secs(120))
        .map_err(|_| "Peer approval expired".into())
}

#[cfg(target_os = "macos")]
fn native(title: &str, body: &str) -> bool {
    use objc2_app_kit::NSAlert;
    use objc2_foundation::{MainThreadMarker, NSString};
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(body));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Confirm"));
    alert.runModal() == 1001
}
#[cfg(target_os = "windows")]
fn native(title: &str, body: &str) -> bool {
    use windows::{
        core::PCWSTR,
        Win32::UI::WindowsAndMessaging::{
            MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO,
        },
    };
    let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let body: Vec<u16> = body.encode_utf16().chain(Some(0)).collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
        ) == IDYES
    }
}
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn native(_: &str, _: &str) -> bool {
    false
}
