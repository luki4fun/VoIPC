//! Turns at hashing a channel password: two at a time for the relay, and one at a time for an
//! address, whose attempts wait behind each other and not before everyone else's.

use std::net::IpAddr;
use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore, SemaphorePermit};
use voipc_relay_rate::limit_key;

/// The turns taken and waited for.
pub(crate) struct PasswordTurns {
    pub(super) all: Semaphore,
    /// One turn for each address (`limit_key`) with an attempt under way.
    own: DashMap<IpAddr, Arc<Mutex<()>>>,
}

impl Default for PasswordTurns {
    fn default() -> Self {
        Self {
            all: Semaphore::new(2),
            own: DashMap::new(),
        }
    }
}

/// A turn, until it is dropped. The address's own goes first, then its place in the table.
pub(crate) struct Turn<'a> {
    _own: OwnedMutexGuard<()>,
    _place: Place<'a>,
    _all: SemaphorePermit<'a>,
}

/// An address's place in the table while an attempt of it waits or runs: the last one takes
/// it away.
struct Place<'a> {
    turns: &'a PasswordTurns,
    key: IpAddr,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.turns
            .own
            .remove_if(&self.key, |_, own| Arc::strong_count(own) == 1);
    }
}

impl PasswordTurns {
    /// A turn for `address`, once it has one. None once the relay ends.
    pub(crate) async fn take(&self, address: IpAddr) -> Option<Turn<'_>> {
        let place = Place {
            turns: self,
            key: limit_key(address),
        };
        let own = self.own.entry(place.key).or_default().clone();
        let own = own.lock_owned().await;
        let all = self.all.acquire().await.ok()?;
        Some(Turn {
            _own: own,
            _place: place,
            _all: all,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// How long a turn that is free takes at most, and how long one that is not is waited for.
    const WAIT: Duration = Duration::from_millis(100);

    #[tokio::test]
    async fn one_address_has_one_turn_at_a_time_and_leaves_the_other_to_the_rest() {
        let turns = PasswordTurns::default();
        let (busy, same_net, other): (IpAddr, IpAddr, IpAddr) = (
            "2001:db8::1".parse().unwrap(),
            "2001:db8::2".parse().unwrap(),
            "192.0.2.7".parse().unwrap(),
        );
        let first = turns.take(busy).await.expect("a turn");
        for again in [busy, same_net] {
            assert!(
                tokio::time::timeout(WAIT, turns.take(again)).await.is_err(),
                "{again} waits for its own"
            );
        }
        let second = tokio::time::timeout(WAIT, turns.take(other))
            .await
            .expect("another address does not wait for it")
            .expect("a turn");
        drop(first);
        let again = tokio::time::timeout(WAIT, turns.take(busy))
            .await
            .expect("its next one");
        drop((second, again));
        assert!(turns.own.is_empty(), "nothing is kept of who is done");
    }
}
