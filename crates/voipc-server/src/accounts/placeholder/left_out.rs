//! Leaving someone out of the move: who may be, the ask itself, and the page of who is.

use super::*;

/// Rows of `MoveExcluded` a reply holds: some 32 bytes each, under one frame.
const EXCLUDED_PAGE: i64 = 1000;

/// What refuses `AdminOp::MoveExclude`, ahead of its code. Someone who opened their account
/// can delete it themselves, and someone who did that stays out: nobody may let them back. A
/// ban by name here holds the account, name and Discord id with it, which leaving out would
/// then keep while saying done (W1-32): the ban is lifted first, on purpose.
pub(in super::super) async fn exclude_refusal(
    relay: &Relay,
    dc_id: i64,
    on: bool,
) -> Result<Option<&'static str>> {
    if on {
        let place = relay.place_of(dc_id).await?;
        if matches!(place, Some((_, _, Some(_)))) {
            return Ok(Some(
                "They have opened their account: they can delete it themselves.",
            ));
        }
        if let Some((account, _, None)) = place {
            let banned: Option<i64> = db!(relay.store(), pool => {
                sqlx::query_scalar("SELECT id FROM voipc_bans WHERE account = $1")
                    .bind(&account)
                    .fetch_optional(pool)
                    .await?
            });
            if banned.is_some() {
                return Ok(Some(
                    "They are banned here by name, and the ban holds their account. Lift it under Bans first, then leave them out.",
                ));
            }
        }
    } else if relay.excluded_own(dc_id).await? == Some(true) {
        return Ok(Some(
            "They deleted their account themselves: nobody can let them back in.",
        ));
    }
    Ok(None)
}

/// `AdminOp::MoveExclude`, past its code. The log's row first, naming nobody: it outlives the
/// person, and the point of being left out is not being named. Holding (`erase` off) makes no
/// account and leaves their posts; leaving out takes those for good. Letting someone back in
/// after that leaves it so, by a wish up to now: their new posts come, the old ones never.
pub(in super::super) async fn exclude(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    dc_id: i64,
    on: bool,
    erase: bool,
) -> Result<AccountReply> {
    let held = db!(relay.store(), pool => {
        sqlx::query_scalar::<_, bool>("SELECT erase FROM voipc_import_excluded WHERE dc_id = $1")
            .bind(dc_id)
            .fetch_optional(pool)
            .await?
    });
    if !on && held.is_none() {
        return excluded_page(relay, 0).await;
    }
    let row = Entry {
        action: if on {
            "import_exclude"
        } else {
            "import_include"
        },
        detail: "one member",
        ..Default::default()
    };
    if let Err(e) = modlog::put(state, session_id, row).await {
        warn!("keeping someone's leaving out: {e:#}");
        return Ok(refused("Admin", "That could not be kept."));
    }
    let now = util::now();
    db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        if on {
            sqlx::query(
                // On someone who deleted their own account, holding is all a lift can be: it
                // stays lifted (W1-31)
                "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (dc_id) DO UPDATE SET erase = voipc_import_excluded.erase OR excluded.erase,
                   lifted = voipc_import_excluded.lifted
                     OR (voipc_import_excluded.own AND NOT excluded.erase)",
            )
            .bind(dc_id)
            .bind(false)
            .bind(erase)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query("DELETE FROM voipc_import_excluded WHERE dc_id = $1")
                .bind(dc_id)
                .execute(&mut *tx)
                .await?;
            if held == Some(true) {
                sqlx::query(archive::WISH_UP)
                    .bind(dc_id)
                    .bind(0i64)
                    .bind(0i64)
                    .bind(discord::snowflake_floor(log::now_ms()))
                    .bind(true)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
    });
    if on {
        if let Some(id) = relay
            .place_of(dc_id)
            .await?
            .and_then(|(account, _, _)| account_of(&account))
        {
            relay.drop_unclaimed(id).await?;
        }
    }
    relay.archive_changed().await?;
    excluded_page(relay, 0).await
}

/// `AdminOp::MoveExcluded`: by id, past `after`.
pub(in super::super) async fn excluded_page(relay: &Relay, after: i64) -> Result<AccountReply> {
    let mut rows: Vec<(i64, bool, bool, i64)> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT CAST(dc_id AS BIGINT), own, erase, CAST(at AS BIGINT) FROM voipc_import_excluded
             WHERE dc_id > $1 ORDER BY dc_id LIMIT $2",
        )
        .bind(after)
        .bind(EXCLUDED_PAGE + 1)
        .fetch_all(pool)
        .await?
    });
    let more = rows.len() as i64 > EXCLUDED_PAGE;
    rows.truncate(EXCLUDED_PAGE as usize);
    Ok(AccountReply::Admin(AdminReply::MoveExcluded {
        ids: rows
            .into_iter()
            .map(|(id, own, erase, at)| (id.to_string(), own, erase, at))
            .collect(),
        more,
    }))
}
