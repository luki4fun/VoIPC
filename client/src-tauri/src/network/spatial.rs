//! Where people are in a proximity channel, as the page sets it: positions, ours and others',
//! syncing ours, the spatial settings, and the spatial test that orbits a voice around us.

use crate::app_state::{voice, AppState};
use crate::network::roster::parse_proximity;
use l4f_audio::spatial::Listener;
use std::sync::PoisonError;
use tauri::State;
use voipc_protocol::types::ProximityMode;

/// Place another user, or remove their placement when `pos` is None.
#[tauri::command]
pub async fn set_user_position(
    state: State<'_, AppState>,
    user_id: u32,
    pos: Option<[f32; 3]>,
    range: Option<f32>,
    volume: Option<f32>,
    muffle: Option<u8>,
    direct: Option<bool>,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match pos {
        None => {
            spatial.sources.remove(&user_id);
        }
        Some(pos) => {
            if !pos.iter().all(|c| c.is_finite()) {
                return Err("position must be finite".into());
            }
            // Field by field: the room view sends a position and nothing
            // else, and it must not reset a range or a direct flag somebody
            // the game SDK set. The lane's own effect lives in `user_fx`,
            // where a game's next update cannot wipe it — see `set_user_fx`.
            let prev = spatial.sources.get(&user_id).copied();
            spatial.sources.insert(
                user_id,
                crate::app_state::merge_source(prev, pos, range, volume, muffle, direct),
            );
        }
    }
    Ok(())
}

/// Move ourselves. `fwd` is the facing direction in the x/y plane; the room
/// view leaves it at (0, 1) so panning is screen-relative there.
#[tauri::command]
pub async fn set_own_position(
    state: State<'_, AppState>,
    pos: [f32; 3],
    fwd: Option<[f32; 2]>,
) -> Result<(), String> {
    if !pos.iter().all(|c| c.is_finite()) {
        return Err("position must be finite".into());
    }
    let fwd = fwd.unwrap_or([0.0, 1.0]);
    let len = (fwd[0] * fwd[0] + fwd[1] * fwd[1]).sqrt();
    let fwd = if len.is_finite() && len > 1e-6 {
        [fwd[0] / len, fwd[1] / len]
    } else {
        [0.0, 1.0]
    };

    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    spatial.listener = Listener { pos, fwd };
    // The beacon task picks this up within 100 ms. Sending here instead would
    // put one datagram on the wire per pointer event, ten times the budget the
    // server relays — and the drops would land on the last, resting position.
    spatial.dirty = true;
    Ok(())
}

/// Start or stop sharing our own position with the channel.
#[tauri::command]
pub async fn set_position_sync(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // The room view disables its checkbox while a game drives, but the command
    // is the boundary, not the checkbox: turning sync on here would clear the
    // game's placements (silencing everyone until its next update) and start
    // broadcasting a position the *game* chose, which the user never offered.
    if spatial.sdk_active {
        return Err("A game is placing people right now — close it first".into());
    }
    spatial.sync = enabled;
    // Remembered as well as applied: a game that later turns beaconing on has
    // to hand *this* back when it goes, not whatever it found.
    spatial.user_sync = enabled;
    if enabled {
        // Everyone else's placement was our local guess until now; the
        // peers who sync will replace it, the others sound flat.
        spatial.sources.clear();
        spatial.dirty = true; // announce where we stand on the next tick
    }
    Ok(())
}

/// Toggle a spatial-audio preference. Persists it, and applies it to the
/// running mixer if we are connected.
///
/// Separate from `set_config_bool` because these two also have to reach the
/// live `SpatialState`, which needs the async connection lock.
#[tauri::command]
pub async fn set_spatial_setting(
    state: State<'_, AppState>,
    key: String,
    value: bool,
) -> Result<(), String> {
    match key.as_str() {
        "spatial_audio" | "screen_audio_spatial" => {}
        other => return Err(format!("Unknown spatial setting: {other}")),
    }

    {
        let conns = state.connections.read().await;
        for connection in conns.values() {
            let mut spatial = connection
                .spatial
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match key.as_str() {
                "spatial_audio" => spatial.enabled = value,
                _ => spatial.screen_audio_spatial = value,
            }
        }
        // Turning placement off leaves a game reading "3d" and wondering why
        // its coordinates do nothing, so tell it what the user just did — as
        // the call it plays in sees it.
        if key == "spatial_audio" {
            if let Ok(v) = voice(&state, &conns) {
                let mode = v
                    .spatial
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .proximity_for_sdk();
                state.sdk_event(crate::app_state::SdkEvent::Proximity { mode });
            }
        }
    }

    let mut config = state.config();
    match key.as_str() {
        "spatial_audio" => config.spatial_audio = value,
        _ => config.screen_audio_spatial = value,
    }
    crate::config::save_config(&config)
}

/// Forget every placement (room reset, or a game disconnecting).
#[tauri::command]
pub async fn clear_positions(state: State<'_, AppState>) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    spatial.clear_positions();
    Ok(())
}

/// Start (or re-aim) the spatial test: a synthetic voice orbits the listener
/// through the live voice mixer, so what the user hears is exactly what
/// proximity chat will do. Needs a connection: the mixer and the playback
/// stream only exist while one is up. The voice one if we are in a call, so
/// the test sounds through the stream the call already holds.
#[tauri::command]
pub async fn start_spatial_test(state: State<'_, AppState>, mode: String) -> Result<(), String> {
    let mode = parse_proximity(Some(&mode))?;
    if mode == ProximityMode::Off {
        return Err("Pick 2d or 3d".into());
    }
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)
        .ok()
        .or_else(|| conns.values().next())
        .ok_or("Connect to a server first — the test plays through the live voice mixer")?;
    // Switching modes mid-run keeps the generator phase and the gain ramp —
    // including a run that started on another connection before voice came
    let mut previous = None;
    for other in conns.values() {
        let taken = other
            .spatial
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .test
            .take();
        previous = previous.or(taken);
    }
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    spatial.test = Some(crate::app_state::SpatialTest {
        mode,
        started: std::time::Instant::now(),
        sample: previous.as_ref().map_or(0, |t| t.sample),
        stopping: false,
        mix: previous.map_or_else(Default::default, |t| t.mix),
    });
    Ok(())
}

/// Stop the spatial test. The mixer fades it out over one frame; a no-op when
/// none runs or we are not connected.
#[tauri::command]
pub async fn stop_spatial_test(state: State<'_, AppState>) -> Result<(), String> {
    // Wherever it runs: it may have started before voice moved
    for connection in state.connections.read().await.values() {
        let mut spatial = connection
            .spatial
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(test) = spatial.test.as_mut() {
            test.stopping = true;
        }
    }
    Ok(())
}
