//! Small helpers for the bench's summary: percentiles, a JSON object writer, a stable hash.

/// FNV-1a 64: a stable hash of the bitstream, to tell whether two runs encoded the same bytes.
pub struct Fnv(u64);

impl Fnv {
    pub fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    pub fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    pub fn finish(&self) -> u64 {
        self.0
    }
}

/// p50 / p95 / max / mean of `v` (nearest rank).
pub fn summary(v: &[f64]) -> Option<(f64, f64, f64, f64)> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| s[((s.len() as f64 * q).ceil() as usize).clamp(1, s.len()) - 1];
    let mean = s.iter().sum::<f64>() / s.len() as f64;
    Some((at(0.5), at(0.95), s[s.len() - 1], mean))
}

/// A flat JSON object, written by hand (no serde in this crate).
pub struct Json(Vec<String>);

fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn num(v: f64) -> String {
    if v.is_finite() {
        let r = (v * 1000.0).round() / 1000.0;
        format!("{r}")
    } else {
        "null".into()
    }
}

impl Json {
    pub fn new() -> Self {
        Json(Vec::new())
    }
    pub fn str(&mut self, k: &str, v: &str) -> &mut Self {
        self.0.push(format!("{}:{}", quote(k), quote(v)));
        self
    }
    pub fn num(&mut self, k: &str, v: f64) -> &mut Self {
        self.0.push(format!("{}:{}", quote(k), num(v)));
        self
    }
    pub fn bool(&mut self, k: &str, v: bool) -> &mut Self {
        self.0.push(format!("{}:{v}", quote(k)));
        self
    }
    pub fn raw(&mut self, k: &str, v: &str) -> &mut Self {
        self.0.push(format!("{}:{v}", quote(k)));
        self
    }
    pub fn pct(&mut self, k: &str, v: &[f64]) -> &mut Self {
        let body = match summary(v) {
            Some((p50, p95, max, mean)) => format!(
                "{{\"n\":{},\"p50\":{},\"p95\":{},\"max\":{},\"mean\":{}}}",
                v.len(),
                num(p50),
                num(p95),
                num(max),
                num(mean)
            ),
            None => "{\"n\":0}".into(),
        };
        self.raw(k, &body)
    }
    pub fn finish(&self) -> String {
        format!("{{{}}}\n", self.0.join(","))
    }
}
