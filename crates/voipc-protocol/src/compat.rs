//! Talking to an older relay (1.6). A relay admits only its own protocol, but
//! an app speaks every protocol from its own down to `OLDEST_RELAY_PROTOCOL`:
//! it asks with `PROTOCOL_VERSION`, and when the relay refuses with an older
//! one in that range, it connects again speaking that one.
//!
//! What makes this small: every message a protocol added went to the end of
//! its enum, so the variant indices never moved. Only the few messages whose
//! fields changed are rewritten here, in both directions, into the shape the
//! older relay knows (`tests/golden/v<N>.json`). A message the relay has never
//! heard of is refused before it is sent: the app hides what an older relay
//! cannot do, and this is the backstop.
//!
//! A new protocol needs its rows here before release; the golden guard below
//! fails until `RESHAPED` and `RESHAPED_SPANS` name every message whose layout
//! changed.

use serde::{Deserialize, Serialize};

use crate::codec::{decode_server_msg, encode_client_msg, frame, MAX_MSG_SIZE, PROTOCOL_VERSION};
use crate::error::ProtocolError;
use crate::messages::{AccountRequest, AdminOp, AuthContinue, ClientMessage, ServerMessage};
use crate::types::*;

/// The oldest relay protocol an app still speaks: 1.0's. At least three
/// protocols back, so a relay that has not updated keeps working.
pub const OLDEST_RELAY_PROTOCOL: u32 = 12;
const _: () = assert!(
    PROTOCOL_VERSION - OLDEST_RELAY_PROTOCOL >= 3,
    "the apps talk to relays at least three protocols back"
);

/// Which side sends a message, for `RESHAPED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    Client,
    Server,
}

/// Every message whose layout at an older protocol differs from today's,
/// named by that protocol and its variant index, and how it is handled. The
/// golden guard checks this list against `tests/golden/`.
pub const RESHAPED: &[(u32, Side, u32, &str)] = &[
    (
        12,
        Side::Client,
        40,
        "AuthContinue::Reset without key_signature",
    ),
    (
        12,
        Side::Client,
        41,
        "AccountRequest::RecoveryKeyNew and Admin are refused",
    ),
    (
        12,
        Side::Server,
        0,
        "Authenticated without files and emotes",
    ),
    (
        12,
        Side::Server,
        46,
        "AccountReply::RecoveryKeyChanged and Admin never come",
    ),
    (
        13,
        Side::Server,
        0,
        "Authenticated with 1.3's FileLimits, no emotes",
    ),
    (
        14,
        Side::Client,
        45,
        "EmoteAdd with the length beside the emote",
    ),
    (14, Side::Client, 46, "EmoteRemove of one name"),
    (14, Side::Server, 0, "Authenticated with 1.4's EmoteAccess"),
    (14, Side::Server, 56, "EmoteList of 1.4's Emote"),
    (14, Side::Server, 57, "EmoteTicket without the name"),
    (12, Side::Server, 3, "UserJoined without badges"),
    (12, Side::Server, 5, "UserList without badges"),
    (12, Side::Server, 18, "ChannelUsers without badges"),
    (13, Side::Client, 41, "AccountRequest::Admin is refused"),
    (13, Side::Server, 3, "UserJoined without badges"),
    (13, Side::Server, 5, "UserList without badges"),
    (13, Side::Server, 18, "ChannelUsers without badges"),
    (13, Side::Server, 46, "AccountReply::Admin never comes"),
    (14, Side::Client, 41, "AccountRequest::Admin is refused"),
    (14, Side::Server, 3, "UserJoined without badges"),
    (14, Side::Server, 5, "UserList without badges"),
    (14, Side::Server, 18, "ChannelUsers without badges"),
    (14, Side::Server, 46, "AccountReply::Admin never comes"),
    (15, Side::Client, 41, "AccountRequest::Admin is refused"),
    (15, Side::Server, 3, "UserJoined without badges"),
    (15, Side::Server, 5, "UserList without badges"),
    (15, Side::Server, 18, "ChannelUsers without badges"),
    (15, Side::Server, 46, "AccountReply::Admin never comes"),
    (
        17,
        Side::Client,
        0,
        "Authenticate: a resume with an invite is refused",
    ),
    (
        12,
        Side::Client,
        0,
        "Authenticate: the provider starts are refused",
    ),
    (
        12,
        Side::Server,
        45,
        "AuthStep: the provider steps never come from it",
    ),
    (
        13,
        Side::Client,
        0,
        "Authenticate: the provider starts are refused",
    ),
    (
        13,
        Side::Client,
        40,
        "AuthContinue: the provider steps are refused",
    ),
    (
        13,
        Side::Server,
        45,
        "AuthStep: the provider steps never come from it",
    ),
    (
        14,
        Side::Client,
        0,
        "Authenticate: the provider starts are refused",
    ),
    (
        14,
        Side::Client,
        40,
        "AuthContinue: the provider steps are refused",
    ),
    (
        14,
        Side::Server,
        45,
        "AuthStep: the provider steps never come from it",
    ),
    (
        15,
        Side::Client,
        0,
        "Authenticate: the provider starts are refused",
    ),
    (
        15,
        Side::Client,
        40,
        "AuthContinue: the provider steps are refused",
    ),
    (
        15,
        Side::Server,
        45,
        "AuthStep: the provider steps never come from it",
    ),
    (
        16,
        Side::Client,
        0,
        "Authenticate: the provider starts are refused",
    ),
    (
        16,
        Side::Client,
        40,
        "AuthContinue: the provider steps are refused",
    ),
    (
        16,
        Side::Client,
        41,
        "AccountRequest: the provider requests are refused",
    ),
    (
        16,
        Side::Server,
        45,
        "AuthStep: the provider steps never come from it",
    ),
    (
        16,
        Side::Server,
        46,
        "AccountReply: the provider replies never come from it",
    ),
    (
        17,
        Side::Client,
        40,
        "AuthContinue::DeviceSigBound goes as DeviceSig; the other bound proofs and the login \
         key are refused",
    ),
    (
        17,
        Side::Client,
        41,
        "AdminOp: the channel steps are refused",
    ),
    (
        17,
        Side::Server,
        45,
        "AuthStep::KeyChallenge never comes from it",
    ),
    (
        17,
        Side::Server,
        46,
        "AccountReply: AdminReply::ChannelDone never comes from it",
    ),
    (
        18,
        Side::Client,
        40,
        "AuthContinue::DeviceSigBound goes as DeviceSig; the other bound proofs and the login \
         key are refused",
    ),
    (
        18,
        Side::Client,
        41,
        "AdminOp: the moderation steps are refused",
    ),
    (
        18,
        Side::Server,
        45,
        "AuthStep::KeyChallenge never comes from it",
    ),
    (
        18,
        Side::Server,
        46,
        "AccountReply: AdminReply::ModLog and PostsRemoved never come from it",
    ),
    (
        19,
        Side::Client,
        40,
        "AuthContinue::DeviceSigBound goes as DeviceSig; the other bound proofs and the login \
         key are refused",
    ),
    (
        19,
        Side::Client,
        41,
        "AdminOp and AccountRequest: the import and archive steps are refused",
    ),
    (
        19,
        Side::Server,
        45,
        "AuthStep::KeyChallenge never comes from it",
    ),
    (
        19,
        Side::Server,
        46,
        "AccountReply and AdminReply: the import and archive replies never come from it",
    ),
    (
        19,
        Side::Server,
        68,
        "Restrictions without the moderator's part and the wait's end",
    ),
    (
        20,
        Side::Client,
        40,
        "AuthContinue::DeviceSigBound goes as DeviceSig; the other bound proofs and the login \
         key are refused",
    ),
    (
        20,
        Side::Client,
        41,
        "AccountRequest::ArchiveChannels and the kept frames are refused",
    ),
    (
        20,
        Side::Server,
        45,
        "AuthStep::KeyChallenge never comes from it",
    ),
    (
        20,
        Side::Server,
        46,
        "AccountReply: ArchiveChannels and the kept frames never come from it",
    ),
    (
        20,
        Side::Server,
        68,
        "Restrictions without the moderator's part and the wait's end",
    ),
    (
        21,
        Side::Client,
        40,
        "AuthContinue::DeviceSigBound goes as DeviceSig; the other bound proofs and the login \
         key are refused",
    ),
    (
        21,
        Side::Client,
        41,
        "AccountRequest::AdminAsk goes as Admin, without its number; the login key's requests \
         are refused",
    ),
    (
        21,
        Side::Server,
        45,
        "AuthStep::KeyChallenge never comes from it",
    ),
    (
        21,
        Side::Server,
        46,
        "AccountReply: Asked and the login key's replies never come from it",
    ),
    (
        21,
        Side::Server,
        68,
        "Restrictions without the moderator's part and the wait's end",
    ),
    (
        22,
        Side::Server,
        68,
        "Restrictions without the moderator's part and the wait's end",
    ),
    (
        22,
        Side::Client,
        41,
        "AccountRequest::DeviceForget is refused",
    ),
    (
        22,
        Side::Server,
        46,
        "AccountReply::DeviceForgotten never comes",
    ),
    (
        23,
        Side::Client,
        41,
        "AccountRequest::DeviceForget is refused",
    ),
    (
        23,
        Side::Server,
        46,
        "AccountReply::DeviceForgotten never comes",
    ),
    (
        12,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        12,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        13,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        13,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        14,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        14,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        15,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        15,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        16,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        16,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        17,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        17,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        18,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        18,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        19,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        19,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        20,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        20,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        21,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        21,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        22,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        22,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        23,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        23,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        24,
        Side::Server,
        32,
        "EncryptedDirectChatMessage without the sender's account",
    ),
    (
        24,
        Side::Server,
        36,
        "PokeReceived without the sender's account",
    ),
    (
        24,
        Side::Client,
        41,
        "AccountRequest: the group key's requests are refused",
    ),
    (
        24,
        Side::Server,
        46,
        "AccountReply: the group key's replies never come from it",
    ),
    (
        25,
        Side::Client,
        41,
        "AccountRequest: the group key's requests are refused",
    ),
    (
        25,
        Side::Server,
        46,
        "AccountReply: the group key's replies never come from it",
    ),
    (25, Side::Server, 90, "AdminLoad without edges and groups"),
];

/// Messages whose layout differs at every protocol from `.0` to `.1`, as `RESHAPED`'s rows
/// would name them one protocol at a time. Protocol 28 changed messages every older relay
/// has: a channel's `cameras`, the share's same-clock marker, AV1 and what a viewer decodes.
pub const RESHAPED_SPANS: &[(u32, u32, Side, u32, &str)] = &[
    (
        12,
        27,
        Side::Client,
        12,
        "SetChannelOptions without cameras; one that sets cameras is refused",
    ),
    (
        12,
        27,
        Side::Client,
        19,
        "StartScreenShare without the same-clock marker; AV1 is refused",
    ),
    (
        12,
        27,
        Side::Client,
        21,
        "WatchScreenShare without what the viewer decodes",
    ),
    (12, 27, Side::Server, 2, "ChannelList without cameras"),
    (12, 27, Side::Server, 13, "ChannelCreated without cameras"),
    (12, 27, Side::Server, 16, "ChannelUpdated without cameras"),
    (
        12,
        27,
        Side::Server,
        24,
        "WatchingScreenShare without the same-clock marker",
    ),
    (21, 27, Side::Server, 84, "ChannelListMore without cameras"),
];

/// How many messages each side had at a protocol: an index at or past it is
/// one that relay has never heard of.
fn client_messages(proto: u32) -> u32 {
    match proto {
        ..=12 => 42,
        13 => 45,
        14 => 49,
        15..=17 => 50,
        18 => 52,
        19 => 54,
        20 => 55,
        21..=24 => 64,
        25 => 68,
        26..=27 => 82,
        _ => u32::MAX,
    }
}

const SET_CHANNEL_OPTIONS: u32 = 12;
const START_SCREEN_SHARE: u32 = 19;
const WATCH_SCREEN_SHARE: u32 = 21;
const AUTH_CONTINUE: u32 = 40;
const AUTH_CONTINUE_RESET: u32 = 6;
const EMOTE_ADD: u32 = 45;
const EMOTE_REMOVE: u32 = 46;
const AUTHENTICATED: u32 = 0;
const CHANNEL_LIST: u32 = 2;
const CHANNEL_CREATED: u32 = 13;
const CHANNEL_UPDATED: u32 = 16;
const WATCHING_SCREEN_SHARE: u32 = 24;
const CHANNEL_LIST_MORE: u32 = 84;
const USER_JOINED: u32 = 3;
const USER_LIST: u32 = 5;
const CHANNEL_USERS: u32 = 18;
const EMOTE_LIST: u32 = 56;
const EMOTE_TICKET: u32 = 57;
const RESTRICTIONS: u32 = 68;
const DIRECT_MESSAGE: u32 = 32;
const POKE_RECEIVED: u32 = 36;
const ADMIN_LOAD: u32 = 90;

/// `encode_client_msg` for a relay at `proto`: the frames to send, one each
/// so a sender's pacer counts them as the relay does (`EmoteRemove` of many
/// names is many at 14), or `NotOnThisRelay`.
pub fn encode_client_msg_for(
    msg: &ClientMessage,
    proto: u32,
) -> Result<Vec<Vec<u8>>, ProtocolError> {
    let frames = frames_for(msg, proto)?;
    // An older shape takes another road here than `encode_client_msg`, past its check
    match frames.iter().find(|f| f.len() > 4 + MAX_MSG_SIZE as usize) {
        Some(f) => Err(ProtocolError::MessageTooLarge(f.len() - 4)),
        None => Ok(frames),
    }
}

fn frames_for(msg: &ClientMessage, proto: u32) -> Result<Vec<Vec<u8>>, ProtocolError> {
    if proto >= PROTOCOL_VERSION {
        return Ok(vec![encode_client_msg(msg)?]);
    }
    let old =
        |payload: Vec<u8>| -> Result<Vec<Vec<u8>>, ProtocolError> { Ok(vec![frame(payload)]) };
    match msg {
        // A 1.0 relay checks the identity's signature alone
        ClientMessage::AuthContinue(AuthContinue::Reset {
            signature,
            auth_secret,
            pass_slot,
            totp,
            recovery_code,
            ..
        }) if proto < 13 => old(postcard::to_allocvec(&(
            AUTH_CONTINUE,
            AUTH_CONTINUE_RESET,
            Reset12 {
                signature: signature.clone(),
                auth_secret: auth_secret.clone(),
                pass_slot: pass_slot.clone(),
                totp: totp.clone(),
                recovery_code: recovery_code.clone(),
            },
        ))?),
        ClientMessage::Account(AccountRequest::RecoveryKeyNew { .. }) if proto < 13 => {
            Err(ProtocolError::NotOnThisRelay(proto))
        }
        ClientMessage::Account(AccountRequest::Admin { .. }) if proto < 16 => {
            Err(ProtocolError::NotOnThisRelay(proto))
        }
        // New variants of enums nested in a message that is older: its index
        // says nothing, so they are named.
        ClientMessage::Authenticate {
            account:
                Some(
                    AccountStart::Providers
                    | AccountStart::Provider { .. }
                    | AccountStart::ProviderResume { .. }
                    | AccountStart::ProviderStatus { .. },
                ),
            ..
        }
        | ClientMessage::AuthContinue(
            AuthContinue::ProviderSignup { .. }
            | AuthContinue::Claim { .. }
            | AuthContinue::ProviderProof { .. }
            | AuthContinue::PairStart { .. }
            | AuthContinue::PairReveal { .. },
        )
        | ClientMessage::Account(
            AccountRequest::ProviderList
            | AccountRequest::ProviderStart { .. }
            | AccountRequest::ProviderUnlink { .. }
            | AccountRequest::PairNonce { .. }
            | AccountRequest::PairApprove { .. }
            | AccountRequest::PairDecline { .. },
        ) if proto < 17 => Err(ProtocolError::NotOnThisRelay(proto)),
        ClientMessage::Account(AccountRequest::Admin {
            op:
                AdminOp::ChannelSave { .. }
                | AdminOp::ChannelDelete { .. }
                | AdminOp::CategorySave { .. }
                | AdminOp::CategoryDelete { .. }
                | AdminOp::LayoutSet { .. }
                | AdminOp::WelcomeSet { .. }
                | AdminOp::GroupStyle { .. }
                | AdminOp::GroupOrder { .. }
                | AdminOp::ProfileReset { .. }
                | AdminOp::ServerProfileSet { .. }
                | AdminOp::ServerIconSet { .. }
                | AdminOp::InviteLinks
                | AdminOp::InviteLinkNew { .. }
                | AdminOp::InviteLinkRevoke { .. },
            ..
        })
        | ClientMessage::Authenticate {
            account: Some(AccountStart::ProviderResumeInvited { .. }),
            ..
        }
        | ClientMessage::Account(
            AccountRequest::ProfileSet { .. } | AccountRequest::ProfilePictureSet { .. },
        ) if proto < 18 => Err(ProtocolError::NotOnThisRelay(proto)),
        ClientMessage::Account(AccountRequest::Admin {
            op: AdminOp::ModLog { .. } | AdminOp::ModNote { .. } | AdminOp::RemovePosts { .. },
            ..
        }) if proto < 19 => Err(ProtocolError::NotOnThisRelay(proto)),
        ClientMessage::Account(AccountRequest::Admin {
            op:
                AdminOp::ImportFacts
                | AdminOp::ImportBegin { .. }
                | AdminOp::ImportCategories { .. }
                | AdminOp::ImportChannels { .. }
                | AdminOp::ImportEmote { .. }
                | AdminOp::ImportThreads { .. }
                | AdminOp::ImportMessages { .. }
                | AdminOp::ImportCursors { .. }
                | AdminOp::ImportEnd { .. }
                | AdminOp::ImportReport { .. }
                | AdminOp::ImportUndoPreview { .. }
                | AdminOp::ImportRoles { .. }
                | AdminOp::ImportMembers { .. }
                | AdminOp::ImportBans { .. }
                | AdminOp::MoveAccounts { .. }
                | AdminOp::MoveStatus
                | AdminOp::PowerWaiting { .. }
                | AdminOp::PowerAnswer { .. }
                | AdminOp::MoveExclude { .. }
                | AdminOp::MoveExcluded { .. }
                | AdminOp::ImportUndo { .. }
                | AdminOp::ArchiveDelete { .. }
                | AdminOp::ArchiveWishes { .. },
            ..
        })
        | ClientMessage::Account(
            AccountRequest::ArchiveFetch { .. }
            | AccountRequest::ArchiveSearch { .. }
            | AccountRequest::ArchiveMine { .. },
        ) if proto < 20 => Err(ProtocolError::NotOnThisRelay(proto)),
        ClientMessage::Account(
            AccountRequest::ArchiveChannels
            | AccountRequest::LogJoinMany { .. }
            | AccountRequest::ChainPut { .. }
            | AccountRequest::LogMemberIds { .. }
            | AccountRequest::ChainFetch { .. }
            | AccountRequest::WrapsPage { .. }
            | AccountRequest::OwnChains { .. }
            | AccountRequest::OwnBuckets { .. }
            | AccountRequest::BucketLists { .. }
            | AccountRequest::OwnChainRows { .. }
            | AccountRequest::VaultPage { .. },
        ) if proto < 21 => Err(ProtocolError::NotOnThisRelay(proto)),
        // The number stays here: an older relay's answers come unnumbered, and the app goes
        // by what it guessed before 22
        ClientMessage::Account(AccountRequest::AdminAsk { op, code, .. }) if proto < 22 => {
            frames_for(
                &ClientMessage::Account(AccountRequest::Admin {
                    op: op.clone(),
                    code: code.clone(),
                }),
                proto,
            )
        }
        // l4f's signature is the same; the binding is for a relay that checks it
        ClientMessage::AuthContinue(AuthContinue::DeviceSigBound { signature, .. })
            if proto < 22 =>
        {
            frames_for(
                &ClientMessage::AuthContinue(AuthContinue::DeviceSig {
                    signature: signature.clone(),
                }),
                proto,
            )
        }
        // Each signs another message than the old shape's, and the key replaces a secret:
        // the app makes the old shape itself for an older relay
        ClientMessage::AuthContinue(
            AuthContinue::ResetBound { .. }
            | AuthContinue::ProviderProofBound { .. }
            | AuthContinue::KeySig { .. }
            | AuthContinue::RegisterKey { .. },
        )
        | ClientMessage::Account(
            AccountRequest::KeyChallenge
            | AccountRequest::KeyStepUp { .. }
            | AccountRequest::LoginKeySet { .. },
        ) if proto < 22 => Err(ProtocolError::NotOnThisRelay(proto)),
        // A relay before 24 has no way to drop one key: the old one ages out there (90 days)
        ClientMessage::Account(AccountRequest::DeviceForget { .. }) if proto < 24 => {
            Err(ProtocolError::NotOnThisRelay(proto))
        }
        // The group key (26): its own messages are past every older relay's count
        ClientMessage::Account(
            AccountRequest::SeatKeysPublish { .. }
            | AccountRequest::SelfRowPut { .. }
            | AccountRequest::EpochChainStart { .. }
            | AccountRequest::EpochChainKeys { .. }
            | AccountRequest::SelfRowsList { .. }
            | AccountRequest::RowMakers { .. }
            | AccountRequest::KeptKemPublish { .. },
        ) if proto < 26 => Err(ProtocolError::NotOnThisRelay(proto)),
        // Protocol 28: an older relay has no cameras, no AV1 and no same-clock marker
        ClientMessage::SetChannelOptions { options, .. }
            if proto < 28 && options.cameras.is_some() =>
        {
            Err(ProtocolError::NotOnThisRelay(proto))
        }
        ClientMessage::SetChannelOptions {
            channel_id,
            options,
        } if proto < 28 => old(postcard::to_allocvec(&(
            SET_CHANNEL_OPTIONS,
            SetChannelOptions27 {
                channel_id: *channel_id,
                options: ChannelOptions27::from(options),
            },
        ))?),
        ClientMessage::StartScreenShare {
            source,
            resolution,
            codec,
            ..
        } if proto < 28 => {
            let codec = Codec27::of(*codec).ok_or(ProtocolError::NotOnThisRelay(proto))?;
            old(postcard::to_allocvec(&(
                START_SCREEN_SHARE,
                StartScreenShare27 {
                    source: source.clone(),
                    resolution: *resolution,
                    codec,
                },
            ))?)
        }
        ClientMessage::WatchScreenShare { sharer_user_id, .. } if proto < 28 => {
            old(postcard::to_allocvec(&(
                WATCH_SCREEN_SHARE,
                WatchScreenShare27 {
                    sharer_user_id: *sharer_user_id,
                },
            ))?)
        }
        ClientMessage::EmoteAdd { emote } if proto == 14 => old(postcard::to_allocvec(&(
            EMOTE_ADD,
            EmoteAdd14 {
                emote: Emote14::from(emote),
                len: emote.len,
            },
        ))?),
        ClientMessage::EmoteRemove { names } if proto == 14 => names
            .iter()
            .map(|name| Ok(frame(postcard::to_allocvec(&(EMOTE_REMOVE, name))?)))
            .collect(),
        _ => {
            let payload = postcard::to_allocvec(msg)?;
            let (index, _) = postcard::take_from_bytes::<u32>(&payload)?;
            if index >= client_messages(proto) {
                return Err(ProtocolError::NotOnThisRelay(proto));
            }
            old(payload)
        }
    }
}

/// `decode_server_msg` for a relay at `proto`: an older message comes out in
/// today's shape, with what that relay never said filled in.
pub fn decode_server_msg_from(payload: &[u8], proto: u32) -> Result<ServerMessage, ProtocolError> {
    if proto >= PROTOCOL_VERSION {
        return decode_server_msg(payload);
    }
    let (index, rest) = postcard::take_from_bytes::<u32>(payload)?;
    Ok(match (index, proto) {
        (AUTHENTICATED, ..=12) => postcard::from_bytes::<Authenticated12>(rest)?.into(),
        (AUTHENTICATED, 13) => postcard::from_bytes::<Authenticated13>(rest)?.into(),
        (AUTHENTICATED, 14) => postcard::from_bytes::<Authenticated14>(rest)?.into(),
        (USER_JOINED, ..=15) => ServerMessage::UserJoined {
            user: postcard::from_bytes::<UserJoined15>(rest)?.user.into(),
        },
        (USER_LIST, ..=15) => {
            let l: UserList15 = postcard::from_bytes(rest)?;
            ServerMessage::UserList {
                channel_id: l.channel_id,
                users: l.users.into_iter().map(UserInfo::from).collect(),
            }
        }
        (CHANNEL_USERS, ..=15) => {
            let l: ChannelUsers15 = postcard::from_bytes(rest)?;
            ServerMessage::ChannelUsers {
                channel_id: l.channel_id,
                users: l.users.into_iter().map(UserInfo::from).collect(),
            }
        }
        (EMOTE_LIST, 14) => {
            let list: EmoteList14 = postcard::from_bytes(rest)?;
            ServerMessage::EmoteList {
                stickers: list.stickers,
                emotes: list.emotes.into_iter().map(Emote::from).collect(),
            }
        }
        (DIRECT_MESSAGE, ..=24) => postcard::from_bytes::<Direct24>(rest)?.into(),
        (POKE_RECEIVED, ..=24) => postcard::from_bytes::<Poke24>(rest)?.into(),
        // A struct variant of one field is that field's bytes; 90 is new at 25
        (ADMIN_LOAD, 25) => ServerMessage::AdminLoad {
            report: postcard::from_bytes::<LoadReport25>(rest)?.into(),
        },
        (RESTRICTIONS, 19..=22) => ServerMessage::Restrictions {
            list: postcard::from_bytes::<Restrictions22>(rest)?
                .list
                .into_iter()
                .map(Restriction::from)
                .collect(),
        },
        // Protocol 28: an older relay's channels carry no cameras, its shares no marker
        (CHANNEL_LIST, ..=27) => ServerMessage::ChannelList {
            channels: channels_27(postcard::from_bytes::<ChannelList27>(rest)?.channels),
        },
        (CHANNEL_CREATED, ..=27) => ServerMessage::ChannelCreated {
            channel: postcard::from_bytes::<ChannelCreated27>(rest)?
                .channel
                .into(),
        },
        (CHANNEL_UPDATED, ..=27) => ServerMessage::ChannelUpdated {
            channel: postcard::from_bytes::<ChannelUpdated27>(rest)?
                .channel
                .into(),
        },
        (CHANNEL_LIST_MORE, ..=27) => {
            let l: ChannelListMore27 = postcard::from_bytes(rest)?;
            ServerMessage::ChannelListMore {
                channels: channels_27(l.channels),
                more: l.more,
            }
        }
        (WATCHING_SCREEN_SHARE, ..=27) => {
            let w: WatchingScreenShare27 = postcard::from_bytes(rest)?;
            ServerMessage::WatchingScreenShare {
                sharer_user_id: w.sharer_user_id,
                codec: w.codec.into(),
                same_clock: false,
            }
        }
        (EMOTE_TICKET, 14) => {
            let t: EmoteTicket14 = postcard::from_bytes(rest)?;
            // The app matches a ticket by its hash alone when the name is empty
            ServerMessage::EmoteTicket {
                hash: t.hash,
                name: String::new(),
                ticket: t.ticket,
            }
        }
        _ => decode_server_msg(payload)?,
    })
}

// The old shapes, each as `tests/golden/v<N>.json` recorded it. The renames
// make their traced names match the golden ones.

/// `ChannelInfo` from 1.0 to 1.15 (protocols 12 to 27): no `cameras`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "ChannelInfo")]
struct ChannelInfo27 {
    channel_id: ChannelId,
    name: String,
    description: String,
    max_users: u32,
    user_count: u32,
    has_password: bool,
    created_by: Option<UserId>,
    proximity: ProximityMode,
    hidden: bool,
    anonymous: bool,
    screen_share: bool,
    hide_members: bool,
    text: bool,
    auto_join: bool,
    message_ttl_secs: u32,
    routed: bool,
    announce: bool,
    slow_mode_secs: u32,
    nsfw: bool,
    log: String,
}

impl From<ChannelInfo27> for ChannelInfo {
    /// A relay before 28 carries no cameras, so none of its channels allows one.
    fn from(c: ChannelInfo27) -> ChannelInfo {
        ChannelInfo {
            channel_id: c.channel_id,
            name: c.name,
            description: c.description,
            max_users: c.max_users,
            user_count: c.user_count,
            has_password: c.has_password,
            created_by: c.created_by,
            proximity: c.proximity,
            hidden: c.hidden,
            anonymous: c.anonymous,
            screen_share: c.screen_share,
            hide_members: c.hide_members,
            text: c.text,
            auto_join: c.auto_join,
            message_ttl_secs: c.message_ttl_secs,
            routed: c.routed,
            announce: c.announce,
            slow_mode_secs: c.slow_mode_secs,
            nsfw: c.nsfw,
            log: c.log,
            cameras: false,
        }
    }
}

fn channels_27(list: Vec<ChannelInfo27>) -> Vec<ChannelInfo> {
    list.into_iter().map(ChannelInfo::from).collect()
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "ChannelList")]
struct ChannelList27 {
    channels: Vec<ChannelInfo27>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "ChannelCreated")]
struct ChannelCreated27 {
    channel: ChannelInfo27,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "ChannelUpdated")]
struct ChannelUpdated27 {
    channel: ChannelInfo27,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "ChannelListMore")]
struct ChannelListMore27 {
    channels: Vec<ChannelInfo27>,
    more: bool,
}

/// `ChannelOptions` from 1.0 to 1.15: no `cameras`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "ChannelOptions")]
struct ChannelOptions27 {
    hidden: Option<bool>,
    anonymous: Option<bool>,
    screen_share: Option<bool>,
    hide_members: Option<bool>,
    routed: Option<bool>,
    message_ttl_secs: Option<u32>,
    announce: Option<bool>,
    slow_mode_secs: Option<u32>,
    nsfw: Option<bool>,
}

impl From<&ChannelOptions> for ChannelOptions27 {
    fn from(o: &ChannelOptions) -> ChannelOptions27 {
        ChannelOptions27 {
            hidden: o.hidden,
            anonymous: o.anonymous,
            screen_share: o.screen_share,
            hide_members: o.hide_members,
            routed: o.routed,
            message_ttl_secs: o.message_ttl_secs,
            announce: o.announce,
            slow_mode_secs: o.slow_mode_secs,
            nsfw: o.nsfw,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "SetChannelOptions")]
struct SetChannelOptions27 {
    channel_id: ChannelId,
    options: ChannelOptions27,
}

/// `VideoCodec` from 1.0 to 1.15: no AV1.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename = "VideoCodec")]
enum Codec27 {
    H264,
    H265,
    Vp8,
    Vp9,
}

impl Codec27 {
    /// `None` for AV1, which an older relay could not pass on.
    fn of(codec: VideoCodec) -> Option<Codec27> {
        match codec {
            VideoCodec::H264 => Some(Codec27::H264),
            VideoCodec::H265 => Some(Codec27::H265),
            VideoCodec::Vp8 => Some(Codec27::Vp8),
            VideoCodec::Vp9 => Some(Codec27::Vp9),
            VideoCodec::Av1 => None,
        }
    }
}

impl From<Codec27> for VideoCodec {
    fn from(c: Codec27) -> VideoCodec {
        match c {
            Codec27::H264 => VideoCodec::H264,
            Codec27::H265 => VideoCodec::H265,
            Codec27::Vp8 => VideoCodec::Vp8,
            Codec27::Vp9 => VideoCodec::Vp9,
        }
    }
}

/// The share start from 1.0 to 1.15: no same-clock marker, no AV1.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "StartScreenShare")]
struct StartScreenShare27 {
    source: String,
    resolution: u16,
    codec: Codec27,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "WatchScreenShare")]
struct WatchScreenShare27 {
    sharer_user_id: UserId,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "WatchingScreenShare")]
struct WatchingScreenShare27 {
    sharer_user_id: UserId,
    codec: Codec27,
}

/// `Restriction` from 1.10 to 1.12.0-rc.1: one `by` for the whole row.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "Restriction")]
struct Restriction22 {
    user_id: UserId,
    voice: bool,
    text: bool,
    direct: bool,
    expires_in_secs: Option<u32>,
    by: String,
    reason: String,
}

/// A direct message before 25, which named no account: the app knew it off the lobby.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "EncryptedDirectChatMessage")]
struct Direct24 {
    from_user_id: UserId,
    from_username: String,
    to_user_id: UserId,
    ciphertext: Vec<u8>,
    message_type: u8,
    timestamp: u64,
}

impl From<Direct24> for ServerMessage {
    fn from(m: Direct24) -> ServerMessage {
        ServerMessage::EncryptedDirectChatMessage {
            from_user_id: m.from_user_id,
            from_username: m.from_username,
            to_user_id: m.to_user_id,
            ciphertext: m.ciphertext,
            message_type: m.message_type,
            timestamp: m.timestamp,
            account: None,
        }
    }
}

/// A poke before 25, as `Direct24`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "PokeReceived")]
struct Poke24 {
    from_user_id: UserId,
    from_username: String,
    ciphertext: Vec<u8>,
    message_type: u8,
}

impl From<Poke24> for ServerMessage {
    fn from(m: Poke24) -> ServerMessage {
        ServerMessage::PokeReceived {
            from_user_id: m.from_user_id,
            from_username: m.from_username,
            ciphertext: m.ciphertext,
            message_type: m.message_type,
            account: None,
        }
    }
}

/// The Load view of a relay at 25, which has no edges.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "LoadReport")]
struct LoadReport25 {
    online: u32,
    max_users: u32,
    in_rooms: u32,
    lobby: u32,
    live_lobby: u32,
    shares: Vec<ShareLoad25>,
    video_kbps: u64,
    video_budget_kbps: u64,
    rss_mib: u32,
    cpu_secs: u64,
    udp_dropped: u64,
    last_minute: Vec<String>,
    warnings: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "ShareLoad")]
struct ShareLoad25 {
    channel_id: ChannelId,
    sharer: String,
    viewers: u32,
    cap: u32,
    kbps: u32,
}

impl From<LoadReport25> for LoadReport {
    fn from(r: LoadReport25) -> LoadReport {
        LoadReport {
            online: r.online,
            max_users: r.max_users,
            in_rooms: r.in_rooms,
            lobby: r.lobby,
            live_lobby: r.live_lobby,
            shares: r.shares.into_iter().map(ShareLoad::from).collect(),
            video_kbps: r.video_kbps,
            video_budget_kbps: r.video_budget_kbps,
            rss_mib: r.rss_mib,
            cpu_secs: r.cpu_secs,
            udp_dropped: r.udp_dropped,
            last_minute: r.last_minute,
            warnings: r.warnings,
            edges: vec![],
            groups: vec![],
        }
    }
}

impl From<ShareLoad25> for ShareLoad {
    fn from(s: ShareLoad25) -> ShareLoad {
        ShareLoad {
            channel_id: s.channel_id,
            sharer: s.sharer,
            viewers: s.viewers,
            cap: s.cap,
            kbps: s.kbps,
            on_edges: 0,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "Restrictions")]
struct Restrictions22 {
    list: Vec<Restriction22>,
}

impl From<Restriction22> for Restriction {
    /// The row as that relay meant it: a moderator's `by` for all it holds, and only a row
    /// without one is the wait's, ending when the row does.
    fn from(r: Restriction22) -> Restriction {
        let by = !r.by.is_empty();
        Restriction {
            by_voice: by && r.voice,
            by_text: by && r.text,
            wait_in_secs: if by { None } else { r.expires_in_secs },
            user_id: r.user_id,
            voice: r.voice,
            text: r.text,
            direct: r.direct,
            expires_in_secs: r.expires_in_secs,
            by: r.by,
            reason: r.reason,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "Reset")]
struct Reset12 {
    signature: Vec<u8>,
    auth_secret: Vec<u8>,
    pass_slot: Vec<u8>,
    totp: Option<String>,
    recovery_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "Authenticated")]
struct Authenticated12 {
    user_id: UserId,
    session_id: SessionId,
    accounts: Option<RelayAccounts>,
    account: Option<AccountInfo>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "FileLimits")]
struct FileLimits13 {
    max_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "Authenticated")]
struct Authenticated13 {
    user_id: UserId,
    session_id: SessionId,
    accounts: Option<RelayAccounts>,
    account: Option<AccountInfo>,
    files: Option<FileLimits13>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "EmoteAccess")]
struct EmoteAccess14 {
    token: Secret,
    max_emote_bytes: u32,
    max_sticker_bytes: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "Authenticated")]
struct Authenticated14 {
    user_id: UserId,
    session_id: SessionId,
    accounts: Option<RelayAccounts>,
    account: Option<AccountInfo>,
    files: Option<FileLimits>,
    emotes: Option<EmoteAccess14>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "Emote")]
struct Emote14 {
    name: String,
    hash: [u8; 32],
    sticker: bool,
    pack: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "EmoteAdd")]
struct EmoteAdd14 {
    emote: Emote14,
    len: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "EmoteList")]
struct EmoteList14 {
    stickers: bool,
    emotes: Vec<Emote14>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "EmoteTicket")]
struct EmoteTicket14 {
    hash: [u8; 32],
    ticket: String,
}

/// `UserInfo` from 1.0 to 1.6: no badges.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "UserInfo")]
struct UserInfo15 {
    user_id: UserId,
    username: String,
    channel_id: ChannelId,
    is_muted: bool,
    is_deafened: bool,
    is_screen_sharing: bool,
    is_admin: bool,
    shares_history: bool,
    account: Option<[u8; 16]>,
    is_moderator: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "UserJoined")]
struct UserJoined15 {
    user: UserInfo15,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "UserList")]
struct UserList15 {
    channel_id: ChannelId,
    users: Vec<UserInfo15>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "ChannelUsers")]
struct ChannelUsers15 {
    channel_id: ChannelId,
    users: Vec<UserInfo15>,
}

impl From<UserInfo15> for UserInfo {
    fn from(u: UserInfo15) -> Self {
        UserInfo {
            user_id: u.user_id,
            username: u.username,
            channel_id: u.channel_id,
            is_muted: u.is_muted,
            is_deafened: u.is_deafened,
            is_screen_sharing: u.is_screen_sharing,
            is_admin: u.is_admin,
            shares_history: u.shares_history,
            account: u.account,
            is_moderator: u.is_moderator,
            badges: Vec::new(),
        }
    }
}

impl From<Authenticated12> for ServerMessage {
    fn from(a: Authenticated12) -> Self {
        ServerMessage::Authenticated {
            user_id: a.user_id,
            session_id: a.session_id,
            accounts: a.accounts,
            account: a.account,
            files: None,
            emotes: None,
        }
    }
}

impl From<Authenticated13> for ServerMessage {
    fn from(a: Authenticated13) -> Self {
        ServerMessage::Authenticated {
            user_id: a.user_id,
            session_id: a.session_id,
            accounts: a.accounts,
            account: a.account,
            files: a.files.map(|f| FileLimits {
                max_bytes: f.max_bytes,
                animation_side: ANIMATION_SIDE_DEFAULT,
                animation_mb: ANIMATION_MB_DEFAULT,
            }),
            emotes: None,
        }
    }
}

impl From<Authenticated14> for ServerMessage {
    fn from(a: Authenticated14) -> Self {
        ServerMessage::Authenticated {
            user_id: a.user_id,
            session_id: a.session_id,
            accounts: a.accounts,
            account: a.account,
            files: a.files,
            emotes: a.emotes.map(|e| EmoteAccess {
                token: e.token,
                max_emote_bytes: e.max_emote_bytes,
                max_sticker_bytes: e.max_sticker_bytes,
                // shortcut: 1.4 never sent its cap, so this is its default
                // `max_total_mb`; the relay still refuses past its real one
                max_total_bytes: 32 << 20,
                max_items: MAX_EMOTES as u32,
            }),
        }
    }
}

impl From<Emote14> for Emote {
    fn from(e: Emote14) -> Self {
        // 0 is "unknown" for all three
        Emote {
            name: e.name,
            hash: e.hash,
            sticker: e.sticker,
            pack: e.pack,
            len: 0,
            w: 0,
            h: 0,
        }
    }
}

impl From<&Emote> for Emote14 {
    fn from(e: &Emote) -> Self {
        Emote14 {
            name: e.name.clone(),
            hash: e.hash,
            sticker: e.sticker,
            pack: e.pack.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
