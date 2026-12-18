//! The chat history on this device: the encrypted archive file, unlocking it, saving and
//! clearing it, where it lives, and the copies an update keeps for an older VoIPC.

use crate::app_state::AppState;
use crate::commands::refuse_remote_path;
use crate::crypto::{self, ChatArchive, ChatMessage};
use serde::Serialize;
use std::collections::HashMap;
use tauri::State;

/// Enable/disable the encrypted chat vault. Disabled = chat is in-memory
/// only (persistence already no-ops without an unlock key) and the first-run
/// setup gate is skipped.
#[tauri::command]
pub fn set_chat_history_disabled(state: State<'_, AppState>, disabled: bool) -> Result<(), String> {
    let mut config = state.config();
    config.chat_history_disabled = disabled;
    crate::config::save_config(&config)
}

/// JSON-friendly representation of ChatArchive for the frontend.
#[derive(Serialize)]
pub struct ChatArchivePayload {
    pub channels: HashMap<String, Vec<ChatMessage>>,
    pub dms: HashMap<String, Vec<ChatMessage>>,
    pub cleared: HashMap<String, u64>,
}

impl From<&ChatArchive> for ChatArchivePayload {
    fn from(a: &ChatArchive) -> Self {
        Self {
            channels: a.channels.clone(),
            dms: a.dms.clone(),
            cleared: a.cleared.clone(),
        }
    }
}

/// Status of the chat history file system.
#[derive(Serialize)]
pub struct ChatHistoryStatus {
    /// Whether a path is configured in settings.json.
    pub path_configured: bool,
    /// The currently resolved file path (for display).
    pub current_path: String,
    /// Whether a valid VoIPC chat history file exists at the resolved path.
    pub file_exists: bool,
    /// "none", "ours", or a file this version must not open or replace:
    /// "newer" (a newer VoIPC wrote it) or "unreadable".
    pub file_state: &'static str,
}

/// Get the current chat history status (path configuration + file existence).
#[tauri::command]
pub async fn get_chat_history_status(
    state: State<'_, AppState>,
) -> Result<ChatHistoryStatus, String> {
    let config = state.config().clone();
    let path_configured = config.chat_history_path.is_some();
    let file_path = crate::config::resolve_chat_history_path(&config);

    // Store the resolved path in ChatState for later use
    {
        let mut chat = state.chat.write().await;
        chat.file_path = file_path.clone();
    }

    let file_state = match crypto::file_kind(&file_path) {
        crypto::FileKind::Missing => "none",
        crypto::FileKind::Ours(_) => "ours",
        crypto::FileKind::Newer => "newer",
        crypto::FileKind::Unreadable => "unreadable",
    };

    Ok(ChatHistoryStatus {
        path_configured,
        current_path: file_path.to_string_lossy().to_string(),
        file_exists: file_state == "ours",
        file_state,
    })
}

/// Result of setting or checking a chat history path.
#[derive(Serialize)]
pub struct SetPathResult {
    /// The full path to chat_history.bin in the chosen directory.
    pub full_path: String,
    /// Whether a valid VoIPC file already exists at this path.
    pub file_exists: bool,
}

/// Open a native directory picker for chat history storage location.
#[tauri::command]
pub async fn browse_chat_history_directory() -> Option<String> {
    #[cfg(not(target_os = "android"))]
    {
        let result = rfd::AsyncFileDialog::new()
            .set_title("Select chat history storage directory")
            .pick_folder()
            .await;
        result.map(|f| f.path().to_string_lossy().to_string())
    }
    #[cfg(target_os = "android")]
    {
        None // Native file picker not yet implemented on Android
    }
}

/// Set the chat history storage directory. Validates the directory,
/// persists to config, and updates ChatState.
#[tauri::command]
pub async fn set_chat_history_path(
    state: State<'_, AppState>,
    directory: String,
) -> Result<SetPathResult, String> {
    refuse_remote_path(&directory)?;
    let dir_path = std::path::PathBuf::from(&directory);

    // Create directory if it doesn't exist
    if !dir_path.exists() {
        std::fs::create_dir_all(&dir_path).map_err(|e| format!("Cannot create directory: {e}"))?;
    }
    if !dir_path.is_dir() {
        return Err("Selected path is not a directory".into());
    }

    // Test write permission
    let test_file = dir_path.join(".voipc_write_test");
    std::fs::write(&test_file, b"test").map_err(|e| format!("Directory is not writable: {e}"))?;
    let _ = std::fs::remove_file(&test_file);

    let full_path = dir_path.join("chat_history.bin");
    let full_path_str = full_path.to_string_lossy().to_string();

    // Check if a valid file already exists there
    let file_exists = existing_history(&full_path)?;

    // Persist to config
    {
        let mut config = state.config();
        config.chat_history_path = Some(full_path_str.clone());
        crate::config::save_config(&config).map_err(|e| format!("Failed to save config: {e}"))?;
    }

    // Update ChatState
    {
        let mut chat = state.chat.write().await;
        chat.file_path = full_path;
    }

    Ok(SetPathResult {
        full_path: full_path_str,
        file_exists,
    })
}

/// The copies of the history file that `unlock_chat_history` keeps for an
/// older VoIPC (`<path>.v1` to the version before this one), on disk now.
fn downgrade_copies(path: &std::path::Path) -> Vec<std::path::PathBuf> {
    (1..crypto::ARCHIVE_VERSION)
        .map(|v| {
            let mut copy = path.as_os_str().to_owned();
            copy.push(format!(".v{v}"));
            std::path::PathBuf::from(copy)
        })
        .filter(|copy| copy.exists())
        .collect()
}

/// Remove those copies: they hold every message from before the update, which
/// a clear, a delete, a timer or a purge must not leave behind (R2-04).
fn remove_downgrade_copies(path: &std::path::Path) -> Result<(), String> {
    for copy in downgrade_copies(path) {
        std::fs::remove_file(&copy).map_err(|e| {
            format!(
                "Failed to delete the copy kept for an older VoIPC ({}): {e}",
                copy.display()
            )
        })?;
    }
    Ok(())
}

/// The history file and its copies for an older VoIPC, gone from disk.
fn delete_history_files(path: &std::path::Path) -> Result<(), String> {
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| format!("Failed to delete file: {e}"))?;
    }
    remove_downgrade_copies(path)
}

/// Delete the chat history file from disk and reset all in-memory state.
#[tauri::command]
pub async fn delete_chat_history(state: State<'_, AppState>) -> Result<String, String> {
    let mut chat = state.chat.write().await;
    let path = chat.file_path.clone();

    delete_history_files(&path)?;

    // Reset in-memory state
    chat.archive = ChatArchive::default();
    chat.sealing_key = None;
    chat.salt = [0u8; 32];
    chat.dirty = false;

    // Clear the configured path so user is prompted fresh
    {
        let mut config = state.config();
        config.chat_history_path = None;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }

    Ok(path.to_string_lossy().to_string())
}

/// Check whether a valid VoIPC chat history file exists in a given directory.
/// Does NOT modify any state.
#[tauri::command]
pub async fn check_path_status(directory: String) -> Result<SetPathResult, String> {
    refuse_remote_path(&directory)?;
    let dir_path = std::path::PathBuf::from(&directory);
    if !dir_path.is_dir() {
        return Err("Not a valid directory".into());
    }
    let full_path = dir_path.join("chat_history.bin");
    let full_path_str = full_path.to_string_lossy().to_string();

    let file_exists = existing_history(&full_path)?;

    Ok(SetPathResult {
        full_path: full_path_str,
        file_exists,
    })
}

/// Whether a history this version opens is at `path`; a newer or unreadable
/// one is an error, never taken for "nothing there".
fn existing_history(path: &std::path::Path) -> Result<bool, String> {
    match crypto::file_kind(path) {
        crypto::FileKind::Missing => Ok(false),
        crypto::FileKind::Ours(_) => Ok(true),
        crypto::FileKind::Newer => Err("The chat history there was saved by a newer VoIPC. Update VoIPC, or choose a different directory.".into()),
        crypto::FileKind::Unreadable => Err("A file named chat_history.bin exists at this location but is not a valid VoIPC chat history file. Please choose a different directory.".into()),
    }
}

/// Rename the history file out of the way (`chat_history.bin.old-<unix>`),
/// for one this version cannot open: it stays on disk, for a newer VoIPC or
/// for the person to keep, and a new history can be made in its place.
#[tauri::command]
pub async fn move_chat_history_aside(state: State<'_, AppState>) -> Result<String, String> {
    let chat = state.chat.read().await;
    let path = chat.file_path.clone();
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut aside = path.clone().into_os_string();
    aside.push(format!(".old-{secs}"));
    std::fs::rename(&path, &aside).map_err(|e| format!("Could not move the file: {e}"))?;
    Ok(std::path::PathBuf::from(aside)
        .to_string_lossy()
        .to_string())
}

/// Decrypt an existing chat history file with the given password.
/// Returns the full archive so the frontend can populate its stores.
#[tauri::command]
pub async fn unlock_chat_history(
    state: State<'_, AppState>,
    password: String,
) -> Result<ChatArchivePayload, String> {
    let mut chat = state.chat.write().await;

    // Off the async runtime: the key derivation is 600k PBKDF2 rounds, about
    // half a second of CPU that would stall everything else on that worker
    let path = chat.file_path.clone();
    let (mut archive, salt, key) = tokio::task::spawn_blocking(move || {
        let data = std::fs::read(&path).map_err(|e| format!("failed to read file: {e}"))?;
        let (archive, salt, key, version) =
            crypto::decrypt_archive(&data, &password).map_err(|e| e.to_string())?;
        // An older format is rewritten as this one on the next save. Once, a
        // copy of the old file is kept beside it: an older VoIPC cannot read
        // the new one (and before 1.0 would have offered to create over it).
        if version < crypto::ARCHIVE_VERSION {
            let mut copy = path.clone().into_os_string();
            copy.push(format!(".v{version}"));
            if !std::path::Path::new(&copy).exists() {
                crate::config::write_atomic(std::path::Path::new(&copy), &data)
                    .map_err(|e| format!("could not keep a copy of the older history file: {e}"))?;
            }
        }
        Ok::<_, String>((archive, salt, key))
    })
    .await
    .map_err(|e| e.to_string())??;
    // A message whose timer ran out while the app was closed is not shown and
    // not kept: the deadline was stamped when it arrived, so it does not matter
    // that nothing was running when it came due.
    let now = crypto::now_ms();
    let gone = crypto::drop_expired(&mut archive.channels, now)
        + crypto::drop_expired(&mut archive.dms, now);
    if gone > 0 {
        tracing::info!(gone, "dropped messages whose destruction timer had passed");
    }

    let payload = ChatArchivePayload::from(&archive);

    // A device remembered before the vault was opened (this session) joins
    // the ones on disk instead of being dropped.
    let fresh = std::mem::take(&mut chat.archive.devices);
    let added = !fresh.is_empty();
    for d in fresh {
        archive
            .devices
            .retain(|k| !(k.relay_id == d.relay_id && k.name == d.name));
        archive.devices.push(d);
    }
    chat.archive = archive;
    chat.salt = salt;
    chat.sealing_key = Some(key);
    chat.dirty = added;

    Ok(payload)
}

/// Create a new encrypted chat history file with the given password.
#[tauri::command]
pub async fn create_chat_history(
    state: State<'_, AppState>,
    password: String,
) -> Result<(), String> {
    let mut chat = state.chat.write().await;
    // Never over a file: one this version cannot open is moved aside first
    // (`move_chat_history_aside`), one it can is unlocked or deleted.
    if chat.file_path.exists() {
        return Err(
            "A chat history file is already there. Unlock it, or move it aside first.".into(),
        );
    }

    let salt = crypto::generate_salt();
    // The same derivation as unlocking, and off the runtime for the same reason
    let key = tokio::task::spawn_blocking(move || crypto::derive_key(&password, &salt))
        .await
        .map_err(|e| e.to_string())?;
    // Devices remembered while the vault was off are kept from now on.
    let archive = ChatArchive {
        devices: std::mem::take(&mut chat.archive.devices),
        ..ChatArchive::default()
    };

    // Write the initial (empty) encrypted file
    let file_data = crypto::encrypt_archive(&archive, &key, &salt).map_err(|e| e.to_string())?;

    if let Some(parent) = chat.file_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("failed to create data dir: {e}"))?;
    }
    crate::config::write_atomic(&chat.file_path, &file_data)
        .map_err(|e| format!("failed to write file: {e}"))?;

    chat.archive = archive;
    chat.salt = salt;
    chat.sealing_key = Some(key);
    chat.dirty = false;

    Ok(())
}

/// Save chat messages from the frontend stores into the encrypted archive.
/// The actual disk write is handled by the background flush task.
#[tauri::command]
pub async fn save_chat_messages(
    state: State<'_, AppState>,
    channel_messages: HashMap<String, Vec<ChatMessage>>,
    dm_messages: HashMap<String, Vec<ChatMessage>>,
    // Chat key → newest deleted timestamp. What keeps a cleared channel from
    // filling back up the next time a member offers their history.
    cleared: Option<HashMap<String, u64>>,
    // The last `log-read-upto` the front end had filed when it took these: the log's
    // cursors up to that read go to disk with them, never ahead of them.
    read_upto: Option<u64>,
) -> Result<(), String> {
    let mut chat = state.chat.write().await;

    // If no encryption key is set (user skipped password), do nothing
    if chat.sealing_key.is_none() {
        return Ok(());
    }

    chat.archive.channels = channel_messages;
    chat.archive.dms = dm_messages;
    if let Some(cleared) = cleared {
        chat.archive.cleared = cleared;
    }
    if let Some(upto) = read_upto {
        chat.commit_reads(upto);
    }
    // Whatever the front end handed us, nothing already past its destruction
    // deadline is written to disk. The sweep on screen and this one are the
    // same rule applied to the two copies.
    let now = crypto::now_ms();
    crypto::drop_expired(&mut chat.archive.channels, now);
    crypto::drop_expired(&mut chat.archive.dms, now);
    chat.dirty = true;

    Ok(())
}

/// Clear all chat history: empties the archive and re-encrypts the file.
/// With chat history off nothing of a read is kept here, so its cursors go to disk as it
/// is filed (`log-read-upto`): what was read is not read back at the next start.
#[tauri::command]
pub async fn log_read_saved(state: State<'_, AppState>, upto: u64) -> Result<(), String> {
    let mut chat = state.chat.write().await;
    if chat.commit_reads(upto) && chat.sealing_key.is_some() {
        chat.dirty = true;
    }
    Ok(())
}

#[tauri::command]
pub async fn clear_chat_history(state: State<'_, AppState>) -> Result<(), String> {
    let mut chat = state.chat.write().await;

    // The watermarks survive: "I deleted this" is exactly what must not be
    // forgotten when the messages go. The frontend rewrites them on its next
    // save with the timestamps it just cleared.
    chat.archive = ChatArchive {
        cleared: std::mem::take(&mut chat.archive.cleared),
        // Not chat: the devices relays remember are how this one signs in.
        devices: std::mem::take(&mut chat.archive.devices),
        // What was read stays read: cleared chat is not fetched back from the log.
        cursors: std::mem::take(&mut chat.archive.cursors),
        ..ChatArchive::default()
    };

    // If we have an encryption key, write the empty archive to disk immediately
    if let Some(ref key) = chat.sealing_key {
        let file_data =
            crypto::encrypt_archive(&chat.archive, key, &chat.salt).map_err(|e| e.to_string())?;
        crate::config::write_atomic(&chat.file_path, &file_data)
            .map_err(|e| format!("failed to write file: {e}"))?;
    }
    // The copy an update kept holds what was just cleared, under the old format
    remove_downgrade_copies(&chat.file_path)?;

    chat.dirty = false;
    Ok(())
}

/// Flush dirty chat state to disk. Called by the background task and on exit.
pub async fn flush_chat_to_disk(state: &AppState) {
    let mut chat = state.chat.write().await;
    if !chat.dirty {
        return;
    }
    if let Some(ref key) = chat.sealing_key {
        match crypto::encrypt_archive(&chat.archive, key, &chat.salt) {
            Ok(file_data) => {
                if let Err(e) = crate::config::write_atomic(&chat.file_path, &file_data) {
                    tracing::error!("failed to flush chat history: {e}");
                } else {
                    chat.dirty = false;
                }
            }
            Err(e) => {
                tracing::error!("failed to encrypt chat archive: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests;
