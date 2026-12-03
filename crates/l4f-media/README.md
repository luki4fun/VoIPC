# l4f-media

Pictures from other people, made safe to show. A PNG/APNG, GIF, WebP or JPEG is decoded by
memory-safe Rust under fixed budgets, fitted into a box, and written out again as a PNG (APNG when
it moves) whose every byte this crate chose. Hand only that to a WebView or an image library.

- `sanitize`: any supported picture in, a fresh PNG out.
- `read_pack`: the pictures in a .zip or .wastickers, in memory only.

Every decoder it uses forbids `unsafe`. zune-jpeg is built without its SIMD features, which are its
only unsafe code; keep them off in whatever depends on this crate.

## Use

```toml
[dependencies]
l4f-media = { git = "https://github.com/luki4fun/l4f-media.git", tag = "v0.1.0" }
```

`fuzz_media` (behind `cfg(any(test, fuzzing))`) is the fuzz entry point. The inputs that once
crashed it live in `fuzz/regressions/media/`, and `cargo test` replays them.

## Licence

MIT, see `LICENSE`.
