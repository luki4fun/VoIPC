use super::*;
use crate::channels::load_and_prepare_channels;

/// A channels.json of its own, in a folder of its own that goes with it.
struct Dir(PathBuf);

impl Dir {
    fn new(json: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("voipc-keep-{:08x}", rand::random::<u32>()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("channels.json"), json).unwrap();
        Self(dir)
    }
    fn path(&self) -> PathBuf {
        self.0.join("channels.json")
    }
    /// The file as a start reads it, and what `keep` writes to from then on.
    fn start(&self) -> (Vec<ChannelEntry>, ChannelsFile) {
        let entries = load_and_prepare_channels(&self.path()).unwrap();
        let file = ChannelsFile::new(self.path(), entries.iter().cloned());
        (entries, file)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn keep(file: &ChannelsFile, now: &ChannelEntry) -> anyhow::Result<()> {
    file.keep(std::future::ready(Some(now.clone()))).await
}

#[tokio::test]
async fn a_change_goes_into_the_file_and_all_else_in_it_stays() {
    let dir = Dir::new(
        r#"[{"name": "staff", "of_a_newer_version": [1, 2]},
            {"name": "stage", "proximity": "3d", "slow_mode_secs": 5}]"#,
    );
    let (entries, file) = dir.start();
    // The operator, for the next start
    std::fs::write(
        dir.path(),
        r#"[{"name": "staff", "description": "ours", "max_users": 9, "nsfw": true, "of_a_newer_version": [1, 2]},
            {"name": "stage", "proximity": "3d", "slow_mode_secs": 5, "password": "typed"},
            {"name": "new"}]"#,
    )
    .unwrap();
    let mut now = entries[0].clone();
    now.password_hash = Some(crate::channels::hash_password("secret").unwrap());
    now.hidden = true;
    keep(&file, &now).await.unwrap();

    let read: Vec<ChannelEntry> =
        serde_json::from_str(&std::fs::read_to_string(dir.path()).unwrap()).unwrap();
    let staff = &read[0];
    assert_eq!(staff.password_hash, now.password_hash);
    assert!(staff.hidden);
    assert_eq!(
        (staff.description.as_str(), staff.max_users, staff.nsfw),
        ("ours", 9, true),
        "what the operator changed stays"
    );
    assert_eq!(staff.extra["of_a_newer_version"], serde_json::json!([1, 2]));
    assert_eq!(read[1].password.as_deref(), Some("typed"));
    assert_eq!(
        read[1].proximity,
        voipc_protocol::types::ProximityMode::ThreeD
    );
    assert_eq!((read.len(), read[2].name.as_str()), (3, "new"));

    // And off again
    now.password_hash = None;
    keep(&file, &now).await.unwrap();
    let (again, _) = dir.start();
    assert_eq!(again[0].password_hash, None);
    assert!(again[0].hidden);
}

#[tokio::test]
async fn a_password_typed_into_the_file_since_the_start_goes_first() {
    let dir = Dir::new(r#"[{"name": "staff"}]"#);
    let (entries, file) = dir.start();
    std::fs::write(dir.path(), r#"[{"name": "staff", "password": "typed"}]"#).unwrap();
    let mut now = entries[0].clone();
    now.password_hash = Some(crate::channels::hash_password("in the app").unwrap());
    now.announce = false;
    now.hidden = true;
    keep(&file, &now)
        .await
        .expect_err("the password in the app is not the next start's");
    let (again, _) = dir.start();
    let hash = again[0].password_hash.as_deref().unwrap();
    assert!(crate::channels::verify_password("typed", hash));
    assert!(again[0].hidden, "the rest is kept");
}

#[tokio::test]
async fn what_could_not_be_written_is_said_and_goes_with_the_next_change() {
    let dir = Dir::new(r#"[{"name": "staff"}]"#);
    let (entries, file) = dir.start();
    let before = std::fs::read(dir.path()).unwrap();
    let read_only = |yes| {
        let mut p = std::fs::metadata(dir.path()).unwrap().permissions();
        p.set_readonly(yes);
        std::fs::set_permissions(dir.path(), p).unwrap();
    };
    read_only(true);
    let mut now = entries[0].clone();
    now.hidden = true;
    let why = keep(&file, &now).await.unwrap_err();
    assert!(format!("{why:#}").contains("read-only"), "{why:#}");
    assert_eq!(std::fs::read(dir.path()).unwrap(), before);
    read_only(false);
    now.nsfw = true;
    keep(&file, &now).await.unwrap();
    let (again, _) = dir.start();
    assert!(again[0].hidden && again[0].nsfw);

    // Taken out of the file, broken by hand, gone
    for left in [Some(r#"[{"name": "other"}]"#), Some("[{"), None] {
        match left {
            Some(text) => std::fs::write(dir.path(), text).unwrap(),
            None => std::fs::remove_file(dir.path()).unwrap(),
        }
        now.hidden = !now.hidden;
        keep(&file, &now).await.unwrap_err();
        let found = std::fs::read_to_string(dir.path()).ok();
        assert_eq!(found.as_deref(), left, "left as it was");
    }
}

/// A channels.json kept elsewhere and linked here: a copy in the link's place would be read by
/// the next start, and the operator go on editing one that is not.
#[cfg(unix)]
#[tokio::test]
async fn a_link_stays_a_link() {
    let dir = Dir::new(r#"[{"name": "staff"}]"#);
    let link = dir.0.join("link.json");
    std::os::unix::fs::symlink(dir.path(), &link).unwrap();
    let entries = load_and_prepare_channels(&link).unwrap();
    let file = ChannelsFile::new(link.clone(), entries.iter().cloned());
    let mut now = entries[0].clone();
    now.hidden = true;
    keep(&file, &now).await.unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(dir.start().0[0].hidden);
}
