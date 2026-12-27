//! A signed-in account on one connection, without I/O: the stored-message log
//! and the pins (`sync`), remembering this device (`DeviceEnrol`), which user
//! here is which account (from the rosters), and what the front end hears of
//! it all. The desktop client and the browser (through wasm) only carry
//! messages in and out, emit what it says, and keep what it hands them. They
//! used to hold these rules in two copies, and the copies drifted.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use libsignal_protocol::KeyPair;
use serde_json::{json, Value};
use voipc_protocol::conv::{hex, unhex16};
use voipc_protocol::messages::{AccountReply, AccountRequest, ClientMessage};
use voipc_protocol::types::{may_share_history, AccountInfo, ProviderKind, ReportTaker, UserInfo};
use zeroize::Zeroizing;

use crate::account::{
    derive_from_master, kdf_salt, login_key_proof, recovery_text, reset_key, DeviceEnrol, LoginKey,
    PinCheck, SignedIn, Vault,
};
use crate::group_key::{Floor, NamesFloor, SeatKeys};
use crate::group_state::{GkEpoch, GkPins, VaultFloor};
use crate::sync::{AccountSync, Event, FloorPair, KeptGkFloors, KeptPins, LogMemory, Prefs};

/// A device the relay remembers now: what signs this account in there next
/// time, without the password. The host keeps it in its own vault.
pub struct Remembered {
    pub relay_id: [u8; 16],
    pub name: String,
    pub device_id: [u8; 16],
    /// Ed25519, PKCS#8.
    pub device_key: Zeroizing<Vec<u8>>,
    /// The vault's key: a device key opens no slot.
    pub dek: Zeroizing<[u8; 32]>,
}

/// What the host does after a call.
#[derive(Default)]
pub struct Actions {
    pub send: Vec<ClientMessage>,
    /// Front-end events, name and payload, to emit as they are.
    pub emit: Vec<(&'static str, Value)>,
    /// Keep this device's key: the relay remembers it now.
    pub remember: Option<Remembered>,
    /// Keep this for the next run, under this key (`memory_key`): the log's
    /// read cursors moved.
    pub memory: Option<(String, LogMemory)>,
    /// Who it names as readers moved since it last said: a host that keeps that apart.
    pub memory_named: bool,
    /// The account's seat keys, new in the vault: `GroupKeying::seat_keys_changed`.
    pub seat_keys: Option<SeatKeys>,
    /// The group key's vault floors moved: `gk_floors_moved`, then `GroupKeying::floors_in`.
    pub gk_floors: bool,
    /// Past epochs kept history needs (C4): for each, `GroupKeying::past_epoch`, then
    /// `gk_past_in` or `gk_past_none` (an asked one when `GkOut::past_ready` names it), and
    /// `GroupKeying::past_asks` sent.
    pub gk_past: Vec<(String, [u8; 16], u32)>,
}

impl Actions {
    fn sending(send: Vec<ClientMessage>) -> Actions {
        Actions {
            send,
            ..Default::default()
        }
    }

    fn absorb(&mut self, other: Actions) {
        self.send.extend(other.send);
        self.emit.extend(other.emit);
        self.memory = other.memory.or(self.memory.take());
        self.memory_named |= other.memory_named;
        self.seat_keys = other.seat_keys.or(self.seat_keys.take());
        self.gk_floors |= other.gk_floors;
        self.gk_past.extend(other.gk_past);
    }
}

/// A pin decision that came before the pages of pins did.
enum PinWait {
    Identity(u32, Vec<u8>),
    Guest(u32, String),
}

/// Decisions held at most, while a relay sits on the pages.
const PIN_WAIT_MOST: usize = 65_536;

pub struct AccountSession {
    sync: AccountSync,
    /// The relay's protocol, for `may_share_history`.
    proto: u32,
    /// The device's switch, and whether it counts here: `sync` shares by both.
    switch: bool,
    right: bool,
    me: [u8; 16],
    relay_id: [u8; 16],
    name: String,
    dek: Zeroizing<[u8; 32]>,
    /// What the sync asks for first, sent once the connection is up.
    first: Vec<ClientMessage>,
    /// Signed in with the password: this device may be remembered.
    password_based: bool,
    /// The relay knows this device's key (and has not forgotten it since).
    remembered: bool,
    /// The device id this device kept for the account before (`set_held_device`): once a new
    /// key is remembered, the relay drops this one (protocol v24), which nothing can use now.
    held_device: Option<Vec<u8>>,
    /// Those drops still out: a `DeviceForgotten` past them is a device removed, which
    /// rotates the seat keys (§5.11); a re-enrolment's own drop rotates nothing.
    own_forgets: u32,
    /// A role here waits for two-factor codes.
    needs_2fa: bool,
    enrol: Option<DeviceEnrol>,
    /// Who here is which account, and the name they go by (the rosters).
    roster: HashMap<u32, ([u8; 16], String)>,
    /// Conversations purged on request, whose tombstone follows the relay's
    /// `LogPurged` (sent before it, the purge would take it too).
    tombstones: std::collections::HashSet<String>,
    /// A new device asking for the vault's key, until the person answers.
    pairing: Option<Pairing>,
    /// What waits for the pages of pins, and whether they were out when the host looked.
    pin_wait: Vec<PinWait>,
    pins_out: bool,
    /// What this connection's proofs are bound to (`crate::bind`).
    binding: Option<crate::bind::Binding>,
    /// Whether the password is the account's login key here (protocol v22), so a request
    /// that wants it again goes after a `KeyStepUp` (`confirmed`). None: not known, after a
    /// sign-in with a remembered device or a provider; the relay says at the first ask.
    keyed: Option<bool>,
    /// A request waiting for its `KeyStepUp`.
    stepping: Option<Stepping>,
    /// A `LoginKeySet` out: `Some("PasswordChange")` for a new password (its refusal is
    /// that request's), `Some("")` for the move after a sign-in with the secret.
    key_set: Option<&'static str>,
}

/// A request that wants the password again, on an account that is keyed or may be: the key
/// that signs the challenge, the codes, what goes once the step-up held, what goes instead if
/// the relay says the account is not keyed (the request with the password's secret), and the
/// request's name.
struct Stepping {
    key: LoginKey,
    totp: Option<String>,
    recovery_code: Option<String>,
    then: ClientMessage,
    fallback: ClientMessage,
    request: &'static str,
}

/// A pairing this device was asked for (`crate::pair`).
struct Pairing {
    pair: u64,
    commitment: Vec<u8>,
    /// Once the person agreed to look: the key this device answered with, and its
    /// raw bytes as they went out.
    key: Option<(KeyPair, Vec<u8>)>,
    /// Once revealed and checked: what the DEK would be wrapped to.
    ephemeral: Option<Vec<u8>>,
    /// Wrong codes typed so far.
    wrong: u32,
    /// When this step began (ms). One nobody ended goes from `tick`.
    since: u64,
}

impl Pairing {
    /// `account-pair-ended`. `looked`: this device's key went out and no reveal came,
    /// which is how someone trying codes looks from here. `typing`: the field for the
    /// code went away with nothing handed over, which must not pass for the code
    /// being taken while the new device asks about that.
    fn ended(&self) -> (&'static str, Value) {
        (
            "account-pair-ended",
            json!({
                "pair": self.pair,
                "looked": self.key.is_some() && self.ephemeral.is_none(),
                "typing": self.ephemeral.is_some(),
            }),
        )
    }
}

/// A step of a pairing nobody ended: the relay's wait for a person, and a margin.
const PAIR_EXPIRY_MS: u64 = 130_000;
/// How often a wrong code may be typed again before this device says no.
const PAIR_RETRIES: u32 = 3;
/// The relay's numbers (`spend_pair_ask` there), which bind only an honest relay.
const PAIR_ASKS: f64 = 3.0;
const PAIR_ASK_MS: f64 = 600_000.0;

#[derive(Debug, PartialEq)]
enum PairBudget {
    /// Ask the person.
    Ask,
    /// No more for now, and they have not heard so.
    SpentNow,
    Spent,
}

/// What is left of a relay's asks on this device.
struct PairAsks {
    left: f64,
    /// When `left` was counted (ms).
    at: u64,
    told: bool,
}

/// Per relay, for the whole run and not one session: a relay could otherwise start
/// over by dropping the connection.
static PAIR_BUDGETS: LazyLock<Mutex<HashMap<[u8; 16], PairAsks>>> = LazyLock::new(Default::default);

fn spend_pair_ask(relay: [u8; 16], now: u64) -> PairBudget {
    let mut budgets = PAIR_BUDGETS.lock().unwrap_or_else(PoisonError::into_inner);
    let asks = budgets.entry(relay).or_insert(PairAsks {
        left: PAIR_ASKS,
        at: now,
        told: false,
    });
    asks.left = (asks.left + now.saturating_sub(asks.at) as f64 / PAIR_ASK_MS).min(PAIR_ASKS);
    asks.at = now;
    if asks.left >= 1.0 {
        asks.left -= 1.0;
        asks.told = false;
        PairBudget::Ask
    } else if std::mem::replace(&mut asks.told, true) {
        PairBudget::Spent
    } else {
        PairBudget::SpentNow
    }
}

fn pair_declined(pair: u64) -> ClientMessage {
    ClientMessage::Account(AccountRequest::PairDecline { pair })
}

impl AccountSession {
    /// After `Authenticated`: what the sign-in left, the account it is, what
    /// this device kept of the log last time, the device's switch for sharing
    /// with joiners, and the relay's protocol. Tells the front end it signed in,
    /// and whether the switch counts here.
    pub fn start(
        signed: SignedIn,
        info: &AccountInfo,
        memory: LogMemory,
        switch: bool,
        password_based: bool,
        proto: u32,
    ) -> (AccountSession, Actions) {
        let right = may_share_history(proto, true, Some(&info.scopes));
        // Signed in with the password's secret at 22: the password moves to its login key
        // now, signed by the identity over this connection
        let upgrade = match (signed.login_key, signed.binding) {
            (Some(key), Some(b)) if proto >= 22 => {
                Some(ClientMessage::Account(AccountRequest::LoginKeySet {
                    login_key: key.to_vec(),
                    identity_sig: login_key_proof(
                        &signed.identity,
                        &signed.relay_id,
                        &signed.name,
                        &key,
                        None,
                        &b,
                    ),
                    pass_slot: None,
                    web: b.web(),
                }))
            }
            _ => None,
        };
        let keyed = if signed.keyed || upgrade.is_some() {
            Some(true)
        } else if proto >= 22 {
            None
        } else {
            Some(false)
        };
        let (mut sync, mut first) = AccountSync::start(&signed, info.id, memory, switch && right);
        let key_set = upgrade.as_ref().map(|_| "");
        first.extend(upgrade);
        sync.set_protocol(proto);
        // The kept key goes before anything joins a log, so a sharer answering us finds it
        first.extend(sync.kem_first());
        let signed_in = json!({
            "name": signed.name,
            "relay_id": hex(&signed.relay_id),
            "info": info,
            "recovery": signed.recovery,
            "prefs": sync.prefs(),
            "blocks": sync.blocks(),
            // No password was typed: turning codes on asks for it (`totp_enable`)
            "remembered": !password_based,
        });
        let s = AccountSession {
            sync,
            proto,
            switch,
            right,
            me: info.id,
            relay_id: signed.relay_id,
            dek: Zeroizing::new(signed.vault.dek()),
            name: signed.name,
            first,
            password_based,
            remembered: !password_based,
            held_device: None,
            own_forgets: 0,
            needs_2fa: info.needs_2fa,
            enrol: None,
            roster: HashMap::new(),
            tombstones: Default::default(),
            pairing: None,
            pin_wait: Vec::new(),
            pins_out: false,
            binding: signed.binding,
            keyed,
            stepping: None,
            key_set,
        };
        (
            s,
            Actions {
                emit: vec![
                    ("account-signed-in", signed_in),
                    ("share-right", json!({ "may": right })),
                ],
                ..Default::default()
            },
        )
    }

    /// Once the connection is up, and listed (so the front end's commands
    /// find it): what the sync asks first, then the second-factor setup a role
    /// waits for, or else remembering this device.
    pub fn after_connect(&mut self) -> Actions {
        let mut a = Actions::sending(self.sync.pins_first());
        a.send.append(&mut self.first);
        if self.needs_2fa {
            a.send
                .push(ClientMessage::Account(AccountRequest::TotpSetup));
        } else if self.password_based && !self.remembered {
            self.start_enrol(&mut a);
        }
        a
    }

    /// Every couple of seconds while connected (`AccountSync::tick`).
    pub fn tick(&mut self) -> Actions {
        let (send, events) = self.sync.tick();
        let mut a = Actions::sending(send);
        self.events(events, &mut a);
        self.pins_came_in(&mut a);
        // A relay gone quiet must neither hold a question up nor bar the next one
        let now = crate::time::now_millis();
        if let Some(p) = self
            .pairing
            .take_if(|p| now.saturating_sub(p.since) > PAIR_EXPIRY_MS)
        {
            a.send.push(pair_declined(p.pair));
            a.emit.push(p.ended());
        }
        a
    }

    /// The device id of the record this device holds for the account, if any: told before
    /// `after_connect`, so the key it named is dropped once a new one is remembered.
    pub fn set_held_device(&mut self, device_id: Vec<u8>) {
        self.held_device = Some(device_id);
    }

    fn start_enrol(&mut self, a: &mut Actions) {
        // One at a time: a second would sign the first one's challenge.
        if self.enrol.is_some() {
            return;
        }
        let (enrol, ask) = DeviceEnrol::start(self.relay_id);
        self.enrol = Some(enrol);
        a.send.push(ask);
    }

    /// The person agreed to look at `account-pair-look`. Only now does anything go
    /// out: a fresh key, which the relay could not know when the new device committed.
    pub fn pair_look(&mut self, pair: u64) -> Actions {
        let Some(p) = self
            .pairing
            .as_mut()
            .filter(|p| p.pair == pair && p.key.is_none())
        else {
            return Actions::default();
        };
        let (own, nonce) = crate::pair::answer_key();
        p.key = Some((own, nonce.clone()));
        p.since = crate::time::now_millis();
        Actions::sending(vec![ClientMessage::Account(AccountRequest::PairNonce {
            pair,
            nonce,
        })])
    }

    /// The person said no, at either question.
    pub fn pair_decline(&mut self, pair: u64) -> Actions {
        match self.pairing.take_if(|p| p.pair == pair) {
            Some(_) => Actions::sending(vec![pair_declined(pair)]),
            None => Actions::default(),
        }
    }

    /// What the person typed at `account-pair-ask`. The vault's key leaves this
    /// device only if it is the code worked out here, and only to the key that was
    /// committed to before this device's key was known. A wrong one costs a retry,
    /// and past those this device says no and warns: someone may be in between.
    pub fn pair_answer(&mut self, pair: u64, typed: &str) -> Actions {
        let Some(p) = self.pairing.as_mut().filter(|p| p.pair == pair) else {
            return Actions::default();
        };
        let (Some((own, answer)), Some(ephemeral)) = (&p.key, &p.ephemeral) else {
            return Actions::default();
        };
        let typed = typed.trim().replace(' ', "");
        if typed != crate::pair::code(&p.commitment, answer, ephemeral) {
            p.wrong += 1;
            if p.wrong <= PAIR_RETRIES {
                let left = PAIR_RETRIES + 1 - p.wrong;
                return Actions {
                    emit: vec![(
                        "account-pair-ask",
                        json!({ "pair": pair, "left": left, "retry": true }),
                    )],
                    ..Default::default()
                };
            }
            self.pairing = None;
            return Actions {
                send: vec![pair_declined(pair)],
                emit: vec![("account-pair-ended", json!({ "pair": pair, "wrong": true }))],
                ..Default::default()
            };
        }
        let wrapped = crate::pair::wrap_dek(
            own,
            ephemeral,
            &self.dek,
            &self.relay_id,
            &self.name,
            &p.commitment,
        );
        self.pairing = None;
        match wrapped {
            Some(wrapped) => Actions {
                send: vec![ClientMessage::Account(AccountRequest::PairApprove {
                    pair,
                    wrapped,
                })],
                emit: vec![(
                    "account-pair-ended",
                    json!({ "pair": pair, "handed": true }),
                )],
                ..Default::default()
            },
            None => Actions::sending(vec![pair_declined(pair)]),
        }
    }

    /// The pairing replies. `None`: not one.
    fn on_pair_reply(&mut self, reply: &AccountReply) -> Option<Actions> {
        match reply {
            AccountReply::PairAsked { pair, commitment } => {
                // One at a time: the person is looking at the first.
                if self.pairing.is_some() {
                    return Some(Actions::sending(vec![pair_declined(*pair)]));
                }
                let now = crate::time::now_millis();
                match spend_pair_ask(self.relay_id, now) {
                    PairBudget::Ask => {}
                    PairBudget::SpentNow => {
                        return Some(Actions {
                            send: vec![pair_declined(*pair)],
                            emit: vec![("account-pair-limit", json!({}))],
                            ..Default::default()
                        })
                    }
                    PairBudget::Spent => return Some(Actions::sending(vec![pair_declined(*pair)])),
                }
                self.pairing = Some(Pairing {
                    pair: *pair,
                    commitment: commitment.clone(),
                    key: None,
                    ephemeral: None,
                    wrong: 0,
                    since: now,
                });
                Some(Actions {
                    emit: vec![("account-pair-look", json!({ "pair": pair }))],
                    ..Default::default()
                })
            }
            AccountReply::PairRevealed {
                pair,
                ephemeral,
                blind,
            } => {
                // Not before the look, and not twice: that would change the code
                let p = self
                    .pairing
                    .as_mut()
                    .filter(|p| p.pair == *pair && p.key.is_some() && p.ephemeral.is_none())?;
                if !crate::pair::reveal_ok(&p.commitment, ephemeral, blind) {
                    // Not the key it committed to: somebody is in the middle.
                    let ended = p.ended();
                    self.pairing = None;
                    return Some(Actions {
                        send: vec![pair_declined(*pair)],
                        emit: vec![ended],
                        ..Default::default()
                    });
                }
                p.ephemeral = Some(ephemeral.clone());
                p.since = crate::time::now_millis();
                let left = PAIR_RETRIES + 1;
                Some(Actions {
                    emit: vec![(
                        "account-pair-ask",
                        json!({ "pair": pair, "left": left, "retry": false }),
                    )],
                    ..Default::default()
                })
            }
            AccountReply::PairEnded { pair } => {
                let p = self.pairing.take_if(|p| p.pair == *pair)?;
                Some(Actions {
                    emit: vec![p.ended()],
                    ..Default::default()
                })
            }
            _ => None,
        }
    }

    /// Link a provider (`link`), or prove it's you with one you have linked. A
    /// link needs a recent sign-in: `master` is the stretched password, where
    /// the account has one. `ProviderBrowser` answers as `account-reply`.
    pub fn provider_start(
        &mut self,
        kind: ProviderKind,
        link: bool,
        master: Option<&[u8; 32]>,
        totp: Option<String>,
        recovery_code: Option<String>,
    ) -> Actions {
        self.confirmed(
            master,
            (totp, recovery_code),
            "ProviderStart",
            |secret, totp, recovery_code| AccountRequest::ProviderStart {
                kind,
                link,
                secret,
                totp,
                recovery_code,
            },
        )
    }

    /// As for a link. `ProviderUnlinked` answers as `account-reply`.
    pub fn provider_unlink(
        &mut self,
        kind: ProviderKind,
        master: Option<&[u8; 32]>,
        totp: Option<String>,
        recovery_code: Option<String>,
    ) -> Actions {
        self.confirmed(
            master,
            (totp, recovery_code),
            "ProviderUnlink",
            |secret, totp, recovery_code| AccountRequest::ProviderUnlink {
                kind,
                secret,
                totp,
                recovery_code,
            },
        )
    }

    /// Turns two-factor codes on, with what the setup sealed and a first code from the app.
    /// The relay wants a password proven shortly before: `master`, where this session signed in
    /// without one or too long ago. An account that is not keyed cannot prove it here, and the
    /// relay's refusal says so. `TotpEnabled` answers as `account-reply`.
    pub fn totp_enable(
        &mut self,
        sealed: String,
        code: String,
        master: Option<&[u8; 32]>,
    ) -> Actions {
        let enable = ClientMessage::Account(AccountRequest::TotpEnable { sealed, code });
        match master {
            Some(m) if self.may_be_keyed() => {
                self.step_up_then(m, (None, None), "TotpEnable", enable.clone(), enable)
            }
            _ => Actions::sending(vec![enable]),
        }
    }

    /// A request that wants the password again (`master`, stretched) and the second
    /// factor where there is one. On an account that is keyed at 22, or may be, the password
    /// never goes: a challenge, `KeyStepUp` with the login key and the codes, then the
    /// request without them (`on_key_reply`); a relay that says the account is not keyed gets
    /// the request with the password's secret instead. Otherwise that, as before.
    fn confirmed(
        &mut self,
        master: Option<&[u8; 32]>,
        (totp, recovery_code): (Option<String>, Option<String>),
        request: &'static str,
        then: impl Fn(Option<Vec<u8>>, Option<String>, Option<String>) -> AccountRequest,
    ) -> Actions {
        let totp = totp
            .map(|c| c.trim().replace(' ', ""))
            .filter(|c| !c.is_empty());
        let recovery_code = recovery_code
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());
        let fallback =
            ClientMessage::Account(then(secret_of(master), totp.clone(), recovery_code.clone()));
        match master {
            Some(m) if self.may_be_keyed() => {
                let keyed = ClientMessage::Account(then(None, None, None));
                self.step_up_then(m, (totp, recovery_code), request, keyed, fallback)
            }
            // Not keyed, as the relay said: the password the old way, and then it moves
            Some(m) if self.proto >= 22 => {
                let mut send = vec![fallback];
                send.extend(self.move_to_key(&LoginKey::from_master(m), request));
                Actions::sending(send)
            }
            _ => Actions::sending(vec![fallback]),
        }
    }

    /// Behind a request that proves the password with its secret (a relay at 22, an account
    /// not keyed yet): the password moves to its login key, as after a sign-in with it. An
    /// account that signs in only by a remembered device or a provider gets there too. The
    /// relay takes it only once that request held (`by_secret`); refused, it stays as it was.
    fn move_to_key(&mut self, key: &LoginKey, request: &str) -> Option<ClientMessage> {
        // A new password moves with its own key; a deleted account has none to move; turning
        // codes on carries no secret that would prove it
        if matches!(request, "PasswordChange" | "DeleteAccount" | "TotpEnable")
            || self.key_set.is_some()
        {
            return None;
        }
        let b = self.binding?;
        let login_key = key.public_key();
        self.key_set = Some("");
        Some(ClientMessage::Account(AccountRequest::LoginKeySet {
            login_key: login_key.to_vec(),
            identity_sig: login_key_proof(
                self.sync.identity(),
                &self.relay_id,
                &self.name,
                &login_key,
                None,
                &b,
            ),
            pass_slot: None,
            web: b.web(),
        }))
    }

    /// Whether a request that wants the password may have to go as a step-up (22).
    fn may_be_keyed(&self) -> bool {
        self.proto >= 22 && self.keyed != Some(false)
    }

    /// The challenge asked for, and what the step-up then sends (`then`) or the relay's
    /// "not keyed" makes it send (`fallback`).
    fn step_up_then(
        &mut self,
        master: &[u8; 32],
        (totp, recovery_code): (Option<String>, Option<String>),
        request: &'static str,
        then: ClientMessage,
        fallback: ClientMessage,
    ) -> Actions {
        if self.binding.is_none() {
            return self.refusal(request, NO_BINDING);
        }
        self.stepping = Some(Stepping {
            key: LoginKey::from_master(master),
            totp,
            recovery_code,
            then,
            fallback,
            request,
        });
        Actions::sending(vec![ClientMessage::Account(AccountRequest::KeyChallenge)])
    }

    /// The page hears `reason` as the answer to `request`.
    fn refusal(&self, request: &str, reason: &str) -> Actions {
        Actions {
            emit: vec![(
                "account-reply",
                json!({ "Error": { "request": request, "reason": reason } }),
            )],
            ..Default::default()
        }
    }

    /// The login key's replies (protocol v22): the challenge signed, the step-up's request
    /// sent, a refusal on the page as the request's own, the move to the key done.
    fn on_key_reply(&mut self, reply: &AccountReply) -> Option<Actions> {
        match reply {
            AccountReply::KeyChallenge { challenge } => {
                let st = self.stepping.as_ref()?;
                // The relay holds a key for the account: it is keyed
                self.keyed = Some(true);
                let Some(b) = self.binding else {
                    let request = self.stepping.take()?.request;
                    return Some(self.refusal(request, NO_BINDING));
                };
                Some(Actions::sending(vec![ClientMessage::Account(
                    AccountRequest::KeyStepUp {
                        challenge: challenge.clone(),
                        signature: st.key.sign(&self.relay_id, &self.name, challenge, &b),
                        totp: st.totp.clone(),
                        recovery_code: st.recovery_code.clone(),
                        web: b.web(),
                    },
                )]))
            }
            AccountReply::SteppedUp => {
                let st = self.stepping.take()?;
                Some(Actions::sending(vec![st.then]))
            }
            // Not keyed yet (signed in another way than with the password): the request
            // goes with the password's secret, as on a relay before 22
            AccountReply::Error { request, reason }
                if request == "KeyChallenge" && reason == voipc_protocol::messages::NOT_KEYED =>
            {
                let st = self.stepping.take()?;
                self.keyed = Some(false);
                if st.request == "PasswordChange" {
                    self.key_set = None;
                }
                let mut send = vec![st.fallback];
                send.extend(self.move_to_key(&st.key, st.request));
                Some(Actions::sending(send))
            }
            AccountReply::Error { request, reason }
                if request == "KeyChallenge" || request == "KeyStepUp" =>
            {
                let st = self.stepping.take()?;
                if st.request == "PasswordChange" {
                    self.key_set = None;
                }
                Some(self.refusal(st.request, reason))
            }
            AccountReply::LoginKeySaved => {
                self.key_set = None;
                self.keyed = Some(true);
                Some(Actions::default())
            }
            AccountReply::Error { request, reason } if request == "LoginKeySet" => {
                match self.key_set.take()? {
                    // The move after a sign-in: the account stays as it was. Refused for its
                    // connection, the sign-in before it went through a server in between,
                    // which read the password's old proof: the person hears it (rc.2 device run)
                    "" => {
                        self.keyed = Some(false);
                        if reason == crate::bind::NOT_THIS_CONNECTION {
                            return Some(self.refusal("LoginKeySet", MOVE_INTERCEPTED));
                        }
                        Some(Actions::default())
                    }
                    r => Some(self.refusal(r, reason)),
                }
            }
            _ => None,
        }
    }

    /// The account's name here.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// One `AccountReply`. What none of this answers goes to the front end
    /// as `account-reply`.
    pub fn on_reply(&mut self, reply: &AccountReply) -> Actions {
        // A numbered answer (`AdminAsk`, protocol v22): what it holds, as any other, and its
        // number goes to the page with it. One that does not decode is nobody's
        if let AccountReply::Asked { ask, reply } = reply {
            let Ok(inner) = voipc_protocol::codec::decode_asked(reply) else {
                return Actions::default();
            };
            let mut a = self.on_reply(&inner);
            for (name, value) in a.emit.iter_mut() {
                if let (&mut "account-reply", Value::Object(fields)) = (name, value) {
                    fields.insert("ask".into(), (*ask).into());
                }
            }
            return a;
        }
        if let Some(actions) = self.on_pair_reply(reply) {
            return actions;
        }
        if let Some(actions) = self.on_key_reply(reply) {
            return actions;
        }
        if let Some(next) = self.enrol.as_ref().and_then(|e| e.on_reply(reply)) {
            return Actions::sending(vec![next]);
        }
        if let Some((send, events)) = self.sync.on_reply(reply) {
            let mut a = Actions::sending(send);
            self.events(events, &mut a);
            self.pins_came_in(&mut a);
            return a;
        }
        let mut a = Actions::default();
        match reply {
            AccountReply::DeviceAdded => {
                if let Some(e) = self.enrol.take() {
                    self.remembered = true;
                    let held = self.held_device.replace(e.key.device_id.to_vec());
                    if let Some(old) = held.filter(|old| {
                        self.proto >= 24 && old.as_slice() != e.key.device_id.as_slice()
                    }) {
                        self.own_forgets += 1;
                        a.send
                            .push(ClientMessage::Account(AccountRequest::DeviceForget {
                                device_id: old,
                            }));
                    }
                    a.remember = Some(Remembered {
                        relay_id: self.relay_id,
                        name: self.name.clone(),
                        device_id: e.key.device_id,
                        device_key: Zeroizing::new(e.key.pkcs8().to_vec()),
                        dek: self.dek.clone(),
                    });
                }
            }
            // Codes on: the relay forgot every device key of the account, and
            // a role that waited for them counts now.
            AccountReply::TotpEnabled { .. } => {
                self.remembered = false;
                self.held_device = None;
                self.needs_2fa = false;
            }
            // A new password forgets every device key, this one's too: the
            // person just typed the password, so remember this device again.
            AccountReply::PasswordChanged => {
                self.remembered = false;
                self.held_device = None;
                self.password_based = true;
                if !self.needs_2fa {
                    self.start_enrol(&mut a);
                }
                a.absorb(self.seat_keys_rotate());
            }
            AccountReply::Info(info) => {
                self.needs_2fa = info.needs_2fa;
                // Also where it signed in with the device's key: `remembered` is off there only
                // once codes went on, which dropped that key
                if !info.needs_2fa && !self.remembered {
                    self.start_enrol(&mut a);
                }
                let right = may_share_history(self.proto, true, Some(&info.scopes));
                if right != self.right {
                    self.right = right;
                    self.sync.set_share(self.switch && right);
                    a.emit.push(("share-right", json!({ "may": right })));
                    // The relay clears the flag by itself, and never sets it
                    if right && self.switch {
                        a.send
                            .push(ClientMessage::SetHistorySharing { enabled: true });
                    }
                }
            }
            // Housekeeping the person never asked for: a key already gone is no news
            AccountReply::DeviceForgotten => {
                if self.own_forgets > 0 {
                    self.own_forgets -= 1;
                    return a;
                }
                // Another device of the account was removed: it may be lost (§5.11)
                a.absorb(self.seat_keys_rotate());
                return a;
            }
            AccountReply::Error { request, .. } if request == "DeviceForget" => {
                self.own_forgets = self.own_forgets.saturating_sub(1);
                return a;
            }
            AccountReply::Error { request, .. } if request.starts_with("Device") => {
                self.enrol = None
            }
            // Our entries in `conv` are gone from the relay: a tombstone
            // tells the readers' devices to drop their copies too.
            AccountReply::LogPurged {
                conv: Some(conv), ..
            } if self.tombstones.remove(conv) => {
                let now = crate::time::now_millis();
                let tomb = crate::envelope::purge_envelope(&crate::envelope::new_message_id(), now);
                match voipc_protocol::conv::dm_parties(conv) {
                    Some((x, y)) => a.send.extend(self.sync.send_dm(
                        if x == self.me { y } else { x },
                        tomb,
                        now,
                        None,
                    )),
                    None => a.send.extend(self.sync.send_channel(conv, tomb, now, None)),
                }
            }
            // From 22 the code the app shows is its own, from its end of the connection;
            // a browser shows the relay's, having nothing else (W1-24)
            AccountReply::ProviderBrowser { url, code } if self.proto >= 22 => {
                let code = match self.binding {
                    // Only from l4f's own form of the address (see `provider_page_exact`)
                    Some(crate::bind::Binding::Tls(x))
                        if crate::account::provider_page_exact(url) =>
                    {
                        crate::bind::provider_code(&x, url.as_bytes())
                    }
                    Some(crate::bind::Binding::Tls(_)) => {
                        a.emit.push((
                            "account-reply",
                            json!({ "Error": {
                                "request": "ProviderStart",
                                "reason": crate::account::PAGE_NOT_EXACT,
                            }}),
                        ));
                        return a;
                    }
                    Some(crate::bind::Binding::Web) => code.clone(),
                    None => {
                        a.emit.push((
                            "account-reply",
                            json!({ "Error": {
                                "request": "ProviderStart",
                                "reason": "This connection cannot be checked. Nothing was opened.",
                            }}),
                        ));
                        return a;
                    }
                };
                a.emit.push((
                    "account-reply",
                    json!({ "ProviderBrowser": { "url": url, "code": code } }),
                ));
                return a;
            }
            _ => {}
        }
        a.emit.push((
            "account-reply",
            serde_json::to_value(reply).unwrap_or(Value::Null),
        ));
        a
    }

    /// The pages are in: the decisions that waited for them.
    fn pins_came_in(&mut self, a: &mut Actions) {
        if self.pin_wait.is_empty() || !self.sync.pins_in() {
            return;
        }
        for wait in std::mem::take(&mut self.pin_wait) {
            a.absorb(match wait {
                PinWait::Identity(user_id, key) => self.check_identity(user_id, &key),
                PinWait::Guest(user_id, name) => self.note_person(user_id, None, &name),
            });
        }
    }

    /// Takes over what an earlier connection of this account kept (`keep_pins`), before the
    /// host asks `pins_in`.
    pub fn adopt_pins(&mut self, kept: KeptPins) {
        self.sync.adopt_pins(kept);
    }

    /// What this connection hands the next, in memory: an app that stays up reads again only
    /// the pages whose generation moved.
    pub fn keep_pins(&self) -> Option<KeptPins> {
        self.sync.keep_pins()
    }

    /// Whether the pages of pins are in. If not, the host holds the live path's key jobs,
    /// and asks `take_pins_in` after each reply.
    pub fn pins_in(&mut self) -> bool {
        let pins_in = self.sync.pins_in();
        self.pins_out |= !pins_in;
        pins_in
    }

    /// `true` once, when pages that were out have come in: the key jobs go on.
    pub fn take_pins_in(&mut self) -> bool {
        self.sync.pins_in() && std::mem::take(&mut self.pins_out)
    }

    /// Whatever pins were not saved yet, now: the person is leaving (`AccountSync::flush_pins`).
    pub fn flush_pins(&mut self) -> Actions {
        let mut send = self.sync.flush_pins();
        send.extend(self.sync.gk_flush());
        Actions::sending(send)
    }

    /// Whether all of that is stored: a sign-out waits a moment for it.
    pub fn pins_saved(&self) -> bool {
        self.sync.pins_saved() && self.sync.gk_saved()
    }

    // ── the group key (plan 3d, 3e) ──

    /// `ServerMessage::GroupKeys`, at the relay's clock `relay_clock` (unix seconds): the
    /// floors are read and the seat keys made, rotated or published. The seat keys go to
    /// `GkStart::seat_keys` (`Actions::seat_keys`). `reset`: the first sign-in with the group
    /// key on since a reset with the recovery key, whose seat keys rotate before anything
    /// else (§5.11): the old keys are neither published again nor handed to `GroupKeying`
    /// (RV q8-q11). The host's one way in, so none can rotate after the old keys went out.
    pub fn gk_begin(&mut self, on: bool, relay_clock: u64, reset: bool) -> Actions {
        let mut a = Actions::sending(self.sync.gk_begin(on, relay_clock, reset));
        self.gk_news(&mut a);
        a
    }

    /// The account's book, for `GkCtx::pins`.
    pub fn gk_pins(&mut self) -> &mut dyn GkPins {
        &mut self.sync
    }

    /// A stored group's vault floor, for `GroupKeying::track`.
    pub fn gk_floor(&mut self, group: &str) -> VaultFloor {
        self.sync.gk_floor(group)
    }

    /// After `Actions::gk_floors`: the floors for `GroupKeying::floors_in`, of tracked groups.
    pub fn gk_floors_moved(&mut self, tracked: &[String]) -> Vec<(String, Option<FloorPair>)> {
        self.sync.gk_floors_moved(tracked)
    }

    /// `GkOut::vault_floors`.
    pub fn gk_put_floors(&mut self, floors: Vec<(String, Floor, Option<NamesFloor>)>) -> Actions {
        Actions::sending(self.sync.gk_put_floors(floors))
    }

    /// `GkOut::self_rows`.
    pub fn gk_self_rows(&mut self, rows: Vec<voipc_protocol::gk::SelfRowIn>) -> Actions {
        Actions::sending(self.sync.gk_self_rows(rows))
    }

    /// `ServerMessage::EpochReseated`.
    pub fn gk_reseated(&mut self, n: u32, left: u32) -> Actions {
        Actions::sending(self.sync.gk_reseated(n, left))
    }

    /// `GkOut::seat_keys_wanted`: the seat keys published again.
    pub fn seat_keys_wanted(&mut self) -> Actions {
        Actions::sending(self.sync.seat_keys_wanted())
    }

    /// The seat keys rotate (§5.11): on a password change and a device removed by itself.
    pub fn seat_keys_rotate(&mut self) -> Actions {
        let mut a = Actions::sending(self.sync.seat_keys_rotate());
        self.gk_news(&mut a);
        a
    }

    /// What this connection hands the next of the group key's floors.
    pub fn keep_gk(&self) -> Option<KeptGkFloors> {
        self.sync.keep_gk()
    }

    /// Takes over what an earlier connection kept, before `gk_on`.
    pub fn adopt_gk(&mut self, kept: KeptGkFloors) {
        self.sync.adopt_gk(kept);
    }

    /// A direct message came from `user_id`: their pin keeps the half open channels cannot fill.
    pub fn note_direct(&mut self, user_id: u32) {
        if let Some((account, _)) = self.roster.get(&user_id) {
            self.sync.reserve_pin(*account);
        }
    }

    /// Accounts met in a gated channel: the same.
    pub fn note_gated_people(&mut self, accounts: &[[u8; 16]]) {
        for account in accounts {
            self.sync.reserve_pin(*account);
        }
    }

    /// A channel log with a gate: who is met in it counts as in `note_gated_people`.
    pub fn note_gated_log(&mut self, conv: &str) {
        self.sync.note_gated_log(conv);
    }

    /// The person opened `user_id`'s safety number: their pin is kept, and goes now.
    pub fn verified(&mut self, user_id: u32) -> Actions {
        match self.roster.get(&user_id) {
            Some((account, _)) => Actions::sending(self.sync.verified_pin(*account)),
            None => Actions::default(),
        }
    }

    fn events(&mut self, events: Vec<Event>, a: &mut Actions) {
        let mut read = self.sync.take_memory_changed();
        for e in events {
            read |= e.reads();
            match &e {
                Event::IdentityChanged {
                    account,
                    name,
                    replaced,
                } => self.identity_changed(account, name, *replaced, a),
                _ => a.emit.extend(e.to_wire()),
            }
        }
        if read {
            a.memory = Some((self.memory_key(), self.sync.memory()));
            a.memory_named = self.sync.take_named_changed();
        }
        self.gk_news(a);
    }

    /// What the group key's part of the sync has for the host.
    fn gk_news(&mut self, a: &mut Actions) {
        if let Some(keys) = self.sync.take_seat_keys() {
            a.seat_keys = Some(keys);
        }
        a.gk_floors |= self.sync.take_gk_news();
        a.gk_past.extend(self.sync.take_gk_past());
    }

    /// A past epoch's key `GroupKeying::past_epoch` gave (`Actions::gk_past`): what kept
    /// history sealed under it opens.
    pub fn gk_past_in(&mut self, ep: &GkEpoch) -> Actions {
        let (send, events) = self.sync.gk_past_in(ep);
        let mut a = Actions::sending(send);
        self.events(events, &mut a);
        a
    }

    /// A past epoch `GroupKeying::past_epoch` cannot give (`PastEpoch::Unknown`).
    pub fn gk_past_none(&mut self, group: &str, gen: [u8; 16], epoch: u32) -> Actions {
        Actions::sending(self.sync.gk_past_none(group, gen, epoch))
    }

    /// Told by user id where they are here, else by name: they may be away,
    /// and a change nobody hears of is pinned all the same.
    fn identity_changed(&self, account: &[u8; 16], name: &str, replaced: bool, a: &mut Actions) {
        let here: Vec<u32> = self
            .roster
            .iter()
            .filter(|(_, (acc, _))| acc == account)
            .map(|(u, _)| *u)
            .collect();
        if here.is_empty() {
            a.emit.push((
                "identity-key-changed",
                json!({ "user_id": null, "name": name, "replaced": replaced }),
            ));
        }
        for user_id in here {
            a.emit.push((
                "identity-key-changed",
                json!({ "user_id": user_id, "name": name, "replaced": replaced }),
            ));
        }
    }

    /// The accounts in a roster (`UserList`, `UserJoined`, `ChannelUsers`),
    /// for the pins and for keeping copies of direct messages to them. The
    /// relay never sends an account behind a pseudonym. A name this account
    /// first met as an account, shown now as a guest, is a warning: an honest
    /// relay with accounts never lets a guest use an account's name.
    pub fn note_roster(&mut self, users: &[UserInfo]) -> Actions {
        let mut a = Actions::default();
        for u in users {
            a.emit
                .extend(self.note_person(u.user_id, u.account, &u.username).emit);
        }
        a
    }

    /// One person, as a row of a roster does: on the live path a post, a session ask or
    /// `KeysOwed` may be the first anyone says of them, and an id off the roster goes
    /// unchecked against the pins.
    pub fn note_person(&mut self, user_id: u32, account: Option<[u8; 16]>, name: &str) -> Actions {
        let mut a = Actions::default();
        match account {
            Some(account) => {
                self.roster.insert(user_id, (account, name.to_string()));
            }
            None if !self.sync.pins_in() => {
                if self.pin_wait.len() < PIN_WAIT_MOST {
                    self.pin_wait
                        .push(PinWait::Guest(user_id, name.to_string()));
                }
            }
            None if self.sync.knows_name(name) => {
                a.emit.push((
                    "identity-key-changed",
                    json!({ "user_id": user_id, "name": name, "as_guest": true }),
                ));
            }
            None => {}
        }
        a
    }

    /// The account signed in on this connection: what its kept sessions go by, with the server.
    pub fn account_id(&self) -> [u8; 16] {
        self.me
    }

    /// The account the rosters say `user_id` is.
    pub fn account_of(&self, user_id: u32) -> Option<[u8; 16]> {
        self.roster.get(&user_id).map(|(account, _)| *account)
    }

    /// An identity `user_id` showed — in a pre-key bundle, or in a session
    /// they opened (`VoipcIdentityStore::take_seen`) — against the pins.
    pub fn check_identity(&mut self, user_id: u32, key: &[u8]) -> Actions {
        if !self.sync.pins_in() {
            if self.pin_wait.len() < PIN_WAIT_MOST {
                self.pin_wait.push(PinWait::Identity(user_id, key.to_vec()));
            }
            return Actions::default();
        }
        let Some((account, name)) = self.roster.get(&user_id).cloned() else {
            return Actions::default();
        };
        let (check, send) = self.sync.check_peer(&account, &name, key);
        let mut a = Actions::sending(send);
        if check.warns() {
            a.emit.push(("identity-key-changed", json!({ "user_id": user_id, "name": name, "new_identity_key": key, "replaced": check == PinCheck::Replaced })));
        }
        a
    }

    /// A direct message to `user_id`, kept for them too when cloud copies are
    /// on and they signed in to an account.
    pub fn outgoing_dm(
        &mut self,
        user_id: u32,
        envelope: Vec<u8>,
        sent_at: u64,
        ttl_secs: Option<u32>,
    ) -> Actions {
        match self.roster.get(&user_id).map(|(peer, _)| *peer) {
            Some(peer) => {
                self.sync.reserve_pin(peer);
                Actions::sending(self.sync.send_dm(peer, envelope, sent_at, ttl_secs))
            }
            None => Actions::default(),
        }
    }

    /// A direct message for an account that is away (`account_hex`): kept in
    /// the stored log only, which is the one way it reaches them. `once`: a
    /// report its writer chose to keep sealed for them, whatever cloud copies
    /// say; everything else needs those on.
    pub fn kept_dm(
        &mut self,
        account_hex: &str,
        envelope: Vec<u8>,
        sent_at: u64,
        ttl_secs: Option<u32>,
        once: bool,
    ) -> Result<Actions, String> {
        if !self.cloud() && !once {
            return Err("They are away, and your messages are not kept on this server".into());
        }
        let peer = unhex16(account_hex).ok_or("not an account id")?;
        Ok(Actions::sending(
            self.sync.keep_dm(peer, envelope, sent_at, ttl_secs),
        ))
    }

    /// Who the relay says takes reports. Someone in a hidden channel is on no
    /// roster, and without this their identity would go unchecked against the
    /// pins, and no copy be kept for them. Noted before anything is sent to them.
    pub fn note_takers(&mut self, takers: &[ReportTaker]) {
        for t in takers {
            if let (Some(user_id), Some(account)) = (t.user_id, t.account) {
                self.roster.insert(user_id, (account, t.name.clone()));
            }
        }
    }

    /// A message written in a channel with log `log` (`ChannelInfo::log`;
    /// empty: none), kept for its members too.
    pub fn outgoing_channel(
        &mut self,
        log: &str,
        envelope: Vec<u8>,
        sent_at: u64,
        ttl_secs: Option<u32>,
    ) -> Actions {
        if log.is_empty() {
            return Actions::default();
        }
        Actions::sending(self.sync.send_channel(log, envelope, sent_at, ttl_secs))
    }

    /// A post the group key let out in a channel with log `log` (`GkOut::released`), under
    /// the epoch it went under: its kept copy goes on a gk chain of that epoch (C4).
    pub fn outgoing_channel_gk(
        &mut self,
        log: &str,
        envelope: Vec<u8>,
        sent_at: u64,
        ttl_secs: Option<u32>,
        ep: GkEpoch,
    ) -> Actions {
        Actions::sending(
            self.sync
                .send_channel_gk(log, envelope, sent_at, ttl_secs, ep),
        )
    }

    /// In a channel with log `conv`: keep it, and read what it kept.
    pub fn enter(&mut self, conv: &str) -> Actions {
        Actions::sending(self.sync.enter(conv))
    }

    /// A channel that slept came on screen: read what was kept meanwhile.
    pub fn read_now(&mut self, conv: &str) -> Actions {
        Actions::sending(self.sync.read_now(conv))
    }

    /// In these channels' logs, newly followed: keep them in one frame, and read them.
    pub fn enter_many(&mut self, convs: &[String]) -> Actions {
        Actions::sending(self.sync.enter_many(convs))
    }

    /// `user_id` left channel log `conv`, or was put out of it (`MemberGone`).
    pub fn member_gone(&mut self, conv: &str, user_id: u32) {
        let account = self.roster.get(&user_id).map(|(account, _)| *account);
        self.sync.member_gone(conv, account);
    }

    /// Whether a direct message to `user_id` that did not arrive is kept for
    /// them all the same (`DirectMessageUndelivered`).
    /// Out of channel log `conv` (`AccountSync::leave`).
    pub fn leave(&mut self, conv: &str, tell: bool) -> Actions {
        Actions::sending(self.sync.leave(conv, tell))
    }

    pub fn kept_for(&self, user_id: u32) -> bool {
        self.cloud() && self.roster.contains_key(&user_id) && !self.sync.copy_refused()
    }

    /// The safety number with `user_id`: our identity `own_key`, their pinned
    /// one, and `live`, the key the session with them runs on. One that is
    /// not the pinned key was never checked against it, so there is no number.
    pub fn safety_number(
        &self,
        user_id: u32,
        own_key: &[u8],
        live: Option<&[u8]>,
    ) -> Result<String, String> {
        let (peer, _) = self
            .roster
            .get(&user_id)
            .ok_or("They are not signed in to an account")?;
        if !self.sync.pins_in() {
            return Err("Still reading who you have met here. Try again in a moment.".into());
        }
        let pinned = self
            .sync
            .pinned(peer)
            .ok_or("Their identity has not been seen yet")?;
        if live.is_some_and(|l| l != pinned) {
            return Err("Their identity changed: the conversation runs on another key than the one pinned. Reconnect, then verify again.".into());
        }
        crate::account::safety_number(&self.me, own_key, peer, pinned)
            .ok_or_else(|| "could not compute the safety number".into())
    }

    /// Deletes what this account wrote to the stored logs: in `conv` (then a
    /// tombstone asks the readers' devices to drop their copies too), or
    /// (None) everywhere, where the copies already read stay.
    pub fn purge(&mut self, conv: Option<&str>) -> Actions {
        if let Some(c) = conv {
            self.tombstones.insert(c.to_string());
        }
        Actions::sending(vec![ClientMessage::Account(AccountRequest::LogPurge {
            conv: conv.map(str::to_string),
        })])
    }

    /// Deletes this account, from `stretch` of its password and the second
    /// factor where it has one. `AccountDeleted` answers; the relay then
    /// closes the connection.
    pub fn delete_account(
        &mut self,
        master: Option<&[u8; 32]>,
        totp: Option<String>,
        recovery_code: Option<String>,
    ) -> Actions {
        self.confirmed(
            master,
            (totp, recovery_code),
            "DeleteAccount",
            |secret, totp, recovery_code| AccountRequest::DeleteAccount {
                secret: secret.unwrap_or_default(),
                totp,
                recovery_code,
            },
        )
    }

    /// The PBKDF2 salt for this account's passwords (`account::stretch`).
    pub fn kdf_salt(&self) -> String {
        kdf_salt(&self.relay_id, &self.name)
    }

    /// A new password, from `stretch` of the old one and of the new one, and
    /// the second factor where the account has one. The vault's password
    /// slot is wrapped again for the new one; the DEK and the recovery slot
    /// stay. `PasswordChanged` answers it; every other device is signed out.
    pub fn password_change(
        &mut self,
        old_master: &[u8; 32],
        new_master: &[u8; 32],
        totp: Option<String>,
        recovery_code: Option<String>,
    ) -> Actions {
        let (old, new) = (
            derive_from_master(old_master),
            derive_from_master(new_master),
        );
        let vault = Vault::from_dek(self.relay_id, &self.name, *self.dek);
        let totp = totp
            .map(|c| c.trim().replace(' ', ""))
            .filter(|c| !c.is_empty());
        let recovery_code = recovery_code
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());
        let slot = vault.pass_slot(&new.vault_key).v;
        let legacy = ClientMessage::Account(AccountRequest::PasswordChange {
            old_secret: old.auth_secret.to_vec(),
            new_secret: new.auth_secret.to_vec(),
            pass_slot: slot.clone(),
            totp: totp.clone(),
            recovery_code: recovery_code.clone(),
        });
        // Keyed, or maybe (22): the old key steps up, then the new key goes in, signed by the
        // identity with the new slot over this connection. Neither secret goes. An account
        // that is not keyed yet changes the old way.
        if self.may_be_keyed() {
            let Some(b) = self.binding else {
                return self.refusal("PasswordChange", NO_BINDING);
            };
            let key = LoginKey::from_master(new_master).public_key();
            let identity_sig = login_key_proof(
                self.sync.identity(),
                &self.relay_id,
                &self.name,
                &key,
                Some(&slot),
                &b,
            );
            self.key_set = Some("PasswordChange");
            let keyed = ClientMessage::Account(AccountRequest::LoginKeySet {
                login_key: key.to_vec(),
                identity_sig,
                pass_slot: Some(slot),
                web: b.web(),
            });
            return self.step_up_then(
                old_master,
                (totp, recovery_code),
                "PasswordChange",
                keyed,
                legacy,
            );
        }
        Actions::sending(vec![legacy])
    }

    /// A new recovery key, confirmed by the password (and the second factor
    /// where the account has one), with the text to show once. It also gives
    /// an account made before 1.3 its reset key (`slot.reset`), so only the
    /// recovery key resets its password from then on (S-006).
    pub fn recovery_key_new(
        &mut self,
        master: Option<&[u8; 32]>,
        totp: Option<String>,
        recovery_code: Option<String>,
    ) -> (Actions, String) {
        let recovery = Zeroizing::new(crate::aead::random::<32>());
        let vault = Vault::from_dek(self.relay_id, &self.name, *self.dek);
        let recovery_slot = vault.recovery_slot(&recovery).v;
        let reset = reset_key(&recovery, &self.relay_id, &self.name).to_vec();
        let a = self.confirmed(
            master,
            (totp, recovery_code),
            "RecoveryKeyNew",
            |secret, totp, recovery_code| AccountRequest::RecoveryKeyNew {
                secret: secret.unwrap_or_default(),
                recovery_slot: recovery_slot.clone(),
                reset_key: reset.clone(),
                totp,
                recovery_code,
            },
        );
        (a, recovery_text(&recovery))
    }

    pub fn cloud(&self) -> bool {
        self.sync.prefs().cloud
    }

    pub fn prefs(&self) -> Prefs {
        self.sync.prefs()
    }

    pub fn set_prefs(&mut self, prefs: Prefs) -> Actions {
        Actions::sending(self.sync.set_prefs(prefs))
    }

    /// Blocks or unblocks the person `key` names (`AccountSync::set_block`), and
    /// tells the front end who is blocked now. `Err` says why the list could not
    /// be kept. Nothing here reaches the person, and the relay gets one sealed item.
    pub fn set_block(&mut self, key: &str, label: &str, on: bool) -> Result<Actions, String> {
        let mut a = Actions::sending(self.sync.set_block(key, label, on)?);
        a.emit
            .push(("account-blocks", json!({ "blocks": self.sync.blocks() })));
        Ok(a)
    }

    /// The device's switch moved.
    pub fn set_share(&mut self, switch: bool) {
        self.switch = switch;
        self.sync.set_share(switch && self.right);
    }

    /// Whether the switch counts on this connection.
    pub fn may_share(&self) -> bool {
        self.right
    }

    /// Where the host keeps `Actions::memory` (and finds it for `start`).
    pub fn memory_key(&self) -> String {
        memory_key(&self.relay_id, &self.name)
    }
}

/// Said instead of a proof when the host gave the session no binding.
const NO_BINDING: &str = "This connection cannot be checked. Nothing was sent.";

/// The move to the login key refused for its connection, after a sign-in with the password's old
/// proof (an account from before 1.12): something between the app and the server read that proof.
/// A new password from the server's own address makes it worthless and signs everything else out.
pub const MOVE_INTERCEPTED: &str = "This sign-in went through something between you and the \
     server, which could read what your password sent. Change your password from the server's \
     own address in VoIPC: that also signs out every other device and session.";

/// What a stretched password proves itself with. An account without a password
/// sends none (a recent sign-in through a provider, or a code, stands in for it).
fn secret_of(master: Option<&[u8; 32]>) -> Option<Vec<u8>> {
    master.map(|m| derive_from_master(m).auth_secret.to_vec())
}

/// `AccountSession::memory_key` before there is one: `relay hex|name`.
pub fn memory_key(relay_id: &[u8; 16], name: &str) -> String {
    format!("{}|{}", hex(relay_id), name)
}

#[cfg(test)]
mod tests;
