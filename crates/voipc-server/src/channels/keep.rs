//! channels.json kept up with what is changed in the app: the server reads that file at its
//! start and never again, so a change that is not in it is gone with the next restart.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{ensure, Context};
use tokio::sync::Mutex;

use super::{atomic_rewrite, validate_entries, ChannelEntry};

/// The channels.json this server started from.
pub struct ChannelsFile {
    path: PathBuf,
    /// Its channels by `log_conv`, as this server last read or wrote them. Only what differs from
    /// that is written, so what the operator typed there for the next start stays. Held through
    /// each write: one at a time.
    said: Arc<Mutex<HashMap<String, ChannelEntry>>>,
}

impl ChannelsFile {
    /// `channels`: the file's, as the state holds them now.
    pub fn new(path: PathBuf, channels: impl Iterator<Item = ChannelEntry>) -> Self {
        let said = channels.map(|c| (c.log_conv(), c)).collect();
        Self {
            path,
            said: Arc::new(Mutex::new(said)),
        }
    }

    /// Writes what was changed on one of the file's channels into it. `now` is read when its
    /// turn comes, so that of two changes at once the later one is what stays.
    pub async fn keep(
        &self,
        now: impl Future<Output = Option<ChannelEntry>>,
    ) -> anyhow::Result<()> {
        let mut said = self.said.clone().lock_owned().await;
        let Some(now) = now.await else {
            return Ok(());
        };
        let path = self.path.clone();
        // The turn goes along: a session that ends here drops this wait, not the write
        tokio::task::spawn_blocking(move || {
            let was = said
                .get_mut(&now.log_conv())
                .context("the server did not read it from there")?;
            write_back(&path, was, now)
        })
        .await?
        .with_context(|| format!("writing {}", self.path.display()))
    }
}

fn write_back(path: &Path, was: &mut ChannelEntry, now: ChannelEntry) -> anyhow::Result<()> {
    // A link stays one: the rename would put a copy in its place, and the operator go on
    // editing a file nobody reads
    let path = path.canonicalize()?;
    let mut entries: Vec<ChannelEntry> = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    let entry = entries
        .iter_mut()
        .find(|e| e.log_conv() == now.log_conv())
        .context("the channel is not in it any more")?;
    // One the operator typed since the start: theirs, and hashed by the next one
    let typed = entry.password.is_some();
    let new_password = now.password_hash != was.password_hash;
    if new_password && !typed {
        entry.password_hash.clone_from(&now.password_hash);
    }
    if carry(entry, was, &now) || (new_password && !typed) {
        // The rename would get past it
        ensure!(
            !std::fs::metadata(&path)?.permissions().readonly(),
            "it is read-only"
        );
        validate_entries(&entries)?;
        atomic_rewrite(&path, &entries)?;
    }
    *was = now;
    ensure!(
        !(new_password && typed),
        "a password typed there since the start goes first"
    );
    Ok(())
}

/// Puts on `entry` what the app can change and `now` has otherwise than `was`; its password
/// apart. Whether there was any.
fn carry(entry: &mut ChannelEntry, was: &ChannelEntry, now: &ChannelEntry) -> bool {
    let mut any = false;
    macro_rules! each {
        ($($field:ident)*) => {$(
            if now.$field != was.$field {
                entry.$field = now.$field;
                any = true;
            }
        )*};
    }
    each!(proximity hidden anonymous screen_share cameras hide_members routed);
    each!(message_ttl_secs announce slow_mode_secs nsfw);
    any
}

#[cfg(test)]
mod tests;
