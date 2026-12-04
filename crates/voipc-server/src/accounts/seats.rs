//! An account's seat in the group key: publishing its seat keys, and paging who made its rows.

use super::*;
use crate::gk::tables;

/// `RowMakers` a page holds at most, about 80 B each, under the 64 KiB frame.
pub(super) const ROW_MAKERS_PAGE: usize = 256;

/// `SeatKeysPublish` (§5.11): the account's seat keys, current from here if their counter is
/// above every one before, and its seats made anew by them (`Groups::on_seat_keys`, with this
/// pair, now its highest). The same keys again are held already. Only keys the account's
/// identity endorsed: an identity reset wipes the counter, and an old identity's device
/// would otherwise seat the account under keys its new devices cannot open.
pub(super) async fn seat_keys_publish(
    state: &ServerState,
    relay: &Relay,
    user: AccountId,
    keys: tables::SeatKeys,
) -> Result<AccountReply> {
    let wire = voipc_protocol::gk::EndorsedPair {
        origin: voipc_protocol::gk::origin::VAULT_SEAT,
        u: 0,
        kem: keys.kem.clone(),
        dh: keys.dh.clone(),
        n: keys.n,
        made: keys.made,
        sig: keys.sig.clone(),
    };
    let member = voipc_protocol::gk::GkMember::Account(user.0);
    let pair = voipc_crypto::group_key::wire::pair(&wire, member);
    let (Ok(pair), Ok(_)) = (pair, i64::try_from(keys.made)) else {
        return Ok(refused("SeatKeysPublish", "malformed"));
    };
    let identity = relay.identity(user).await?;
    let Some(ik) = identity.as_deref().and_then(crate::gk::store::ik_raw) else {
        return Ok(refused("SeatKeysPublish", "Open your vault first."));
    };
    let endorsed = voipc_crypto::identity::identity_key_from_bytes(&[&[0x05][..], &ik].concat())
        .is_ok_and(|k| pair.endorsement.verify(&k, &pair.keys));
    if !endorsed {
        return Ok(refused(
            "SeatKeysPublish",
            "Those seat keys are not your identity's. Open your vault again.",
        ));
    }
    let n = keys.n;
    match tables::put_seat_keys_or(relay.store(), &user.0, &keys).await? {
        tables::SeatKeysPut::Stored => {}
        tables::SeatKeysPut::Behind(top) => {
            // A signature is new each time (its nonce): the same keys are the same counter,
            // keys and time
            let held = tables::seat_keys(relay.store(), &user.0).await?;
            return Ok(match held {
                Some(k) if (k.n, &k.kem, &k.dh, k.made) == (n, &keys.kem, &keys.dh, keys.made) => {
                    AccountReply::SeatKeysStored { n }
                }
                // Other keys at or above this counter: another device's rotation, or keys
                // this device's vault does not hold (a device with the account's identity key
                // published them). The app checks their endorsement and its vault and, if
                // they are not the account's there, warns and goes above them (RV q8-q11)
                Some(k) => AccountReply::SeatKeysBehind {
                    held: voipc_protocol::gk::EndorsedPair {
                        origin: voipc_protocol::gk::origin::VAULT_SEAT,
                        u: 0,
                        kem: k.kem,
                        dh: k.dh,
                        n: k.n,
                        made: k.made,
                        sig: k.sig,
                    },
                },
                None => refused(
                    "SeatKeysPublish",
                    &format!("This account's seat keys are at counter {top} already."),
                ),
            });
        }
        tables::SeatKeysPut::Skips(top) => {
            return Ok(refused(
                "SeatKeysPublish",
                &format!(
                    "Those seat keys skip too far past this account's counter ({top}): at most {} above it.",
                    tables::SEAT_KEYS_STEP
                ),
            ));
        }
    }
    state.gk.on_seat_keys(user.0, pair, ik).await;
    Ok(AccountReply::SeatKeysStored { n })
}

/// The keyholders that made live rows to one of this account's seats (`RowMakers`, C4), a
/// page at a time by version; `next` is opaque to the app.
pub(super) async fn row_makers(
    state: &ServerState,
    account: [u8; 16],
    group: &str,
    gen: &[u8; 16],
    (tag_sk, tag_sx): ([u8; 8], [u8; 8]),
    after: Option<&[u8]>,
) -> AccountReply {
    let seat = voipc_crypto::group_key::SeatRef {
        m: voipc_crypto::group_key::MemberId::Account(account),
        tag_sk,
        tag_sx,
    };
    let makers = state.gk.row_makers(group, gen, &seat).await;
    let (makers, next) = makers_page(makers, after);
    AccountReply::RowMakers { makers, next }
}

/// The page of `makers` after `after` (by version, a seat's rows have one each), and where
/// the next starts while more remain.
pub(super) fn makers_page(
    mut makers: Vec<voipc_protocol::gk::RowMaker>,
    after: Option<&[u8]>,
) -> (Vec<voipc_protocol::gk::RowMaker>, Option<Vec<u8>>) {
    let from: Option<(u64, u64)> = after.and_then(|a| postcard::from_bytes(a).ok());
    makers.sort_unstable_by_key(|m| (m.b, m.v));
    makers.retain(|m| from.is_none_or(|f| (m.b, m.v) > f));
    let next = makers
        .get(ROW_MAKERS_PAGE)
        .and(makers.get(ROW_MAKERS_PAGE - 1))
        .and_then(|m| postcard::to_allocvec(&(m.b, m.v)).ok());
    makers.truncate(ROW_MAKERS_PAGE);
    (makers, next)
}
