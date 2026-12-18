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
