//! Fuzz target: what a game mod's socket and a MumbleLink block put in front
//! of this crate. `fuzz/fuzz_targets/game.rs` calls `fuzz_game` under
//! cargo-fuzz; the test below replays `fuzz/regressions/game/*` on stable, so
//! an input that once crashed stays a test.

use crate::{self as game, GameMessage};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// What a game mod (any local process, or a web page if the origin check
/// fails) sends: SDK frames, JSON messages and an update's players, the
/// browser Origin, a name, and a MumbleLink block.
pub fn fuzz_game(data: &[u8]) {
    let mut buf = data;
    while let Ok(Some((_, used))) = game::parse_frame(buf) {
        assert!(used > 0 && used <= buf.len());
        buf = &buf[used..];
    }
    if let Some(link) = game::parse_link(data) {
        assert!(link.pos.iter().chain(&link.fwd).all(|c| c.is_finite()));
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    // H4-01: nothing but FiveM's exact shape and the default hosts gets in
    if game::origin_allowed(text, &[]) {
        let o = text.trim();
        assert!(
            o.starts_with(game::FIVEM_ORIGIN_PREFIX)
                || game::DEFAULT_ORIGIN_HOSTS
                    .iter()
                    .any(|h| o == *h || o.starts_with(&format!("{h}:"))),
            "origin {o:?} was allowed"
        );
    }
    let name = game::short_name(text, "fallback");
    assert!(!name.is_empty() && name.chars().count() <= game::MAX_NAME);
    if let Ok(GameMessage::Update(update)) = serde_json::from_str::<GameMessage>(text) {
        let Ok(placed) = game::sources_from(
            update.players,
            &HashMap::new(),
            Duration::from_millis(50),
            Instant::now(),
        ) else {
            return;
        };
        assert!(placed.layers.values().all(|l| l.len() <= game::MAX_LAYERS));
        for s in placed
            .sources
            .values()
            .chain(placed.layers.values().flatten())
        {
            assert!(s.pos.iter().all(|c| c.is_finite()));
            assert!(
                s.range >= 0.01 && (0.0..=2.0).contains(&s.volume) && (-1.0..=1.0).contains(&s.pan)
            );
            assert!(u32::from(s.delay_frames) <= game::MAX_DELAY_MS / game::FRAME_MS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fuzz_target_replays_on_stable() {
        let update = br#"{"type":"update","players":[{"id":1,"pos":[1,2,3],"range":1e30,"volume":9,"pan":-7,"delay":99999,"layers":[{},{},{},{}]}]}"#;
        for input in [&[][..], &[0xff; 64], &[0; 64], update] {
            fuzz_game(input);
        }
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/regressions/game");
        for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            fuzz_game(&std::fs::read(file.path()).unwrap());
        }
    }
}
