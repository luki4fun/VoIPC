//! The problem report's native half: its Tauri commands, which answer what the page cannot see
//! (this machine's facts, the app's kept log, Windows' crash events) and open the report's
//! GitHub issue page, nothing else.
//!
//! Nothing here sends anything: the page assembles the report, blanks names and addresses in
//! it (`problem-report-rules.ts`), and the person saves it and attaches it themselves.

#[cfg(any(target_os = "windows", test))]
mod crashes;
mod facts;
#[cfg(test)]
mod tests;

use serde::Serialize;

/// The only pages `problem_report_open_issue` opens: a new issue on VoIPC's own repository,
/// from one of its forms.
pub(crate) const ISSUE_BASE: &str = "https://github.com/luki4fun/VoIPC/issues/new?template=";
pub(crate) const ISSUE_TEMPLATES: &[&str] = &["problem-report.yml", "performance-check.yml"];
/// A longer address is not one the page made (`issueUrl` keeps under it).
pub(crate) const ISSUE_URL_MAX: usize = 2048;

/// This machine's facts (`facts.rs`).
#[tauri::command]
pub async fn problem_report_facts(app: tauri::AppHandle) -> Result<facts::Facts, String> {
    let monitors = app
        .available_monitors()
        .map(|all| {
            all.iter()
                .map(|m| facts::monitor_line(m.size().width, m.size().height, m.scale_factor()))
                .collect()
        })
        .unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || facts::gather(monitors))
        .await
        .map_err(|e| format!("Could not read this machine's facts: {e}"))
}

/// What the app logged: this run's kept lines, the previous run's last ones, how many were
/// dropped, and on Windows the recent crash events.
#[derive(Debug, Serialize)]
pub struct LogReport {
    pub this_run: Vec<String>,
    pub previous_run: Vec<String>,
    pub dropped: u64,
    /// Another VoIPC held the log folder when this one started: this run's log is in memory
    /// only, and the run before is not this one's to tell.
    pub another_running: bool,
    /// Windows only; none elsewhere.
    pub crashes: Option<Vec<String>>,
}

#[tauri::command]
pub async fn problem_report_log() -> LogReport {
    let previous_run = tauri::async_runtime::spawn_blocking(|| {
        crate::app_log::previous_run(crate::app_log::PREVIOUS_LINES)
    })
    .await
    .unwrap_or_default();
    #[cfg(target_os = "windows")]
    let crashes = Some(crashes::recent().await);
    #[cfg(not(target_os = "windows"))]
    let crashes = None;
    LogReport {
        this_run: crate::app_log::this_run(),
        previous_run,
        dropped: crate::app_log::dropped(),
        another_running: crate::app_log::another_running(),
        crashes,
    }
}

/// Opens the report's issue form in the browser, and no other page: the page cannot make the
/// app open an address of its choosing.
#[tauri::command]
pub async fn problem_report_open_issue(app: tauri::AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    issue_to_open(&url)?;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("Could not open the browser: {e}"))
}

/// The refusal of anything but a new issue from one of [`ISSUE_TEMPLATES`]. The command goes
/// through here.
pub(crate) fn issue_to_open(url: &str) -> Result<(), String> {
    if issue_url_ok(url) {
        Ok(())
    } else {
        Err("Not a VoIPC issue page: not opening it.".into())
    }
}

/// A new issue on VoIPC's repository from a known form, at most [`ISSUE_URL_MAX`] bytes, and
/// only URL-safe characters after the base (what `encodeURIComponent` leaves), so nothing in it
/// reads as anything but form fields.
pub(crate) fn issue_url_ok(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(ISSUE_BASE) else {
        return false;
    };
    let template_ok = ISSUE_TEMPLATES.iter().any(|t| {
        rest.strip_prefix(t)
            .is_some_and(|after| after.is_empty() || after.starts_with('&'))
    });
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"-._~%&=+!*'()".contains(&b);
    url.len() <= ISSUE_URL_MAX && template_ok && rest.bytes().all(safe)
}
