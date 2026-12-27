//! The built-in notification tones as samples: a cue's notes, which the page sends (its table is
//! `client/src/lib/cues.ts`), made the way the browser makes them (`web/backend/sounds.ts`).

/// One note, as `cues.ts` has it: its pitch in Hz, and when it starts in ms.
pub(crate) type Note = (f32, u32);

pub(crate) const RATE: u32 = 48_000;

/// A note's loudest point, the time to it, its end, and what it starts and ends at.
const PEAK: f32 = 0.18;
const ATTACK_S: f32 = 0.01;
const LENGTH_S: f32 = 0.12;
const FLOOR: f32 = 0.0001;

/// Past these the page sent no cue of ours.
const MAX_NOTES: usize = 8;
const MAX_START_MS: u32 = 2_000;

/// The cue as mono samples at [`RATE`].
pub(crate) fn render(notes: &[Note]) -> Result<Vec<f32>, String> {
    let ours = |&(hz, at): &Note| (20.0..=20_000.0).contains(&hz) && at <= MAX_START_MS;
    if notes.is_empty() || notes.len() > MAX_NOTES || !notes.iter().all(ours) {
        return Err("Not a tone".to_string());
    }
    let start_of = |at: u32| (at * (RATE / 1000)) as usize;
    let length = (LENGTH_S * RATE as f32) as usize;
    let end = notes.iter().map(|&(_, at)| start_of(at) + length).max();
    let mut samples = vec![0.0; end.unwrap_or(0)];
    for &(hz, at) in notes {
        for (i, sample) in samples[start_of(at)..][..length].iter_mut().enumerate() {
            let t = i as f32 / RATE as f32;
            *sample += gain(t) * (std::f32::consts::TAU * hz * t).sin();
        }
    }
    Ok(samples)
}

/// Up to the peak and down again, both exponentially: no click at either end.
fn gain(t: f32) -> f32 {
    if t < ATTACK_S {
        FLOOR * (PEAK / FLOOR).powf(t / ATTACK_S)
    } else {
        PEAK * (FLOOR / PEAK).powf((t - ATTACK_S) / (LENGTH_S - ATTACK_S))
    }
}

#[cfg(test)]
mod tests;
