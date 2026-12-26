//! An account's history: the rows of l4f's audit table (`acct_audit`) the admin panel shows.

use super::Relay;
use anyhow::Result;
use l4f_accounts::model::AccountId;
use l4f_accounts::store::Store;

/// What admins and the account did to its access, not every sign-in.
const SHOWN: &[&str] = &[
    "account_delete",
    "devkey_add",
    "devkey_revoke",
    "disable",
    "enable",
    "invite_create",
    "invite_revoke",
    "invite_link_new",
    "invite_link_revoke",
    "invite_link_used",
    "password_change",
    "profile_reset",
    "recovery_new",
    "register",
    "rename",
    "role_grant",
    "role_revoke",
    "totp_off",
    "totp_on",
    "totp_reset",
];

/// The newest of them an admin is shown.
const ROWS: i64 = 100;

/// One row: what happened, who did it (None: the server's shell, or nobody), and when.
pub struct Row {
    pub event: String,
    pub actor: Option<AccountId>,
    pub detail: String,
    pub at: i64,
}

impl Relay {
    /// Newest first. Asked of the table by event: among the newest rows of any kind, a month of
    /// sign-ins left none of these.
    pub async fn history(&self, account: AccountId) -> Result<Vec<Row>> {
        let marks: Vec<String> = (3..3 + SHOWN.len()).map(|i| format!("${i}")).collect();
        let sql = format!(
            "SELECT event, actor_id, detail, at FROM acct_audit
             WHERE user_id = $1 AND event IN ({}) ORDER BY at DESC, id DESC LIMIT $2",
            marks.join(", ")
        );
        let rows: Vec<(String, Option<Vec<u8>>, String, i64)> = db!(self.store(), pool => {
            // Numbered marks and nothing a client said
            let mut q = sqlx::query_as(sqlx::AssertSqlSafe(sql.clone()))
                .bind(&account.0[..])
                .bind(ROWS);
            for event in SHOWN {
                q = q.bind(*event);
            }
            q.fetch_all(pool).await?
        });
        Ok(rows
            .into_iter()
            .map(|(event, actor, detail, at)| Row {
                event,
                actor: actor.and_then(|a| a.try_into().ok()).map(AccountId),
                detail,
                at,
            })
            .collect())
    }
}
