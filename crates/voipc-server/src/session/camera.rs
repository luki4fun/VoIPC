//! A member's camera messages (protocol 28). This relay carries no camera yet: a start is
//! answered with `CameraRefused`, never a disconnect, and the rest find no camera to act on.

use super::dispatch::Cx;
use super::*;

/// Why a camera start is refused while the relay carries none.
pub(super) const NO_CAMERAS_YET: &str = "This server does not carry cameras yet.";

/// `ClientMessage::StartCamera`, `StopCamera`, `WatchCameras`, `RequestCameraKeyframe` and
/// `CameraLossReport`.
pub(super) fn on_message(cx: &Cx<'_>, msg: ClientMessage) {
    if let ClientMessage::StartCamera { .. } = msg {
        let _ = send_msg(
            cx.tx,
            &ServerMessage::CameraRefused {
                reason: NO_CAMERAS_YET.into(),
            },
        );
    }
}
