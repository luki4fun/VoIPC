use super::*;

/// R2-04: deleting or clearing the history takes the copies an update
/// kept for an older VoIPC with it, and nothing else beside it.
#[test]
fn the_copies_kept_for_an_older_voipc_go_with_the_history() {
    let dir = std::env::temp_dir().join(format!("voipc-r204-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("chat_history.bin");
    let named = |suffix: &str| dir.join(format!("chat_history.bin{suffix}"));
    let copies = [".v1", ".v4", ".v5", ".v6", ".v7"].map(named);
    // Not ours to remove: a file moved aside for a newer VoIPC, a
    // version that is no older one's, and another name
    let others = [".old-1700000000", ".v8", ".v0", ".v5.tmp"].map(named);
    let write_all = || {
        for f in copies.iter().chain(&others).chain([&path]) {
            std::fs::write(f, b"x").unwrap();
        }
    };
    write_all();
    assert_eq!(downgrade_copies(&path).len(), copies.len());
    // Clear: the file stays (rewritten empty), the copies go
    remove_downgrade_copies(&path).unwrap();
    assert!(path.exists());
    assert!(copies.iter().all(|c| !c.exists()));
    assert!(others.iter().all(|o| o.exists()));
    // Delete: the file and the copies
    write_all();
    delete_history_files(&path).unwrap();
    assert!(!path.exists());
    assert!(copies.iter().all(|c| !c.exists()));
    assert!(others.iter().all(|o| o.exists()));
    // Nothing there: nothing to do
    delete_history_files(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// CONN-11: a disk that takes nothing is told to whoever asked, and what was not written goes
/// with the next try.
#[tokio::test]
async fn a_history_that_cannot_be_written_says_so_and_is_written_once_it_can_be() {
    let dir = std::env::temp_dir().join(format!("voipc-conn11-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state = AppState::new();
    {
        let mut chat = state.chat.write().await;
        chat.salt = [7; 32];
        chat.sealing_key = Some(crypto::derive_key("a password", &chat.salt));
        chat.file_path = dir.join("chat_history.bin");
        chat.dirty = true;
    }
    let why = flush_chat_to_disk(&state).await.unwrap_err();
    assert!(why.starts_with("that folder is not there ("), "{why}");
    assert!(flush_chat_to_disk(&state).await.is_err(), "still");

    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(flush_chat_to_disk(&state).await, Ok(()));
    assert!(dir.join("chat_history.bin").exists());
    assert!(!state.chat.read().await.dirty);
    std::fs::remove_dir_all(&dir).unwrap();
}
