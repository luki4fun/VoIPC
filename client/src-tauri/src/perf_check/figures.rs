//! A measured series in the three figures the performance check reports: mean, p95 and max.

#[cfg(test)]
mod tests;

/// Mean, nearest-rank p95 and max of a series, in its own unit (ms here); zeros for none.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub(crate) struct Figures {
    pub mean: f64,
    pub p95: f64,
    pub max: f64,
}

impl Figures {
    /// The figures of `values` (any order).
    pub(crate) fn of(values: &[f64]) -> Self {
        let n = values.len();
        if n == 0 {
            return Figures::default();
        }
        let mut sorted = values.to_vec();
        sorted.sort_by(f64::total_cmp);
        let rank = ((0.95 * n as f64).ceil() as usize).clamp(1, n) - 1;
        Figures {
            mean: round2(sorted.iter().sum::<f64>() / n as f64),
            p95: round2(sorted[rank]),
            max: round2(sorted[n - 1]),
        }
    }
}

/// Two decimals: what the result shows, and a JSON block that stays short.
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// A duration in ms.
pub(crate) fn ms(d: std::time::Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
