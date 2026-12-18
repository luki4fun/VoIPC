use super::*;
use std::net::{Ipv4Addr, Ipv6Addr};

fn in_site(site: u16, subnet: u16) -> IpAddr {
    IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, site, subnet, 0, 0, 0, 1))
}

#[test]
fn someone_over_their_limit_does_not_spend_their_sites_budget() {
    let flows = Flows::default();
    let one = in_site(1, 1);
    assert_eq!((0..30).filter(|_| flows.admit(one)).count(), 10);
    let others = (2..200).filter(|n| flows.admit(in_site(1, *n))).count();
    assert!((54..=56).contains(&others), "{others}");
}

#[test]
fn a_site_over_its_budget_does_not_spend_its_blocks() {
    let flows = Flows::default();
    let began = Instant::now();
    let site = (0..1000).filter(|n| flows.admit(in_site(1, *n))).count();
    assert!((64..=66).contains(&site), "{site}");
    let others = (2..1000).filter(|s| flows.admit(in_site(*s, 0))).count();
    let most = 192 + began.elapsed().as_secs() as usize + 2;
    assert!((190..=most).contains(&others), "{others}");
}

/// Limiters no budget hangs on anymore go, and one still refilling stays, so the
/// prune hands no budget back.
#[test]
fn the_limiters_do_not_outlive_their_use() {
    let flows = Flows::default();
    let spent = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));
    assert_eq!((0..11).filter(|_| flows.admit(spent)).count(), 10);
    fill_limiters(&flows);
    assert!(flows.admit(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 8))));
    assert!(limiters_at_most(&flows, MAX_LIMITERS));
    assert!(!flows.admit(spent), "the prune handed its budget back");
}

/// The walk locks every shard and frees nothing while budgets refill, so a flood
/// past `MAX_LIMITERS` must not get it on every start.
#[test]
fn the_limiters_are_pruned_at_most_every_thirty_seconds() {
    let flows = Flows::default();
    let anyone = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 8));
    fill_limiters(&flows);
    assert!(flows.admit(anyone));
    assert!(limiters_at_most(&flows, MAX_LIMITERS), "open at first");

    fill_limiters(&flows);
    assert!(flows.admit(anyone));
    assert!(!limiters_at_most(&flows, MAX_LIMITERS), "too soon");

    let past = util::now_secs() - PRUNE_SECS;
    flows.pruned.store(past, Ordering::Relaxed);
    assert!(flows.admit(anyone));
    assert!(limiters_at_most(&flows, MAX_LIMITERS), "due again");
}

fn fill_limiters(flows: &Flows) {
    for i in 0..5000u32 {
        let key = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i));
        for map in [&flows.starts, &flows.site_starts, &flows.block_starts] {
            map.insert(key, RateLimiter::new(10.0, 1.0 / 30.0));
        }
    }
}

fn limiters_at_most(flows: &Flows, most: usize) -> bool {
    [&flows.starts, &flows.site_starts, &flows.block_starts]
        .iter()
        .all(|m| m.len() <= most)
}

/// A flow started `age` seconds ago by `who`.
fn put_flow(flows: &Flows, who: u32, age: u64, stage: Stage) -> [u8; 32] {
    let ticket: [u8; 32] = rand::random();
    let state = util::b64u(&ticket);
    flows.by_state.insert(state.clone(), ticket);
    flows.by_ticket.insert(
        ticket,
        Flow {
            kind: Kind::Discord,
            cookie: String::new(),
            state,
            code: String::new(),
            tries: 0,
            purpose: Purpose::SignIn,
            started: Instant::now() - Duration::from_secs(age),
            stage,
            who: IpAddr::V4(Ipv4Addr::from(who)),
        },
    );
    ticket
}

/// Two starts at the cap can both insert, and each pass would then only hold the
/// table where it stands.
#[test]
fn a_table_over_its_cap_comes_back_under_it() {
    let flows = Flows::default();
    for i in 0..MAX_FLOWS + 5 {
        put_flow(&flows, i as u32, 0, Stage::Open);
    }
    flows.sweep();
    assert_eq!(flows.by_ticket.len(), MAX_FLOWS - 1);
    assert_eq!(flows.by_state.len(), MAX_FLOWS - 1);
}

/// Older flows of smaller holders stay, and being back from the provider, which
/// one request of the holder's own buys, spares nothing.
#[test]
fn a_full_table_takes_the_oldest_of_whoever_holds_the_most() {
    let flows = Flows::default();
    let lone = put_flow(&flows, 1, 500, Stage::Open);
    let smaller = put_flow(&flows, 2, 400, Stage::Open);
    for _ in 1..1000 {
        put_flow(&flows, 2, 300, Stage::Open);
    }
    let back = Stage::Back {
        provider_code: String::new(),
        page_key: String::new(),
    };
    let oldest = put_flow(&flows, 3, 200, back);
    let next = put_flow(&flows, 3, 100, Stage::Open);
    while flows.by_ticket.len() < MAX_FLOWS {
        put_flow(&flows, 3, 0, Stage::Open);
    }
    flows.sweep();
    assert!(flows.by_ticket.contains_key(&lone));
    assert!(flows.by_ticket.contains_key(&smaller));
    assert!(!flows.by_ticket.contains_key(&oldest));
    assert!(flows.by_ticket.contains_key(&next));
}

/// `sweep` runs on every start: a table with room loses nothing young.
#[test]
fn a_table_with_room_drops_only_what_timed_out() {
    let flows = Flows::default();
    let young = put_flow(&flows, 1, 500, Stage::Open);
    let timed_out = put_flow(&flows, 1, 700, Stage::Open);
    flows.sweep();
    assert!(flows.by_ticket.contains_key(&young));
    assert!(!flows.by_ticket.contains_key(&timed_out));
}

/// Back with no code: the person said no at the provider. That ends a flow still at the
/// provider and nothing further on; a flow past `FLOW_LIFE` is not taken back at all.
#[test]
fn no_code_back_ends_only_a_flow_still_at_the_provider() {
    let flows = Flows::default();
    let open = put_flow(&flows, 1, 0, Stage::Open);
    let said_no = flows.back(&util::b64u(&open), "discord", None);
    assert!(matches!(said_no, Returned::Cancelled));
    let flow = flows.remove(&open).unwrap();
    assert!(matches!(&flow.stage,
        Stage::Done(Outcome::Failed(why)) if why == "Cancelled at the provider."));

    let back = put_flow(&flows, 1, 0, Stage::Open);
    let state = util::b64u(&back);
    let code = flows.back(&state, "discord", Some("abc".into()));
    assert!(matches!(code, Returned::AskCode { .. }));
    assert!(matches!(
        flows.back(&state, "discord", None),
        Returned::Ended
    ));
    assert!(!flows.progress(&back).unwrap().done);

    let old = put_flow(&flows, 1, 700, Stage::Open);
    let late = flows.back(&util::b64u(&old), "discord", Some("abc".into()));
    assert!(matches!(late, Returned::Ended));
    assert!(matches!(flows.remove(&old).unwrap().stage, Stage::Open));
}
