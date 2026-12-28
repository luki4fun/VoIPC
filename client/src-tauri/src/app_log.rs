//! Where the app's log lines go: stdout (logcat on Android) under `RUST_LOG`, and a kept copy on
//! a fixed filter, in memory and in `<data dir>/logs/voipc.log`, for the problem report.
//!
//! - **The console** is as it always was: the env filter decides, `RUST_LOG` overrides it.
//! - **The kept copy** has a filter of its own that `RUST_LOG` cannot widen ([`KEPT_FILTER`]):
//!   our crates at info, the Signal library not at all, everything else at warn. The Signal
//!   library writes key ids at info and identity, ratchet and base keys in its warnings and
//!   errors, and a file the report carries is no place for any of them.
//! - **Never blocking**: a line goes through a bounded channel to a writer thread, and a full
//!   channel drops it and counts it. An audio thread that logs never waits on a disk.
//! - **Where**: the last [`TAIL_LINES`] lines in memory, and the file, which at start first moves
//!   the last run's to `voipc.previous.log`. Each file stops at [`FILE_CAP`] and says so. On
//!   Android the data directory is known only in setup: lines stay in memory until
//!   [`keep_in`] names it. The folder is 0700 and its files 0600 on unix. A second VoIPC
//!   started while one runs finds `voipc.lock` held and leaves the files alone: its own lines
//!   stay in memory, and its report says so.
//! - **A panic** writes its line straight to the file (past its cap too, a little) and the tail,
//!   then runs the hook before.

mod kept;
#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::path::Path;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Once, OnceLock};
use std::time::SystemTime;

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, Layer};

pub(crate) use kept::Kept;

/// What the kept copy holds, fixed: our crates at info, the rest at warn. Android's logcat
/// filter before 1.17 (privacy-vetted: libsignal writes base keys and prekey ids at info) plus
/// the share's frame path, so "H264 encoder: using NVENC" lands in a report too.
///
/// The Signal library's crates are off entirely: its warnings and errors name a peer's identity
/// key, ratchet and base keys in hex ("Identity key 05ab… is not trusted", "Failed to decrypt …
/// with ratchet key"). These are the targets libsignal v0.105.4 logs under (`log` crate,
/// `module_path!`); voipc-crypto's own lines still say what failed. The report's redaction
/// blanks any long hex run too, as a second net (`problem-report-rules.ts`).
pub(crate) const KEPT_FILTER: &[(&str, LevelFilter)] = &[
    ("voipc_client_lib", LevelFilter::INFO),
    ("voipc_share", LevelFilter::INFO),
    ("voipc_crypto", LevelFilter::INFO),
    ("voipc_protocol", LevelFilter::INFO),
    ("l4f_video", LevelFilter::INFO),
    ("l4f_audio", LevelFilter::INFO),
    ("libsignal_protocol", LevelFilter::OFF),
    ("libsignal_core", LevelFilter::OFF),
    ("signal_crypto", LevelFilter::OFF),
    ("spqr", LevelFilter::OFF),
];

/// The lines kept in memory: this run's tail in a report.
pub(crate) const TAIL_LINES: usize = 4000;
/// Where each log file stops growing.
pub(crate) const FILE_CAP: u64 = 4 * 1024 * 1024;
/// Lines on their way to the writer; past it a line is dropped and counted.
const CHANNEL_LINES: usize = 1024;
/// A longer line is cut here (a debug dump must not take the file).
pub(crate) const LINE_CAP: usize = 4096;
/// The previous run's lines a report carries.
pub(crate) const PREVIOUS_LINES: usize = 2000;

/// This process's kept copy, made by the first [`init`].
static KEPT: OnceLock<Arc<Kept>> = OnceLock::new();

/// The kept copy's filter: [`KEPT_FILTER`], and warn for every other target. Nothing reads the
/// environment here.
pub(crate) fn kept_filter() -> Targets {
    Targets::new()
        .with_default(LevelFilter::WARN)
        .with_targets(KEPT_FILTER.iter().copied())
}

/// Sets up logging for the process: the console as before, and the kept copy. Safe to call
/// again (Android runs `run()` again when its activity is made again): the second call changes
/// nothing.
pub fn init() {
    let mut first = false;
    let kept = KEPT.get_or_init(|| {
        first = true;
        Arc::new(Kept::new(TAIL_LINES, FILE_CAP))
    });
    if !first {
        return;
    }
    let (tx, rx) = sync_channel(CHANNEL_LINES);
    let writer = kept.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("app-log".into())
        .spawn(move || write_lines(rx, &writer))
    {
        // No writer: every line is dropped and counted, the console still works
        eprintln!("app log: no writer thread ({e})");
    }
    let kept_layer = KeptLayer::new(tx, kept.clone());

    #[cfg(target_os = "android")]
    {
        // Filtered, because this layer had none. Two reasons, and the second is the serious
        // one.
        //
        // Volume: the JNI wrapper traces three lines per call and quinn traces every packet,
        // which on a phone idling in a voice channel measured ~20,000 lines and 6.7 MB a
        // second.
        //
        // Contents: logcat outlives the session and lands in any bug report, and at `info`
        // the Signal implementation writes base keys, prekey ids and sender-key distribution
        // ids into it. In an app whose whole argument is that the keys stay with the people
        // talking, that is the last place they should be.
        //
        // So the default is our own crates at info and everything else at warn — third-party
        // problems still surface, third-party bookkeeping does not. RUST_LOG overrides it for
        // a debugging run.
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            "warn,\
             voipc_client_lib=info,\
             voipc_share=info,\
             l4f_audio=info,\
             voipc_crypto=info,\
             voipc_protocol=info,\
             l4f_video=info"
                .into()
        });
        // try_init: a second activity's run() finds the first one's subscriber
        let _ = compose(tracing_android::layer("VoIPC").ok(), filter, kept_layer).try_init();
    }
    #[cfg(not(target_os = "android"))]
    {
        let filter =
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "voipc_client_lib=info".into());
        let _ = compose(tracing_subscriber::fmt::layer(), filter, kept_layer).try_init();
    }

    install_panic_hook();

    // The desktop knows its data directory now; Android names it in setup
    #[cfg(not(target_os = "android"))]
    keep_in(&crate::config::data_dir());
}

/// The console layer under its env filter, and the kept copy under its own.
pub(crate) fn compose<L>(
    console: L,
    env: EnvFilter,
    kept: KeptLayer,
) -> impl Subscriber + Send + Sync + for<'a> LookupSpan<'a>
where
    L: Layer<tracing_subscriber::Registry> + Send + Sync + 'static,
{
    tracing_subscriber::registry()
        .with(console.with_filter(env))
        .with(kept.with_filter(kept_filter()))
}

/// From now on the kept copy also goes to `<data_dir>/logs/voipc.log`, after the last run's
/// file became `voipc.previous.log`. What came before is written first. Only the first call
/// counts: a second one would move this run's own file away.
pub fn keep_in(data_dir: &Path) {
    let Some(kept) = KEPT.get() else { return };
    if let Err(e) = kept.keep_in(&data_dir.join("logs")) {
        tracing::warn!("the app log stays in memory only: {e}");
    } else if kept.another_running() {
        tracing::info!("another VoIPC is running: this run's log stays in memory only");
    }
}

/// Another VoIPC held the log folder when this one started: this run's log is in memory only.
pub(crate) fn another_running() -> bool {
    KEPT.get().is_some_and(|k| k.another_running())
}

/// This run's kept lines, oldest first.
pub(crate) fn this_run() -> Vec<String> {
    KEPT.get().map(|k| k.tail()).unwrap_or_default()
}

/// The previous run's last `n` lines, oldest first (none before [`keep_in`]).
pub(crate) fn previous_run(n: usize) -> Vec<String> {
    KEPT.get().map(|k| k.previous(n)).unwrap_or_default()
}

/// Lines dropped because the writer was behind.
pub(crate) fn dropped() -> u64 {
    KEPT.get().map(|k| k.dropped()).unwrap_or(0)
}

/// The writer: each batch of lines that came into the tail and the file at once.
fn write_lines(rx: Receiver<String>, kept: &Kept) {
    while let Ok(first) = rx.recv() {
        let mut batch = vec![first];
        while batch.len() < 256 {
            match rx.try_recv() {
                Ok(line) => batch.push(line),
                Err(_) => break,
            }
        }
        kept.push(&batch);
    }
}

/// A panic's line goes straight to the file, before the hook that was there runs (which prints
/// it, or ends the process).
fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(kept) = KEPT.get() {
                kept.push_urgent(panic_line(info, SystemTime::now()));
            }
            before(info);
        }));
    });
}

/// One panic as a kept line.
pub(crate) fn panic_line(info: &std::panic::PanicHookInfo<'_>, at: SystemTime) -> String {
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".into());
    let thread = std::thread::current();
    let mut line = format!(
        "{} PANIC thread '{}'",
        utc(at),
        thread.name().unwrap_or("unnamed")
    );
    if let Some(loc) = info.location() {
        let _ = write!(line, " at {}:{}:{}", loc.file(), loc.line(), loc.column());
    }
    let _ = write!(line, ": {payload}");
    one_line(&mut line);
    cut(&mut line);
    line
}

/// The kept copy's layer: each event as one line, handed to the writer without waiting.
pub(crate) struct KeptLayer {
    tx: SyncSender<String>,
    kept: Arc<Kept>,
}

impl KeptLayer {
    pub(crate) fn new(tx: SyncSender<String>, kept: Arc<Kept>) -> Self {
        Self { tx, kept }
    }
}

impl<S> Layer<S> for KeptLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let line = format_line(event, SystemTime::now());
        match self.tx.try_send(line) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.kept.note_dropped()
            }
        }
    }
}

/// `<time> <LEVEL> <target>: <message> <field>=<value>…`, at most [`LINE_CAP`] bytes.
pub(crate) fn format_line(event: &Event<'_>, at: SystemTime) -> String {
    let meta = event.metadata();
    let mut fields = Fields::default();
    event.record(&mut fields);
    let target = fields.log_target.as_deref().unwrap_or(meta.target());
    let mut line = format!(
        "{} {:>5} {target}: {}",
        utc(at),
        meta.level(),
        fields.message
    );
    if !fields.rest.is_empty() {
        line.push(' ');
        line.push_str(&fields.rest);
    }
    one_line(&mut line);
    cut(&mut line);
    line
}

/// Writes out what would end the line or steer a terminal (control characters, and the line and
/// paragraph separators), as `\n` or `\u{1b}`: text from a server is in some lines, and a line
/// break in it made a line of its own that looked like ours. A space follows, so that a name or an
/// address right behind one is still a word of its own to the report's blanking
/// (`problem-report-rules.ts`).
fn one_line(line: &mut String) {
    let steers = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if !line.contains(steers) {
        return;
    }
    let mut out = String::with_capacity(line.len() + 16);
    for c in line.chars() {
        if steers(c) {
            out.extend(c.escape_default());
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    *line = out;
}

/// Cuts a line at [`LINE_CAP`] bytes, on a character boundary.
fn cut(line: &mut String) {
    if line.len() > LINE_CAP {
        let mut end = LINE_CAP;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push_str(" [cut]");
    }
}

/// An event's message and its other fields. A line from the `log` crate names its real target
/// in `log.target`; its other `log.` fields (file, line) are left out.
#[derive(Default)]
struct Fields {
    message: String,
    rest: String,
    log_target: Option<String>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.message.push_str(value),
            "log.target" => self.log_target = Some(value.to_string()),
            name if name.starts_with("log.") => {}
            _ => self.record_debug(field, &value),
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => {
                let _ = write!(self.message, "{value:?}");
            }
            name if name.starts_with("log.") => {}
            name => {
                if !self.rest.is_empty() {
                    self.rest.push(' ');
                }
                let _ = write!(self.rest, "{name}={value:?}");
            }
        }
    }
}

/// A time as UTC to the millisecond: `2026-12-17T20:31:05.123Z`.
pub(crate) fn utc(at: SystemTime) -> String {
    let since = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since.as_secs() as i64;
    let (days, day_secs) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        day_secs / 3600,
        day_secs / 60 % 60,
        day_secs % 60,
        since.subsec_millis()
    )
}
