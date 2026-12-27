//! What a run's frames make here: a group for each Discord role (and the twin its power waits
//! in), a placeholder for each member, and the bans.

use super::*;

/// One member's roles on Discord, at most: what a frame may say.
const MEMBER_ROLES: usize = 250;

/// `AdminOp::ImportRoles`, past `import::frame`. Each role is a plain group and, when it
/// could do anything, a twin. A delta moves badge, colour and order; the name stays, since
/// gates name groups by it. It never touches what a twin holds, and says if that differs.
pub async fn roles(
    relay: &Relay,
    ctx: &Ctx,
    actor: Actor<'_>,
    run: i64,
    guild: i64,
    mut rows: Vec<ImportRole>,
) -> Result<AdminReply> {
    // The top ones first: what does not fit is the bottom of the list
    rows.sort_by_key(|r| std::cmp::Reverse(r.position));
    let ledger = relay.ledger(guild).await?;
    let in_order = relay.groups_in_order().await?;
    let mut groups: Vec<GroupInfo> = in_order.iter().map(|(r, _)| info_of(r)).collect();
    // A group with no place sorts after every group with one, so whoever has none gets
    // it first: the built-in groups stay on top
    let ours: HashSet<[u8; 16]> = ledger
        .plain
        .values()
        .chain(ledger.twin.values())
        .map(|r| r.0)
        .collect();
    let mut after = 0i64;
    for (role, _) in &in_order {
        if !ours.contains(&role.id.0) {
            relay.group_position_put(role.id, after).await?;
            after += 1;
        }
    }
    let held: HashMap<[u8; 16], Role> = in_order.into_iter().map(|(r, _)| (r.id.0, r)).collect();
    let deleted = relay
        .import_items(crate::import::KIND_GROUP_DELETED)
        .await?;
    let twin_deleted = relay.import_items(crate::import::KIND_TWIN_DELETED).await?;
    let (mut made, mut updated) = (0u32, 0u32);
    let (mut skipped, mut power_changed) = (Vec::new(), Vec::new());
    for r in &rows {
        let said = clip(&r.name, 32);
        if r.dc_id == guild as u64 || !id_ok(r.dc_id) || deleted.contains_key(&(r.dc_id as i64)) {
            skipped.push(said);
            continue;
        }
        relay.ledger_take_up(r.dc_id, run).await?;
        let badge = badge_of(&r.name);
        let color = (r.color != 0).then_some(r.color);
        // In Discord's order, below all that was here
        let position = after + i64::from(u16::MAX) - i64::from(r.position.min(u32::from(u16::MAX)));
        let existing = ledger.plain.get(&r.dc_id).and_then(|id| held.get(&id.0));
        let (plain, name) = match existing {
            Some(role) => {
                if role.badge != badge {
                    relay
                        .store()
                        .update_role(role.id, &role.description, badge.as_deref())
                        .await?;
                }
                updated += 1;
                (role.id, role.name.clone())
            }
            None => {
                let form = RoleForm {
                    name: "",
                    description: "From Discord",
                    badge: badge.as_deref().unwrap_or(""),
                    scopes: &[],
                };
                let names = group_names(&group_base(&r.name, r.dc_id), r.dc_id);
                let Some((id, name)) =
                    make_group(relay, ctx, actor, form, &names, &mut groups).await?
                else {
                    skipped.push(said);
                    continue;
                };
                relay.ledger_put(id, r.dc_id, false, run).await?;
                made += 1;
                (id, name)
            }
        };
        relay.group_style_put(plain, color, r.hoist).await?;
        relay.group_position_put(plain, position).await?;

        let scopes: Vec<String> = discord::scopes_of(r.permissions)
            .into_iter()
            .map(String::from)
            .collect();
        match ledger.twin.get(&r.dc_id).and_then(|id| held.get(&id.0)) {
            Some(twin) => {
                // Discord never says Share history: an admin added it, and it is no change
                if super::super::scopes::without_share(&twin.scopes) != scopes {
                    power_changed.push(twin.name.clone());
                }
            }
            None if scopes.is_empty() => {}
            None if twin_deleted.contains_key(&(r.dc_id as i64)) => skipped.push(said),
            None => {
                let shown = badge.as_deref().unwrap_or("role");
                let description =
                    format!("Held back for the owner's OK: what Discord's {shown} could do");
                let form = RoleForm {
                    name: "",
                    description: &description,
                    badge: "",
                    scopes: &scopes,
                };
                let names = twin_names(&name, r.dc_id);
                match make_group(relay, ctx, actor, form, &names, &mut groups).await? {
                    Some((id, _)) => {
                        relay.ledger_put(id, r.dc_id, true, run).await?;
                        // No section: a row shows the plain group
                        relay.group_style_put(id, None, false).await?;
                        made += 1;
                    }
                    None => skipped.push(said),
                }
            }
        }
    }
    load(relay).await?;
    Ok(AdminReply::ImportRolesDone {
        made,
        updated,
        skipped,
        power_changed,
    })
}

/// The first of `names` not taken, as long as the groups' list still fits one frame.
/// `None`: the role is left out, and the owner told. A gate naming it loses those people:
/// narrower, never wider.
async fn make_group(
    relay: &Relay,
    ctx: &Ctx,
    actor: Actor<'_>,
    form: RoleForm<'_>,
    names: &[String],
    groups: &mut Vec<GroupInfo>,
) -> Result<Option<(AccountId, String)>> {
    for name in names {
        let info = GroupInfo {
            name: name.clone(),
            description: form.description.to_string(),
            badge: form.badge.to_string(),
            scopes: form.scopes.to_vec(),
            builtin: false,
        };
        groups.push(info);
        if !roles_fit(groups) {
            groups.pop();
            return Ok(None);
        }
        let this = RoleForm { name, ..form };
        match relay.accounts.create_role(ctx, actor, this).await {
            Ok(id) => return Ok(Some((id, name.clone()))),
            Err(Error::RoleTaken) => {
                groups.pop();
                if let Some(id) = relay
                    .stopped_group(name, &RoleForm { name, ..form })
                    .await?
                {
                    return Ok(Some((id, name.clone())));
                }
            }
            Err(e) => {
                groups.pop();
                return Err(anyhow!("making a group from a role: {}", e.message()));
            }
        }
    }
    Ok(None)
}

/// `AdminOp::ImportMembers`, past `import::frame`.
pub async fn members(
    relay: &Relay,
    by: AccountId,
    run: i64,
    guild: i64,
    rows: &[ImportMember],
) -> Result<AdminReply> {
    let kind = Kind::Discord.credential_kind();
    let mut ledger = relay.ledger(guild).await?;
    // Members only ever get a group holding nothing over anyone. One that has come to hold
    // more, past `AdminOp::GroupSave`'s refusal, is for the owner to give
    let no_power: HashSet<[u8; 16]> = relay
        .store()
        .roles()
        .await?
        .into_iter()
        .filter(|r| super::super::scopes::no_power_over_anyone(&r.scopes))
        .map(|r| r.id.0)
        .collect();
    ledger.plain.retain(|_, role| no_power.contains(&role.0));
    let (mut made, mut updated, mut left_out) = (0u32, 0u32, 0u32);
    let (mut nicknames_dropped, mut unlinked, mut kept_power) = (0u32, 0u32, 0u32);
    let mut failed = Vec::new();
    for m in rows {
        let said = || clip(&m.username, 32);
        let dc = m.dc_id as i64;
        if relay.excluded_own(dc).await?.is_some() {
            left_out += 1;
            continue;
        }
        let joined = (m.joined_at != 0).then_some(m.joined_at);
        let ext_id = m.dc_id.to_string();
        let mut cred = relay.store().credential(&kind, ext_id.as_bytes()).await?;
        let mut row = relay.place_of(dc).await?;
        if cred.is_none() && row.is_none() {
            match relay
                .make_account(m.dc_id, &m.username, joined, run, false)
                .await?
            {
                Made::Account => made += 1,
                Made::NoName => {
                    failed.push(said());
                    continue;
                }
                // Theirs now: as someone who had linked it already
                Made::Lost => {}
                Made::Opened(_) => {
                    unlinked += 1;
                    continue;
                }
            }
            cred = relay.store().credential(&kind, ext_id.as_bytes()).await?;
            row = relay.place_of(dc).await?;
        } else {
            updated += 1;
        }
        let account = match (cred, row) {
            // Theirs may differ from the row only if someone unlinked and linked again
            (Some(c), Some((account, banned, claimed_at))) => {
                if banned {
                    failed.push(said());
                    continue;
                }
                let open = claimed_at.is_none() && account_of(&account) == Some(c.user_id);
                Some((c.user_id, open))
            }
            // An account here had linked it already: that counts as opened, and keeps its name
            (Some(c), None) => {
                let user = relay.store().user_by_id(c.user_id).await?;
                let Some(user) = user.filter(|u| u.status == UserStatus::Active) else {
                    failed.push(said());
                    continue;
                };
                relay
                    .place_put(
                        c.user_id,
                        dc,
                        run,
                        false,
                        joined,
                        util::now(),
                        Some(user.created_at),
                    )
                    .await?;
                Some((c.user_id, false))
            }
            // They took it off on purpose: never linked again
            (None, Some((_, _, Some(_)))) => {
                unlinked += 1;
                None
            }
            // A run that died between the row and the credential
            (None, Some((account, banned, None))) => {
                let Some(id) = account_of(&account) else {
                    failed.push(said());
                    continue;
                };
                if !relay.discord_link(id, m.dc_id, &m.username).await? {
                    failed.push(said());
                    continue;
                }
                (!banned).then_some((id, true))
            }
            (None, None) => {
                failed.push(said());
                None
            }
        };
        let Some((account, open)) = account else {
            continue;
        };
        // The importer's row for someone not on this Discord server any more: it knows no name and
        // no date, and they may be on another server moved here, which gave both
        let gone = m.joined_at == 0 && m.shown_as.is_empty() && m.roles.is_empty();
        if open && !gone {
            db!(relay.store(), pool => {
                sqlx::query("UPDATE voipc_placeholders SET joined_at = $1 WHERE account = $2")
                    .bind(joined)
                    .bind(&account.0[..])
                    .execute(pool)
                    .await?;
            });
            let Some(user) = relay.store().user_by_id(account).await? else {
                continue;
            };
            match relay.display_name_ok(&user, &m.shown_as).await {
                Ok(name) => relay.profile_name_put(account, name.as_deref()).await?,
                Err(_) => nicknames_dropped += 1,
            }
        }
        kept_power += groups_of(relay, &ledger, by, account, &m.roles).await?;
    }
    Ok(AdminReply::ImportMembersDone {
        made,
        updated,
        left_out,
        nicknames_dropped,
        unlinked,
        kept_power,
        failed,
    })
}

/// Plain groups follow Discord both ways, for what this guild made: gates must. A twin
/// waits for the owner. One they hold already stays, whatever Discord says now: a hijacked
/// Discord admin stripping roles before a routine delta must not demote every moderator.
/// Returns how many they kept that way.
async fn groups_of(
    relay: &Relay,
    ledger: &Ledger,
    by: AccountId,
    account: AccountId,
    discord_roles: &[u64],
) -> Result<u32> {
    let holds: HashSet<u64> = discord_roles.iter().copied().collect();
    let now = relay.store().user_roles(account).await?;
    let held: HashSet<[u8; 16]> = now.iter().map(|r| r.id.0).collect();
    for dc_role in &holds {
        if let Some(plain) = ledger.plain.get(dc_role) {
            if !held.contains(&plain.0) {
                relay.store().grant_role(account, *plain, Some(by)).await?;
            }
        }
        if let Some(twin) = ledger.twin.get(dc_role) {
            if !held.contains(&twin.0) {
                relay.waiting_put(account, *twin).await?;
            }
        }
    }
    let mut kept = 0;
    for role in &now {
        match ledger.of.get(&role.id).copied() {
            Some((dc_role, false)) if !holds.contains(&dc_role) => {
                relay
                    .store()
                    .revoke_role(account, role.id)
                    .await
                    .map_err(|e| anyhow!("taking a plain group away: {e:?}"))?;
            }
            Some((dc_role, true)) if !holds.contains(&dc_role) => kept += 1,
            _ => {}
        }
    }
    for role in relay.waiting_roles(account).await? {
        if matches!(ledger.of.get(&role), Some((dc_role, true)) if !holds.contains(dc_role)) {
            relay.waiting_drop(account, role).await?;
        }
    }
    Ok(kept)
}

/// `AdminOp::ImportBans`, past `import::frame`. An import never acts on someone who has
/// opened an account: those are named, and the owner bans by name if they mean it. A
/// lifted ban stays lifted, since a lift leaves the id on the excluded list; someone's own
/// exclusion (they deleted their account) does not stop a ban, until one was lifted for them
/// (`lifted`, W1-31).
pub async fn bans(relay: &Relay, ctx: &Ctx, run: i64, rows: &[ImportBan]) -> Result<AdminReply> {
    let kind = Kind::Discord.credential_kind();
    let (mut made, mut converted) = (0u32, 0u32);
    let (mut claimed, mut names_kept) = (Vec::new(), Vec::new());
    for b in rows {
        let dc = b.dc_id as i64;
        if relay.ban_lifted(dc).await? {
            continue;
        }
        let ext_id = b.dc_id.to_string();
        let cred = relay.store().credential(&kind, ext_id.as_bytes()).await?;
        let place = relay.place_of(dc).await?;
        let handle = format!("dc-{}", b.dc_id);
        match (cred, place) {
            (None, None) => {
                match relay
                    .make_account(b.dc_id, &handle, None, run, true)
                    .await?
                {
                    Made::Account => made += 1,
                    Made::NoName | Made::Lost => claimed.push(handle),
                    Made::Opened(name) => claimed.push(name),
                }
            }
            (cred, Some((account, banned, None))) => {
                let Some(id) = account_of(&account) else {
                    continue;
                };
                // `claim` waits for this: a vault is bound to the name it was made under
                let _one = relay.claiming.lock().await;
                if !banned {
                    // Opened this instant: left alone, and the next run names them
                    if relay.identity(id).await?.is_some() {
                        continue;
                    }
                    relay
                        .store()
                        .set_status(id, UserStatus::Disabled)
                        .await
                        .map_err(|e| anyhow!("disabling a banned account: {e:?}"))?;
                    db!(relay.store(), pool => {
                        // This run's now, so that undoing it undoes this too
                        sqlx::query("UPDATE voipc_placeholders SET banned = $1, import_id = $2 WHERE account = $3")
                            .bind(true)
                            .bind(run)
                            .bind(&id.0[..])
                            .execute(pool)
                            .await?;
                        sqlx::query("DELETE FROM voipc_power_waiting WHERE account = $1")
                            .bind(&id.0[..])
                            .execute(pool)
                            .await?;
                    });
                    converted += 1;
                }
                // The name after the mark, and again on a later run while it is not yet a
                // banned one's: stopped in between, a run left the real name squatted on a
                // banned row, which the mark then skipped (W2-23)
                let user = relay.store().user_by_id(id).await?;
                let names = relay.banned_names(b.dc_id);
                if !user.as_ref().is_some_and(|u| names.contains(&u.username)) {
                    relay.profile_name_put(id, None).await?;
                    if !relay.banned_rename(ctx, id, b.dc_id).await? {
                        names_kept.extend(user.map(|u| u.username));
                    }
                }
                if cred.is_none() {
                    relay.discord_link(id, b.dc_id, &handle).await?;
                }
            }
            (cred, place) => {
                let id = cred
                    .map(|c| c.user_id)
                    .or_else(|| place.and_then(|(account, _, _)| account_of(&account)));
                let name = match id {
                    Some(id) => relay.store().user_by_id(id).await?.map(|u| u.username),
                    None => None,
                };
                claimed.push(name.unwrap_or(handle));
            }
        }
    }
    Ok(AdminReply::ImportBansDone {
        made,
        converted,
        claimed,
        names_kept,
    })
}

/// Whether a frame's rows are of a size and shape this takes at all. Refused whole.
pub fn members_ok(rows: &[ImportMember]) -> bool {
    rows.len() <= IMPORT_FRAME_ROWS
        && rows
            .iter()
            .all(|m| id_ok(m.dc_id) && m.roles.len() <= MEMBER_ROLES)
}

pub fn bans_ok(rows: &[ImportBan]) -> bool {
    rows.len() <= IMPORT_FRAME_ROWS && rows.iter().all(|b| id_ok(b.dc_id))
}
