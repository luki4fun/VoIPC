//! The video frame path, without Tauri, sockets or OS capture: from a captured frame to sealed
//! fragments for the send sink, and from a viewer's received frames to the picture it shows, for
//! the screen share and for a camera (`camera`, `camera_send`: its rules and its sender). The
//! desktop app runs it between its capture and its connection; the offline picture bench
//! (`examples/video_bench`) runs the share's on a virtual clock.

pub mod camera;
pub mod camera_send;
pub mod codec;
pub mod ladder;
pub mod picture_size;
pub mod size;
pub mod stats;
pub mod viewer;

#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub mod plain;

#[cfg(not(target_os = "android"))]
pub mod keys;
#[cfg(not(target_os = "android"))]
pub mod pacing;
#[cfg(not(target_os = "android"))]
pub mod sender;
#[cfg(not(target_os = "android"))]
pub mod slot;
