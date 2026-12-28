//! `voipc_profiles` (1.9): how a member chooses to be shown, the server's own profile in `voipc_meta`,
//! and the display-name rule the writes check.

use super::Relay;
use anyhow::Result;
use l4f_accounts::model::{AccountId, User};
use l4f_accounts::scope;
use l4f_accounts::store::Store;
use sha2::{Digest, Sha256};
use voipc_protocol::names::bad_name_char;
use voipc_protocol::names::draws_nothing;
use voipc_protocol::types::{ProfileInfo, MAX_DISPLAY_NAME_CHARS};

type Row = (Vec<u8>, Option<String>, Option<Vec<u8>>);
pub const SRV_NAME: &str = "srv_name";
pub const SRV_DESCRIPTION: &str = "srv_description";
const SRV_ICON: &str = "srv_icon";
pub const SRV_ICON_HASH: &str = "srv_icon_hash";

impl Relay {
    /// Everyone asked about is answered, so nobody asks again, and an account that
    /// does not exist reads the same as one with no profile.
    pub async fn profiles(&self, accounts: &[[u8; 16]]) -> Result<Vec<ProfileInfo>> {
        if accounts.is_empty() {
            return Ok(Vec::new());
        }
        let marks: Vec<String> = (1..=accounts.len()).map(|i| format!("${i}")).collect();
        let sql = format!(
            "SELECT account, display_name, picture_hash FROM voipc_profiles WHERE account IN ({})",
            marks.join(", ")
        );
        let rows: Vec<Row> = db!(self.store(), pool => {
            // Numbered marks and nothing a client said
            let mut q = sqlx::query_as(sqlx::AssertSqlSafe(sql.clone()));
            for a in accounts {
                q = q.bind(&a[..]);
            }
            q.fetch_all(pool).await?
        });
        Ok(accounts
            .iter()
            .map(|a| {
                let row = rows.iter().find(|r| r.0 == a[..]);
                ProfileInfo {
                    account: *a,
                    name: row.and_then(|r| r.1.clone()),
                    picture: row
                        .and_then(|r| r.2.as_deref())
                        .and_then(|h| h.try_into().ok()),
                }
            })
            .collect())
    }

    pub async fn profile_name_put(&self, account: AccountId, name: Option<&str>) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query(
                "INSERT INTO voipc_profiles (account, display_name) VALUES ($1, $2) \
                 ON CONFLICT (account) DO UPDATE SET display_name = excluded.display_name",
            )
            .bind(&account.0[..])
            .bind(name)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    pub async fn profile_picture_put(
        &self,
        account: AccountId,
        image: Option<&[u8]>,
    ) -> Result<()> {
        let hash = image.map(|i| Sha256::digest(i).to_vec());
        db!(self.store(), pool => {
            sqlx::query(
                "INSERT INTO voipc_profiles (account, picture_hash, picture) VALUES ($1, $2, $3) \
                 ON CONFLICT (account) DO UPDATE SET picture_hash = excluded.picture_hash, \
                 picture = excluded.picture",
            )
            .bind(&account.0[..])
            .bind(hash.as_deref())
            .bind(image)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// A profile picture by its hash, or the server's icon.
    pub async fn profile_picture(&self, hash: &[u8; 32]) -> Result<Option<Vec<u8>>> {
        let image: Option<Option<Vec<u8>>> = db!(self.store(), pool => {
            sqlx::query_scalar("SELECT picture FROM voipc_profiles WHERE picture_hash = $1 LIMIT 1")
                .bind(&hash[..])
                .fetch_optional(pool)
                .await?
        });
        if let Some(image) = image.flatten() {
            return Ok(Some(image));
        }
        if self.meta_of(SRV_ICON_HASH).await?.as_deref() == Some(&hash[..]) {
            return self.meta_of(SRV_ICON).await;
        }
        Ok(None)
    }

    pub async fn meta_of(&self, k: &str) -> Result<Option<Vec<u8>>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar("SELECT v FROM voipc_meta WHERE k = $1")
                .bind(k)
                .fetch_optional(pool)
                .await?
        }))
    }

    /// Writes `v`, or deletes the row.
    async fn meta_put(&self, k: &str, v: Option<&[u8]>) -> Result<()> {
        db!(self.store(), pool => {
            match v {
                Some(v) => {
                    sqlx::query(
                        "INSERT INTO voipc_meta (k, v) VALUES ($1, $2) \
                         ON CONFLICT (k) DO UPDATE SET v = excluded.v",
                    )
                    .bind(k)
                    .bind(v)
                    .execute(pool)
                    .await?;
                }
                None => {
                    sqlx::query("DELETE FROM voipc_meta WHERE k = $1")
                        .bind(k)
                        .execute(pool)
                        .await?;
                }
            }
        });
        Ok(())
    }

    pub async fn server_profile_put(&self, name: &str, description: &str) -> Result<()> {
        self.meta_put(SRV_NAME, Some(name.as_bytes())).await?;
        self.meta_put(SRV_DESCRIPTION, Some(description.as_bytes()))
            .await
    }

    pub async fn server_icon_put(&self, image: Option<&[u8]>) -> Result<()> {
        let hash = image.map(|i| Sha256::digest(i).to_vec());
        self.meta_put(SRV_ICON, image).await?;
        self.meta_put(SRV_ICON_HASH, hash.as_deref()).await
    }

    /// The name to keep, `None` to clear it, or why not.
    pub async fn display_name_ok(&self, user: &User, name: &str) -> Result<Option<String>, String> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(None);
        }
        if name.chars().count() > MAX_DISPLAY_NAME_CHARS {
            return Err(format!("Keep it to {MAX_DISPLAY_NAME_CHARS} characters."));
        }
        if name.chars().any(refused_in_a_display_name) || scope::clean_display_name(name).is_err() {
            return Err("That name has characters that cannot be shown.".into());
        }
        // It stands next to the real `@name`, and these would pass for one
        let bare: String = name.chars().filter(|c| !draws_nothing(*c)).collect();
        let bare = bare.trim();
        if bare
            .chars()
            .any(|c| matches!(c, '@' | '\u{ff20}' | '\u{fe6b}'))
            || has_tag_tail(bare)
        {
            return Err("A display name cannot hold an @ or end in a #tag.".into());
        }
        for shape in passes_for(bare) {
            if shape.eq_ignore_ascii_case(&user.username) {
                continue;
            }
            if super::placeholder::kept_for_the_move(&shape) {
                return Err(super::placeholder::KEPT_FOR_THE_MOVE.into());
            }
            if speaks_for_the_server(&shape) {
                return Err(KEPT_FOR_THE_SERVER.into());
            }
            if self.is_account_name(&shape).await.unwrap_or(true) {
                return Err("That is another account's name.".into());
            }
        }
        Ok(Some(name.to_string()))
    }
}

/// `bad_name_char`, but for what joins an emoji or spells a word in some scripts:
/// those are read without when comparing (`draws_nothing`), and refused nowhere else
/// a display name goes.
fn refused_in_a_display_name(c: char) -> bool {
    bad_name_char(c) && !matches!(c, '\u{200c}' | '\u{200d}')
}

/// Ends like `#1234`, in full width too.
fn has_tag_tail(name: &str) -> bool {
    let tail: Vec<char> = name.chars().rev().take(5).collect();
    tail.len() == 5
        && matches!(tail[4], '#' | '\u{ff03}' | '\u{fe5f}')
        && tail[..4].iter().all(|c| c.is_numeric())
}

/// The names `name` would pass for, itself first: as its look-alikes in ASCII spell it, and
/// each of the two read at a glance, without the dots and marks around it and with a capital
/// `I` as the `l` it is drawn like. (A digit for a letter is not among them: `a1ice` is a name
/// of its own, the owner's choice.)
pub fn passes_for(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for shape in std::iter::once(name.to_string()).chain(ascii_look_alike(name)) {
        let bare = shape.trim_matches(|c: char| !c.is_alphanumeric());
        for shape in [shape.clone(), bare.to_string(), bare.replace('I', "l")] {
            if !out.contains(&shape) {
                out.push(shape);
            }
        }
    }
    out
}

/// What `speaks_for_the_server` answers with.
pub const KEPT_FOR_THE_SERVER: &str = "That name is kept: it would pass for this server's staff.";

/// Whether `name` is one people trust without asking who has it. No account may have these
/// (l4f's `RESERVED`), so neither may a display name or a guest; the rest of l4f's list is a
/// website's words, which mean nothing here.
pub fn speaks_for_the_server(name: &str) -> bool {
    const STAFF: [&str; 9] = [
        "admin",
        "administrator",
        "mod",
        "moderator",
        "root",
        "security",
        "staff",
        "support",
        "system",
    ];
    // As l4f folds a reserved name: `adm1n`, `m0d` and `mod_` read as one
    let folded = |name: &str| -> String {
        let letters = name.chars().filter(|c| c.is_alphanumeric());
        letters
            .map(|c| match c.to_ascii_lowercase() {
                '1' | 'i' => 'l',
                '0' => 'o',
                c => c,
            })
            .collect()
    };
    let name = folded(name);
    STAFF.iter().any(|word| folded(word) == name)
}

/// The ASCII name `name` would pass for: each character outside ASCII
/// replaced by its look-alike (UTS #39 confusables), or `None` when `name` is
/// ASCII already or holds a character with no ASCII look-alike (`ü` stays
/// `ü`, so "Jürgen" passes for nobody's account).
pub fn ascii_look_alike(name: &str) -> Option<String> {
    if name.is_ascii() {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        let like: String = unicode_security::skeleton(c.encode_utf8(&mut [0; 4])).collect();
        if !like.is_ascii() {
            return None;
        }
        out.push_str(&like);
    }
    Some(out)
}
