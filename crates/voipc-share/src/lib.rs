//! The screen share's frame path, without Tauri, sockets or OS capture: from a captured frame to
//! sealed fragments for the send sink, and from a viewer's received frames to the picture it
//! shows. The desktop app runs it between its capture and its connection; the offline picture
//! bench (`examples/video_bench`) runs the same code on a virtual clock.

pub mod codec;
pub mod ladder;
pub mod size;
pub mod stats;
pub mod viewer;

#[cfg(not(target_os = "android"))]
pub mod keys;
#[cfg(not(target_os = "android"))]
pub mod pacing;
#[cfg(not(target_os = "android"))]
pub mod sender;
#[cfg(not(target_os = "android"))]
pub mod slot;
