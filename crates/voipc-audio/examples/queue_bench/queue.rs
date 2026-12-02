//! queue_bench's network: the voice bench's seeded profiles (netsim.rs,
//! unchanged) plus two in which the send queues of the transport matter, as
//! models built from the product's lines (1.15.0 T1.4). Times are virtual ns.
//!
//! - upstall: 5-10 ms one-way, and every 12-20 s the talker's uplink is gone
//!   for 1-3 s (FA-1's model). Packets wait in the talker's QUIC datagram
//!   send buffer (client transport.rs `DATAGRAM_SEND_BUFFER`, here
//!   `--send-buffer BYTES`; quinn counts each datagram's bytes plus 32 and
//!   drops the oldest beyond it) and leave in a burst when the uplink is
//!   back, 0.2 ms apart. Every packet then pays the relay's voice budget
//!   (55 tokens, 55/s, voipc-server state.rs `voice_rate`): one with no token
//!   is dropped.
//! - tunnelstall: the TCP fallback (5-10 ms) with a 1-3 s blocked socket every
//!   12-20 s. The kernel's unsent queue takes the first `KERNEL_PACKETS`
//!   (TCP_NOTSENT_LOWAT 16 KiB over 157-byte voice messages), the tunnel's
//!   lane 64 more (a full lane drops the new packet), and the lane's writer
//!   drops what waited longer than `--lane-age-ms` (tunnel.rs
//!   `MEDIA_MAX_AGE`, transport.rs `TUNNEL_MEDIA_MAX_AGE`). The rest goes out
//!   in order when the socket moves again.
//!
//! What is not modelled: QUIC's own pacing and congestion window after a
//! stall (the flush is assumed far above 55 packets a second, which a window
//! restarting from its minimum still is after a few round trips), the
//! listener's side of the relay, video.

use crate::netsim::{Net, Profile};
use crate::util::Rng;

const MS: u64 = 1_000_000;
/// A voice datagram since 1.15.0: 15 bytes of header, 120 of Opus (CBR), the
/// 16-byte GCM tag; quinn adds 32 bytes of bookkeeping to each it holds.
pub const VOICE_DATAGRAM_HELD: usize = 15 + 120 + 16 + 32;
/// What the kernel takes of a blocked tunnel before its writer waits: 16 KiB
/// of unsent bytes over one voice message (151 bytes and 6 of framing).
const KERNEL_PACKETS: u32 = 16 * 1024 / 157;
/// The tunnel's datagram lane, in packets.
const LANE_PACKETS: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QProfile {
    Base(Profile),
    UpStall,
    TunnelStall,
}

impl QProfile {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "upstall" => Self::UpStall,
            "tunnelstall" => Self::TunnelStall,
            other => Self::Base(Profile::parse(other)?),
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Base(p) => p.name(),
            Self::UpStall => "upstall",
            Self::TunnelStall => "tunnelstall",
        }
    }
}

/// The queue constants under test.
#[derive(Clone, Copy, Debug)]
pub struct Queues {
    /// The talker's QUIC datagram send buffer, bytes.
    pub send_buffer: usize,
    /// The tunnel lane's age limit, ms (None: no limit, before 1.15.0).
    pub lane_age_ms: Option<f64>,
}

pub struct QNet {
    profile: QProfile,
    base: Option<Net>,
    q: Queues,
    rng: Rng,
    stalls: Vec<(u64, u64)>,
    /// Packets sent inside each stall so far.
    held: Vec<u32>,
    last_arrival: u64,
    tokens: f64,
    last_refill: u64,
    pub sent: u64,
    pub lost: u64,
    pub reordered: u64,
    pub stalled: u64,
    /// Dropped by the talker's full datagram buffer (oldest first).
    pub buffer_dropped: u64,
    /// Dropped by the relay's voice budget.
    pub relay_dropped: u64,
    /// Dropped by the tunnel lane's age limit.
    pub aged: u64,
    /// Dropped by a full tunnel lane.
    pub lane_full: u64,
}

impl QNet {
    pub fn new(profile: QProfile, seed: u64, duration_ns: u64, q: Queues) -> Self {
        let mut rng = Rng::new(seed ^ 0x0051_7E1E);
        let mut stalls = Vec::new();
        if !matches!(profile, QProfile::Base(_)) {
            let mut t = rng.range(12_000.0, 20_000.0) as u64 * MS;
            while t < duration_ns {
                let l = rng.range(1_000.0, 3_000.0) as u64 * MS;
                stalls.push((t, t + l));
                t += l + rng.range(12_000.0, 20_000.0) as u64 * MS;
            }
        }
        Self {
            profile,
            base: match profile {
                QProfile::Base(p) => Some(Net::new(p, seed, duration_ns)),
                _ => None,
            },
            q,
            rng,
            held: vec![0; stalls.len()],
            stalls,
            last_arrival: 0,
            tokens: 55.0,
            last_refill: 0,
            sent: 0,
            lost: 0,
            reordered: 0,
            stalled: 0,
            buffer_dropped: 0,
            relay_dropped: 0,
            aged: 0,
            lane_full: 0,
        }
    }

    pub fn stall_windows_ms(&self) -> Vec<(f64, f64)> {
        match &self.base {
            Some(n) => n.stall_windows_ms(),
            None => self
                .stalls
                .iter()
                .map(|&(a, b)| (a as f64 / 1e6, b as f64 / 1e6))
                .collect(),
        }
    }

    /// The talker's buffer, in packets.
    fn buffer_packets(&self) -> u64 {
        (self.q.send_buffer / VOICE_DATAGRAM_HELD) as u64
    }

    /// Arrival time of a packet sent at `t`, or `None` if it is lost.
    pub fn deliver(&mut self, t: u64) -> Option<u64> {
        if let Some(n) = self.base.as_mut() {
            let r = n.deliver(t);
            (self.sent, self.lost, self.reordered, self.stalled) =
                (n.sent, n.lost, n.reordered, n.stalled);
            return r;
        }
        self.sent += 1;
        let stall = self.stalls.iter().position(|&(s, e)| t >= s && t < e);
        let leave = match (self.profile, stall) {
            (QProfile::UpStall, Some(i)) => {
                let end = self.stalls[i].1;
                self.stalled += 1;
                // quinn keeps the newest that fit: this one survives only if
                // fewer than the buffer's worth were sent after it
                if (end - t) / (20 * MS) >= self.buffer_packets() {
                    self.buffer_dropped += 1;
                    self.lost += 1;
                    return None;
                }
                let k = self.held[i];
                self.held[i] += 1;
                end + k as u64 * 200_000
            }
            (QProfile::TunnelStall, Some(i)) => {
                let end = self.stalls[i].1;
                self.stalled += 1;
                let k = self.held[i];
                self.held[i] += 1;
                if k >= KERNEL_PACKETS {
                    // in the lane: dropped when full, or too old at the writer
                    if k - KERNEL_PACKETS >= LANE_PACKETS {
                        self.lane_full += 1;
                        self.lost += 1;
                        return None;
                    }
                    if self
                        .q
                        .lane_age_ms
                        .is_some_and(|a| (end - t) as f64 / 1e6 > a)
                    {
                        self.aged += 1;
                        self.lost += 1;
                        return None;
                    }
                }
                end + k as u64 * 20_000
            }
            _ => t,
        };
        if self.profile == QProfile::UpStall {
            self.tokens = (self.tokens
                + leave.saturating_sub(self.last_refill) as f64 / 1e9 * 55.0)
                .min(55.0);
            self.last_refill = leave.max(self.last_refill);
            if self.tokens < 1.0 {
                self.relay_dropped += 1;
                self.lost += 1;
                return None;
            }
            self.tokens -= 1.0;
        }
        let arrive = (leave + (self.rng.range(5.0, 10.0) * MS as f64) as u64)
            .max(self.last_arrival + 20_000);
        self.last_arrival = arrive;
        Some(arrive)
    }
}
