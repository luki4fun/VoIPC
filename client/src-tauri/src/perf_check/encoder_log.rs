//! Which share encoder opened and why the ones tried before it did not: l4f-video's own lines
//! around the open, caught by a subscriber of the check's own on the thread that opens it.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

#[cfg(test)]
mod tests;

/// A reason kept at most this long: an FFmpeg error is a line, never a page.
const MOST_WHY: usize = 200;

/// An encoder l4f-video tried and passed over, and why.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct Skipped {
    pub name: String,
    pub why: String,
}

/// What the open said of itself.
#[derive(Debug, PartialEq)]
pub(crate) struct Opened {
    /// The FFmpeg encoder that opened (`h264_nvenc`, `libx264`, …); None when it said nothing.
    pub encoder: Option<String>,
    pub tried: Vec<Skipped>,
    /// The forced one (`VOIPC_VIDEO_ENCODER`) was left out or did not open.
    pub forced_failed: bool,
}

/// Runs `open` with l4f-video's lines caught: its answer, and the lines in order.
pub(crate) fn caught<T>(open: impl FnOnce() -> T) -> (T, Vec<String>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    // Made before the open: making a dispatcher asks every call site again, so l4f-video's lines
    // come here even where the app's own filter had turned them off
    let dispatch = tracing::Dispatch::new(Catch {
        lines: lines.clone(),
    });
    let out = tracing::dispatcher::with_default(&dispatch, open);
    let lines = std::mem::take(&mut *lines.lock().unwrap_or_else(PoisonError::into_inner));
    (out, lines)
}

/// What l4f-video's lines say of the open: "H264 encoder: using … (h264_nvenc)", "… using libx264
/// software encoder", "H264 encoder: h264_qsv not usable: <error>".
pub(crate) fn opened(lines: &[String]) -> Opened {
    let mut out = Opened {
        encoder: None,
        tried: Vec::new(),
        forced_failed: false,
    };
    for line in lines {
        // "forced encoder hevc_nvenc is not a H264 encoder: left out"
        if line.starts_with("forced encoder ") {
            out.forced_failed = true;
            continue;
        }
        let Some((_, said)) = line.split_once("encoder: ") else {
            continue;
        };
        if let Some(how) = said.strip_prefix("using ") {
            out.encoder = if how.ends_with(" software encoder") {
                how.split_whitespace().next().map(str::to_owned)
            } else {
                how.rsplit_once('(')
                    .map(|(_, name)| name.trim_end_matches(')').to_owned())
            };
        } else if let Some((name, why)) = said.split_once(" not usable: ") {
            out.tried.push(Skipped {
                name: name.trim().to_owned(),
                why: why.chars().take(MOST_WHY).collect(),
            });
        } else if said.starts_with("the forced one did not open") {
            out.forced_failed = true;
        }
    }
    out
}

impl Opened {
    /// The one line the app's log keeps of it.
    pub(crate) fn summary(&self) -> String {
        let mut s = format!(
            "performance check: share encoder {}",
            self.encoder.as_deref().unwrap_or("unknown")
        );
        for t in &self.tried {
            let _ = write!(s, "; {} not usable: {}", t.name, t.why);
        }
        if self.forced_failed {
            s += "; the forced encoder did not open";
        }
        s
    }
}

/// Catches l4f-video's lines at info and above, as text.
struct Catch {
    lines: Arc<Mutex<Vec<String>>>,
}

struct Message(String);

impl Visit for Message {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0 += value;
        } else {
            let _ = write!(self.0, " {}={value}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        } else {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }
}

impl Subscriber for Catch {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::INFO && metadata.target().starts_with("l4f_video")
    }
    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::INFO)
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut m = Message(String::new());
        event.record(&mut m);
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(m.0);
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}
