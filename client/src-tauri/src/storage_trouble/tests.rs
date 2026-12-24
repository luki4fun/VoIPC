use super::*;

#[test]
fn trouble_is_news_once_and_its_end_is_too() {
    let known = Mutex::new(None);
    let full = Trouble {
        history: Some("the disk is full (/x/chat_history.bin)".into()),
        ..Trouble::default()
    };
    assert!(news(&known, Trouble::default()).is_none(), "all is well");
    assert_eq!(news(&known, full.clone()), Some(full.clone()));
    assert!(news(&known, full).is_none(), "still full, five seconds on");
    assert_eq!(
        news(&known, Trouble::default()),
        Some(Trouble::default()),
        "written again"
    );
}

#[test]
fn a_folder_that_went_away_is_named_in_plain_words() {
    let path = std::env::temp_dir()
        .join(format!("voipc-gone-{}", std::process::id()))
        .join("chat_history.bin");
    let e = crate::config::write_atomic(&path, b"x").unwrap_err();
    assert_eq!(
        why(&e, &path),
        format!("that folder is not there ({})", path.display())
    );
}
