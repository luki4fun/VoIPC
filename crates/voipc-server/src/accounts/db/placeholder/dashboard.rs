//! The move dashboard: the accounts the move made (filtered, in pages), its status counts, and
//! the power still waiting.

use super::*;

/// `MoveAccounts`' statements for one filter: a constant, no client text. `!` escapes, as l4f's
/// own search has it.
macro_rules! accounts_query {
    ($filter:literal) => {
        (
            concat!(
                "SELECT u.id, u.username, u.totp_enc IS NOT NULL, CAST(u.created_at AS BIGINT),
                        CAST(p.dc_id AS BIGINT), p.banned, CAST(p.claimed_at AS BIGINT),
                        CAST(p.imported_at AS BIGINT)
                 FROM acct_users u LEFT JOIN voipc_placeholders p ON p.account = u.id
                 WHERE u.username LIKE $1 ESCAPE '!' ",
                $filter,
                " ORDER BY u.created_at DESC, u.id LIMIT $2 OFFSET $3"
            ),
            concat!(
                "SELECT CAST(COUNT(*) AS BIGINT)
                 FROM acct_users u LEFT JOIN voipc_placeholders p ON p.account = u.id
                 WHERE u.username LIKE $1 ESCAPE '!' ",
                $filter
            ),
        )
    };
}

/// Rows of `PowerWaiting` a page holds.
const POWER_PAGE: i64 = 50;
/// Rows of `MoveAccounts` a page holds.
const ACCOUNTS_PAGE: i64 = 50;
/// Runs `MoveStatus` tells of, the newest.
const RUNS_SHOWN: i64 = 50;
type WaitRow = (Vec<u8>, String, Vec<u8>, i64);
/// (id, name, codes on, created, Discord's id, banned, claimed, imported)
type AccountRow = (
    Vec<u8>,
    String,
    bool,
    i64,
    Option<i64>,
    Option<bool>,
    Option<i64>,
    Option<i64>,
);
/// (id, guild, by, started, finished, undone, accounts, groups, clearing)
type RunRow = (
    i64,
    i64,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    i64,
    i64,
    i64,
);

/// `%`, `_` and the escape itself are plain characters in a search box.
fn like_pattern(search: &str) -> String {
    let mut pattern = String::from("%");
    for c in search.trim().to_lowercase().chars() {
        if matches!(c, '!' | '%' | '_') {
            pattern.push('!');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// A page of one of `accounts_query!`'s pairs of statements, with the total.
async fn account_rows(
    relay: &Relay,
    (select, count): (&'static str, &'static str),
    search: &str,
    offset: u32,
) -> Result<(Vec<AccountRow>, i64)> {
    let like = like_pattern(search);
    Ok(db!(relay.store(), pool => {
        (
            sqlx::query_as(select)
                .bind(&like)
                .bind(ACCOUNTS_PAGE)
                .bind(i64::from(offset))
                .fetch_all(pool)
                .await?,
            sqlx::query_scalar(count).bind(&like).fetch_one(pool).await?,
        )
    }))
}

/// `AdminOp::MoveAccounts`: a Discord id goes only to `star`, and so does who was banned there,
/// by the mark and never by the name. `AdminUser` and its op stay as they are, which would need
/// a row for every older protocol.
pub(in super::super::super) async fn move_accounts(
    relay: &Relay,
    star: bool,
    search: String,
    offset: u32,
    filter: MoveFilter,
) -> Result<AccountReply> {
    let statements = match (filter, star) {
        (MoveFilter::Banned, false) => {
            return Ok(refused(
                "Admin",
                "Only an admin may see who was banned on Discord.",
            ));
        }
        (MoveFilter::All, true) => accounts_query!(""),
        (MoveFilter::All, false) => accounts_query!("AND (p.banned IS NULL OR p.banned = FALSE)"),
        (MoveFilter::Waiting, _) => {
            accounts_query!("AND p.claimed_at IS NULL AND p.banned = FALSE")
        }
        (MoveFilter::Claimed, _) => accounts_query!("AND p.claimed_at IS NOT NULL"),
        (MoveFilter::Banned, true) => accounts_query!("AND p.banned = TRUE"),
    };
    let (rows, total) = account_rows(relay, statements, &search, offset).await?;
    let wait = i64::from(relay.unclaimed_days).saturating_mul(86_400);
    let rows = rows
        .into_iter()
        .filter_map(
            |(id, name, totp, created_at, dc_id, banned, claimed, imported)| {
                let state = match (dc_id, banned, claimed) {
                    (None, _, _) => MoveState::NotImported,
                    (_, Some(true), _) => MoveState::Banned,
                    (_, _, Some(_)) => MoveState::Claimed,
                    _ => MoveState::Waiting,
                };
                let expires_at = match (state, imported) {
                    (MoveState::Waiting, Some(at)) if wait > 0 => at.saturating_add(wait),
                    _ => 0,
                };
                Some(MoveAccount {
                    user: AdminUser {
                        id: account_of(&id)?.0,
                        name,
                        totp,
                        created_at,
                    },
                    state,
                    dc_id: dc_id
                        .filter(|_| star)
                        .map(|d| d.to_string())
                        .unwrap_or_default(),
                    expires_at,
                })
            },
        )
        .collect();
    Ok(AccountReply::Admin(AdminReply::MoveAccounts {
        search,
        offset,
        filter,
        total: total.clamp(0, i64::from(u32::MAX)) as u32,
        rows,
    }))
}

/// `AdminOp::Users` past `*`: the list less those banned on Discord. What is typed looks at the
/// name only, as `move_accounts` does: this app asks that op, and only an older one asks this.
pub(in super::super::super) async fn users_page(
    relay: &Relay,
    search: String,
    offset: u32,
) -> Result<AccountReply> {
    let statements = accounts_query!("AND (p.banned IS NULL OR p.banned = FALSE)");
    let (rows, total) = account_rows(relay, statements, &search, offset).await?;
    Ok(AccountReply::Admin(AdminReply::Users {
        search,
        offset,
        total: total.clamp(0, i64::from(u32::MAX)) as u32,
        users: rows
            .into_iter()
            .filter_map(|(id, name, totp, created_at, ..)| {
                Some(AdminUser {
                    id: account_of(&id)?.0,
                    name,
                    totp,
                    created_at,
                })
            })
            .collect(),
    }))
}

/// `AdminOp::GroupMembers` past `*`: a banned row holds `user` and keeps its plain groups.
/// l4f has said the group exists and that this may be read.
pub(in super::super::super) async fn members_not_banned(
    relay: &Relay,
    group: &str,
    offset: u32,
) -> Result<(Vec<AdminUser>, i64)> {
    let group = group.trim().to_ascii_lowercase();
    let Some(role) = relay.store().role_by_name(&group).await? else {
        return Ok((Vec::new(), 0));
    };
    type MemberRow = (Vec<u8>, String, bool, i64);
    let (rows, total): (Vec<MemberRow>, i64) = db!(relay.store(), pool => {
        (
            sqlx::query_as(
                "SELECT u.id, u.username, u.totp_enc IS NOT NULL, CAST(u.created_at AS BIGINT)
                 FROM acct_users u
                 JOIN acct_user_roles ur ON ur.user_id = u.id
                 LEFT JOIN voipc_placeholders p ON p.account = u.id
                 WHERE ur.role_id = $1 AND (p.banned IS NULL OR p.banned = FALSE)
                 ORDER BY u.username LIMIT $2 OFFSET $3",
            )
            .bind(&role.id.0[..])
            .bind(ACCOUNTS_PAGE)
            .bind(i64::from(offset))
            .fetch_all(pool)
            .await?,
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT)
                 FROM acct_user_roles ur
                 LEFT JOIN voipc_placeholders p ON p.account = ur.user_id
                 WHERE ur.role_id = $1 AND (p.banned IS NULL OR p.banned = FALSE)",
            )
            .bind(&role.id.0[..])
            .fetch_one(pool)
            .await?,
        )
    });
    let users = rows
        .into_iter()
        .filter_map(|(id, name, totp, created_at)| {
            Some(AdminUser {
                id: account_of(&id)?.0,
                name,
                totp,
                created_at,
            })
        })
        .collect();
    Ok((users, total))
}

/// `AdminOp::MoveStatus`: what the dashboard shows, the newest runs first.
pub(in super::super::super) async fn move_status(relay: &Relay) -> Result<AccountReply> {
    let ((claimed, waiting, banned), power_waiting, excluded, runs): (
        (i64, i64, i64),
        i64,
        i64,
        Vec<RunRow>,
    ) = db!(relay.store(), pool => {
        (
            sqlx::query_as(
                "SELECT CAST(COALESCE(SUM(CASE WHEN claimed_at IS NOT NULL THEN 1 ELSE 0 END), 0) AS BIGINT),
                        CAST(COALESCE(SUM(CASE WHEN claimed_at IS NULL AND banned = FALSE THEN 1 ELSE 0 END), 0) AS BIGINT),
                        CAST(COALESCE(SUM(CASE WHEN claimed_at IS NULL AND banned = TRUE THEN 1 ELSE 0 END), 0) AS BIGINT)
                 FROM voipc_placeholders",
            )
            .fetch_one(pool)
            .await?,
            sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_power_waiting")
                .fetch_one(pool)
                .await?,
            sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_excluded")
                .fetch_one(pool)
                .await?,
            sqlx::query_as(
                "SELECT CAST(i.id AS BIGINT), CAST(i.guild_id AS BIGINT), i.by_name,
                        CAST(i.started_at AS BIGINT), CAST(i.finished_at AS BIGINT),
                        CAST(i.undone_at AS BIGINT),
                        CAST((SELECT COUNT(*) FROM voipc_placeholders p
                               WHERE p.import_id = i.id AND p.banned = FALSE) AS BIGINT),
                        CAST((SELECT COUNT(*) FROM voipc_import_groups g
                               WHERE g.import_id = i.id AND g.power = FALSE) AS BIGINT),
                        CAST(CASE WHEN i.undone_at IS NOT NULL
                                   AND (i.archive_done_at IS NULL
                                        OR EXISTS (SELECT 1 FROM voipc_import_items t WHERE t.import_id = i.id))
                             THEN 1 ELSE 0 END AS BIGINT)
                 FROM voipc_imports i ORDER BY i.id DESC LIMIT $1",
            )
            .bind(RUNS_SHOWN)
            .fetch_all(pool)
            .await?,
        )
    });
    let n = |v: i64| v.clamp(0, i64::from(u32::MAX)) as u32;
    Ok(AccountReply::Admin(AdminReply::MoveStatus {
        claimed: n(claimed),
        waiting: n(waiting),
        banned: n(banned),
        power_waiting: n(power_waiting),
        excluded: n(excluded),
        unclaimed_days: relay.unclaimed_days,
        runs: runs
            .into_iter()
            .map(
                |(
                    id,
                    guild,
                    by,
                    started_at,
                    finished_at,
                    undone_at,
                    accounts,
                    groups,
                    clearing,
                )| {
                    MoveRun {
                        id,
                        guild_id: guild.to_string(),
                        by,
                        started_at,
                        finished_at,
                        undone_at,
                        accounts: n(accounts),
                        groups: n(groups),
                        clearing: clearing != 0,
                    }
                },
            )
            .collect(),
    }))
}

/// `AdminOp::PowerWaiting`: who has opened their account first, then by name.
pub(in super::super::super) async fn waiting_page(
    relay: &Relay,
    offset: u32,
) -> Result<AccountReply> {
    let (rows, total): (Vec<WaitRow>, i64) = db!(relay.store(), pool => {
        (
            sqlx::query_as(
                "SELECT w.account, u.username, w.role,
                        CAST(CASE WHEN i.account IS NOT NULL AND (p.account IS NULL OR p.claimed_at IS NOT NULL)
                                  THEN 1 ELSE 0 END AS BIGINT) AS opened
                 FROM voipc_power_waiting w
                 JOIN acct_users u ON u.id = w.account
                 LEFT JOIN voipc_placeholders p ON p.account = w.account
                 LEFT JOIN voipc_identity i ON i.account = w.account
                 ORDER BY opened DESC, u.username, w.role LIMIT $1 OFFSET $2",
            )
            .bind(POWER_PAGE)
            .bind(i64::from(offset))
            .fetch_all(pool)
            .await?,
            sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_power_waiting")
                .fetch_one(pool)
                .await?,
        )
    });
    let roles: HashMap<[u8; 16], Role> = relay
        .store()
        .roles()
        .await?
        .into_iter()
        .map(|r| (r.id.0, r))
        .collect();
    // What the twin's plain group shows, since a twin has no badge of its own
    let siblings: Vec<(Vec<u8>, Vec<u8>)> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT t.role, z.role FROM voipc_import_groups t
             JOIN voipc_import_groups z ON z.dc_role_id = t.dc_role_id AND z.power = $1
             WHERE t.power = $2",
        )
        .bind(false)
        .bind(true)
        .fetch_all(pool)
        .await?
    });
    let badge_of_twin = |twin: &[u8]| {
        siblings
            .iter()
            .find(|(t, _)| t == twin)
            .and_then(|(_, z)| <[u8; 16]>::try_from(z.as_slice()).ok())
            .and_then(|z| roles.get(&z))
            .and_then(|z| z.badge.clone())
    };
    let rows = rows
        .into_iter()
        .filter_map(|(account, name, role, opened)| {
            let id: [u8; 16] = role.as_slice().try_into().ok()?;
            let twin = roles.get(&id)?;
            Some(PowerRow {
                account: account.as_slice().try_into().ok()?,
                name,
                claimed: opened == 1,
                group: twin.name.clone(),
                badge: badge_of_twin(&role)
                    .or_else(|| twin.badge.clone())
                    .unwrap_or_default(),
                scopes: twin.scopes.clone(),
            })
        })
        .collect();
    Ok(AccountReply::Admin(AdminReply::PowerWaiting {
        offset,
        total: total.clamp(0, i64::from(u32::MAX)) as u32,
        rows,
    }))
}
