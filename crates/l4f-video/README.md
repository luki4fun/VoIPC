# l4f-video

Screen-share video: H.264/H.265 encode (hardware first: NVENC, Quick Sync, AMF, VAAPI, then
libx264/libx265) and H.264/H.265/VP8/VP9 decode through FFmpeg. On Android it decodes through
AMediaCodec. Frames are capped at 2048×2048 before FFmpeg allocates them.

## Use

```toml
[dependencies]
l4f-video = { git = "https://github.com/luki4fun/l4f-video.git", tag = "v0.1.0" }
```

FFmpeg 5 or newer, with headers. On Linux the system packages are used; elsewhere, point
`FFMPEG_DIR` at an FFmpeg tree. `Encoder::new` takes the name of one encoder to force, for tests
and support. The caller decides where that name comes from.

## Licence

MIT, see `LICENSE`. FFmpeg's own licence applies to the build you link.
