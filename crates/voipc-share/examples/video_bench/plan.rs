//! A row's ladder: a fixed level, or levels stepped at fixed virtual times (the `walk` rows).

/// One run's ladder: fixed at a level, or stepped at fixed times (the `walk` rows).
#[derive(Clone, Debug)]
pub struct LevelPlan {
    /// (from virtual ns, level), sorted; the first entry starts at 0.
    pub steps: Vec<(u64, u8)>,
}

impl LevelPlan {
    pub fn fixed(level: u8) -> Self {
        LevelPlan {
            steps: vec![(0, level)],
        }
    }

    /// "0:1,5:0,9:1" = level 1 from 0 s, level 0 from 5 s, level 1 from 9 s.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut steps = Vec::new();
        for part in spec.split(',') {
            let (t, l) = part
                .split_once(':')
                .ok_or_else(|| format!("walk step '{part}' is not secs:level"))?;
            let t: f64 = t
                .trim()
                .parse()
                .map_err(|e| format!("walk time '{t}': {e}"))?;
            let l: u8 = l
                .trim()
                .parse()
                .map_err(|e| format!("walk level '{l}': {e}"))?;
            if l as usize >= voipc_share::ladder::LEVELS.len() {
                return Err(format!("walk level {l} is past the ladder"));
            }
            steps.push(((t * 1e9).round() as u64, l));
        }
        steps.sort_by_key(|s| s.0);
        if steps.first().map(|s| s.0) != Some(0) {
            return Err("a walk starts at 0 s".into());
        }
        Ok(LevelPlan { steps })
    }

    /// The level the plan asks for at virtual time `t`.
    pub fn at(&self, t: u64) -> u8 {
        self.steps
            .iter()
            .rev()
            .find(|s| s.0 <= t)
            .map(|s| s.1)
            .unwrap_or(self.steps[0].1)
    }
}
