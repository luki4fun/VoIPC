//! What this app cannot keep on the disk: chat history or settings that do not get written, and
//! settings that could not be read. Its page hears `storage-trouble` when that changes, and asks
//! once at its start (`storage_trouble`), since the first of it can be older than the page.

use std::sync::Mutex;

/// Each a reason for people, with the file; none where all is well.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub(crate) struct Trouble {
    /// Why the chat history is not written.
    history: Option<String>,
    /// Why the settings are not written.
    settings: Option<String>,
    /// Settings that could not be read were replaced by new ones: where the old file is.
    replaced: Option<String>,
}

static KNOWN: Mutex<Option<Trouble>> = Mutex::new(None);

/// What `known` did not have yet; it has it then.
fn news(known: &Mutex<Option<Trouble>>, now: Trouble) -> Option<Trouble> {
    let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
    if known.clone().unwrap_or_default() == now {
        return None;
    }
    *known = Some(now.clone());
    Some(now)
}

/// Every few seconds, with what the last write of the chat history came to.
pub(crate) fn look(app: &tauri::AppHandle, history: Result<(), String>) {
    let (settings, replaced) = crate::config::trouble();
    let now = Trouble {
        history: history.err(),
        settings,
        replaced,
    };
    if let Some(news) = news(&KNOWN, now) {
        tracing::warn!(
            history = news.history.as_deref().unwrap_or("written"),
            settings = news.settings.as_deref().unwrap_or("written"),
            "what is kept on this disk"
        );
        let _ = tauri::Emitter::emit(app, "storage-trouble", news);
    }
}

#[tauri::command]
pub(crate) fn storage_trouble() -> Trouble {
    let known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    known.clone().unwrap_or_default()
}

/// Why `path` was not written, in plain words where the system has a kind for it.
pub(crate) fn why(e: &std::io::Error, path: &std::path::Path) -> String {
    use std::io::ErrorKind;
    let why = match e.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "the disk is full".to_string(),
        ErrorKind::PermissionDenied => "VoIPC may not write there".to_string(),
        ErrorKind::ReadOnlyFilesystem => "that disk can only be read".to_string(),
        ErrorKind::NotFound => "that folder is not there".to_string(),
        _ => e.to_string(),
    };
    format!("{why} ({})", path.display())
}

#[cfg(test)]
mod tests;
