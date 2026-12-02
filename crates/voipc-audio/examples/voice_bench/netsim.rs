//! Seeded network profiles. Times are virtual nanoseconds.
//!
//! - clean: 2-5 ms one-way, no loss.
//! - wifi: 5-20 ms, and every 3-8 s a 80-300 ms blockage: everything sent
//!   (or due) inside it is held and released together at its end.
//! - loss3: clean delays, 3 % independent loss.
//! - ge5: clean delays, Gilbert-Elliott loss: 5 % mean, mean burst 3.
//! - loss10r: clean delays, 10 % loss, 2 % of packets reordered by 1-3 slots.
//! - tcpstall: 5-10 ms, no loss, a 200-800 ms stall every 10-20 s, then the
//!   backlog arrives in one burst (the TCP-fallback tunnel).
//! - sched (1.15.0, for the protection policy in the loop, FA-3's schedule):
//!   clean delays; 0-15 s no loss, 15-35 s Gilbert-Elliott 10 % in bursts of
//!   4 on average, 35-45 s 3 % independent loss, then no loss.
//! - wifige5 (1.15.0, review F3): Wi-Fi's delays and blockages, and ge5's
//!   bursts of loss on top: a lane that rebuilds bursts from DRED and
//!   conceals stalls in the same phrase.
//! - wificalm (1.15.0, review F3): wifige5 for the first 20 s, then wifi's
//!   stalls alone: a lane whose link was bursty and has calmed down.
//!
//! End-of-transmission packets go through the same loss as voice: they are
//! datagrams too. Wi-Fi and the TCP tunnel deliver in order.

use crate::util::Rng;

const MS: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Clean,
    Wifi,
    Loss3,
    Ge5,
    Loss10r,
    TcpStall,
    Sched,
    WifiGe5,
    WifiCalm,
}

impl Profile {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "clean" => Self::Clean,
            "wifi" => Self::Wifi,
            "loss3" => Self::Loss3,
            "ge5" => Self::Ge5,
            "loss10r" => Self::Loss10r,
            "tcpstall" => Self::TcpStall,
            "sched" => Self::Sched,
            "wifige5" => Self::WifiGe5,
            "wificalm" => Self::WifiCalm,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Wifi => "wifi",
            Self::Loss3 => "loss3",
            Self::Ge5 => "ge5",
            Self::Loss10r => "loss10r",
            Self::TcpStall => "tcpstall",
            Self::Sched => "sched",
            Self::WifiGe5 => "wifige5",
            Self::WifiCalm => "wificalm",
        }
    }
}

pub struct Net {
    profile: Profile,
    rng: Rng,
    /// Blockage windows [start, end) in ns, sorted.
    stalls: Vec<(u64, u64)>,
    /// Packets released per window so far (keeps release order = send order).
    released: Vec<u32>,
    ge_bad: bool,
    /// Wi-Fi and the TCP tunnel deliver in order: no packet overtakes another.
    last_arrival: u64,
    pub sent: u64,
    pub lost: u64,
    pub reordered: u64,
    pub stalled: u64,
}

impl Net {
    pub fn new(profile: Profile, seed: u64, duration_ns: u64) -> Self {
        let mut rng = Rng::new(seed ^ 0x4E45_5453_494D);
        let mut stalls = Vec::new();
        let (every, len) = match profile {
            Profile::Wifi | Profile::WifiGe5 | Profile::WifiCalm => {
                (Some((3_000.0, 8_000.0)), (80.0, 300.0))
            }
            Profile::TcpStall => (Some((10_000.0, 20_000.0)), (200.0, 800.0)),
            _ => (None, (0.0, 0.0)),
        };
        if let Some((lo, hi)) = every {
            let mut t = rng.range(lo, hi) as u64 * MS;
            while t < duration_ns {
                let l = rng.range(len.0, len.1) as u64 * MS;
                stalls.push((t, t + l));
                t += l + rng.range(lo, hi) as u64 * MS;
            }
        }
        let released = vec![0; stalls.len()];
        Self {
            profile,
            rng,
            stalls,
            released,
            ge_bad: false,
            last_arrival: 0,
            sent: 0,
            lost: 0,
            reordered: 0,
            stalled: 0,
        }
    }

    pub fn stall_windows_ms(&self) -> Vec<(f64, f64)> {
        self.stalls
            .iter()
            .map(|&(a, b)| (a as f64 / 1e6, b as f64 / 1e6))
            .collect()
    }

    fn base_delay(&mut self) -> u64 {
        let (lo, hi) = match self.profile {
            Profile::Wifi | Profile::WifiGe5 | Profile::WifiCalm => (5.0, 20.0),
            Profile::TcpStall => (5.0, 10.0),
            _ => (2.0, 5.0),
        };
        (self.rng.range(lo, hi) * MS as f64) as u64
    }

    fn lose(&mut self, t: u64) -> bool {
        match self.profile {
            Profile::Loss3 => self.rng.chance(0.03),
            Profile::Loss10r => self.rng.chance(0.10),
            Profile::WifiGe5 => self.ge(0.05, 3.0),
            Profile::WifiCalm if t < 20_000 * MS => self.ge(0.05, 3.0),
            Profile::Ge5 => {
                // Bad state loses everything; mean burst 3 → P(B→G) = 1/3;
                // stationary loss p/(p + 1/3) = 0.05 → p = 0.05/0.95/3
                let p_gb = 0.05 / 0.95 / 3.0;
                let p_bg = 1.0 / 3.0;
                self.ge_bad = if self.ge_bad {
                    !self.rng.chance(p_bg)
                } else {
                    self.rng.chance(p_gb)
                };
                self.ge_bad
            }
            Profile::Sched => match t / (1000 * MS) {
                15..35 => self.ge(0.10, 4.0),
                35..45 => {
                    self.ge_bad = false;
                    self.rng.chance(0.03)
                }
                _ => {
                    self.ge_bad = false;
                    false
                }
            },
            _ => false,
        }
    }

    /// Gilbert-Elliott: `loss` on average, in bursts of `burst` on average
    /// (as `Ge5` above).
    fn ge(&mut self, loss: f64, burst: f64) -> bool {
        let p_gb = loss / (1.0 - loss) / burst;
        let p_bg = 1.0 / burst;
        self.ge_bad = if self.ge_bad {
            !self.rng.chance(p_bg)
        } else {
            self.rng.chance(p_gb)
        };
        self.ge_bad
    }

    /// Arrival time of a packet sent at `t`, or `None` if it is lost.
    pub fn deliver(&mut self, t: u64) -> Option<u64> {
        self.sent += 1;
        let delay = self.base_delay();
        if self.lose(t) {
            self.lost += 1;
            return None;
        }
        let mut arrive = t + delay;
        if self.profile == Profile::Loss10r && self.rng.chance(0.02) {
            // Held back behind the next 1-3 packets
            arrive += self.rng.int(1, 3) as u64 * 20 * MS + MS;
            self.reordered += 1;
        }
        // A blockage holds whatever would have landed inside it
        if let Some(i) = self
            .stalls
            .iter()
            .position(|&(s, e)| arrive >= s && arrive < e)
        {
            let end = self.stalls[i].1;
            arrive = end + MS + self.released[i] as u64 * 20_000; // 20 µs apart
            self.released[i] += 1;
            self.stalled += 1;
        }
        if matches!(
            self.profile,
            Profile::Wifi | Profile::WifiGe5 | Profile::WifiCalm | Profile::TcpStall
        ) {
            arrive = arrive.max(self.last_arrival + 20_000);
            self.last_arrival = arrive;
        }
        Some(arrive)
    }
}
