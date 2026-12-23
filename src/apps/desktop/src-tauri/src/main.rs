#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // The build declares one intended installed executable. The host still
    // checks the launched path before granting ownership of client hooks.
    // An unset variable preserves the upstream source-build default.
    let canonical_executable = option_env!("AGENT_HUD_CANONICAL_EXECUTABLE")
        .filter(|path| std::path::Path::new(path).is_absolute())
        .map(std::path::PathBuf::from);
    agent_hud_host::run_with_options(
        tauri::generate_context!(),
        None,
        agent_hud_host::HostOptions {
            canonical_executable,
        },
    );
}
