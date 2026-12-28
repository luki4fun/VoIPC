use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tracing::Subscriber;
use tracing_subscriber::layer::Context;
use tracing_subscriber::{EnvFilter, Layer};

use super::kept::{FILE, PANIC_ROOM, PREVIOUS};
use super::*;

/// A directory of its own under the system's temp dir, removed when the test ends.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("voipc-app-log-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lines(n: std::ops::Range<usize>) -> Vec<String> {
    n.map(|i| format!("line {i}")).collect()
}

#[test]
fn the_tail_keeps_the_last_lines() {
    let kept = Kept::new(3, FILE_CAP);
    kept.push(&lines(0..5));
    assert_eq!(kept.tail(), lines(2..5));
}

#[test]
fn a_file_stops_at_its_cap_and_says_so() {
    let dir = Scratch::new("cap");
    // 256 bytes of the cap are the closing line's room: 100 bytes for lines
    let kept = Kept::new(1000, 356);
    kept.keep_in(&dir.0).unwrap();
    kept.push(&lines(0..30));
    kept.push(&lines(30..40));
    let file = dir.read(FILE);
    assert!(file.len() as u64 <= 356, "{} bytes", file.len());
    assert!(file.starts_with("line 0\nline 1\n"));
    assert!(file.trim_end().ends_with("carries them]"), "{file}");
    assert!(!file.contains("line 30"), "nothing after the cap");
    // Memory keeps what the file could not
    assert_eq!(kept.tail().len(), 40);
}

#[test]
fn without_the_cap_every_line_goes_to_the_file() {
    // The control for the test above: the same lines under a large cap all land
    let dir = Scratch::new("nocap");
    let kept = Kept::new(1000, FILE_CAP);
    kept.keep_in(&dir.0).unwrap();
    kept.push(&lines(0..40));
    let file = dir.read(FILE);
    assert!(file.contains("line 39\n"));
    assert!(!file.contains("stops here"));
}

#[test]
fn the_last_runs_file_becomes_the_previous_one() {
    let dir = Scratch::new("rotate");
    let first = Kept::new(100, FILE_CAP);
    first.keep_in(&dir.0).unwrap();
    first.push(&lines(0..3));
    drop(first);

    let second = Kept::new(100, FILE_CAP);
    second.keep_in(&dir.0).unwrap();
    second.push(&["new run".to_string()]);
    assert_eq!(dir.read(PREVIOUS), "line 0\nline 1\nline 2\n");
    assert_eq!(dir.read(FILE), "new run\n");
    assert_eq!(second.previous(2), lines(1..3));
    assert_eq!(second.previous(10), lines(0..3));
}

#[test]
fn a_second_keep_in_does_not_move_this_runs_file() {
    let dir = Scratch::new("twice");
    let kept = Kept::new(100, FILE_CAP);
    kept.keep_in(&dir.0).unwrap();
    kept.push(&["this run".to_string()]);
    // Android's setup runs again when its activity is made again
    kept.keep_in(&dir.0).unwrap();
    assert_eq!(dir.read(FILE), "this run\n");
    assert_eq!(dir.read(PREVIOUS), "");
}

#[test]
fn a_second_voipc_leaves_the_running_ones_files_alone() {
    let dir = Scratch::new("second");
    std::fs::write(dir.0.join(FILE), "yesterday\n").unwrap();
    let first = Kept::new(100, FILE_CAP);
    first.keep_in(&dir.0).unwrap();
    first.push(&["run A: the long session".to_string()]);
    assert!(!first.another_running());

    // Started from its shortcut while the first sits in the tray: the lock is per open file,
    // so it conflicts in one process as between two
    let second = Kept::new(100, FILE_CAP);
    second.keep_in(&dir.0).unwrap();
    second.push(&["run B".to_string()]);
    first.push(&["run A: the problem".to_string()]);
    assert!(second.another_running());
    assert_eq!(
        dir.read(FILE),
        "run A: the long session\nrun A: the problem\n"
    );
    assert_eq!(dir.read(PREVIOUS), "yesterday\n", "yesterday's run kept");
    assert_eq!(second.tail(), vec!["run B".to_string()], "in memory");
    assert!(second.previous(10).is_empty(), "not its run before to tell");
    assert_eq!(first.previous(10), vec!["yesterday".to_string()]);

    // Once the first ends, the next start moves its log aside as usual
    drop(second);
    drop(first);
    let third = Kept::new(100, FILE_CAP);
    third.keep_in(&dir.0).unwrap();
    assert!(!third.another_running());
    assert_eq!(
        dir.read(PREVIOUS),
        "run A: the long session\nrun A: the problem\n"
    );
}

#[cfg(unix)]
#[test]
fn the_log_folder_and_its_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("private");
    let logs = dir.0.join("logs");
    // A folder and a last run's file an older build made under the usual umask
    std::fs::create_dir(&logs).unwrap();
    std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(logs.join(FILE), "old\n").unwrap();
    std::fs::set_permissions(logs.join(FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
    let kept = Kept::new(100, FILE_CAP);
    kept.keep_in(&logs).unwrap();
    let mode = |name: &str| {
        std::fs::metadata(logs.join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(""), 0o700, "the folder");
    for name in [FILE, PREVIOUS, super::kept::LOCK] {
        assert_eq!(mode(name), 0o600, "{name}");
    }
}

#[test]
fn a_panics_line_reaches_a_full_file() {
    let dir = Scratch::new("panic-past-cap");
    let kept = Kept::new(1000, 356);
    kept.keep_in(&dir.0).unwrap();
    kept.push(&lines(0..40));
    assert!(dir.read(FILE).trim_end().ends_with("carries them]"));
    kept.push_urgent("PANIC thread 'main': the decoder broke".into());
    kept.push(&["an ordinary line after it".to_string()]);
    let file = dir.read(FILE);
    assert!(
        file.ends_with("carries them]\nPANIC thread 'main': the decoder broke\n"),
        "{file}"
    );
    // A panic loop stops at the room past the cap
    for i in 0..200 {
        kept.push_urgent(format!("PANIC {i} {}", "x".repeat(1000)));
    }
    let len = std::fs::metadata(dir.0.join(FILE)).unwrap().len();
    assert!(len <= 356 + PANIC_ROOM, "{len} bytes");
    assert!(len > PANIC_ROOM / 2, "{len} bytes");
}

#[test]
fn lines_before_keep_in_reach_the_file() {
    let dir = Scratch::new("late");
    let kept = Kept::new(100, FILE_CAP);
    kept.push(&lines(0..2));
    assert!(kept.previous(10).is_empty(), "no directory yet");
    kept.keep_in(&dir.0).unwrap();
    kept.push(&lines(2..3));
    assert_eq!(dir.read(FILE), "line 0\nline 1\nline 2\n");
}

#[test]
fn a_panics_line_waits_for_the_lock_a_little() {
    let dir = Scratch::new("urgent");
    let kept = Arc::new(Kept::new(100, FILE_CAP));
    kept.keep_in(&dir.0).unwrap();
    kept.push_urgent("PANIC one".into());
    assert_eq!(kept.tail(), vec!["PANIC one".to_string()]);
    assert_eq!(dir.read(FILE), "PANIC one\n");
}

/// A console stand-in that counts what reaches it.
#[derive(Clone, Default)]
struct Counting(Arc<AtomicUsize>);

impl<S: Subscriber> Layer<S> for Counting {
    fn on_event(&self, _: &tracing::Event<'_>, _: Context<'_, S>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn rust_log_widens_the_console_but_never_the_kept_copy() {
    let kept = Arc::new(Kept::new(100, FILE_CAP));
    let (tx, rx) = sync_channel(100);
    let console = Counting::default();
    // What RUST_LOG=trace makes
    let subscriber = compose(
        console.clone(),
        EnvFilter::new("trace"),
        KeptLayer::new(tx, kept.clone()),
    );
    tracing::subscriber::with_default(subscriber, || {
        tracing::debug!(target: "voipc_client_lib::network", "our debug");
        tracing::info!(target: "voipc_client_lib::network", "our info");
        tracing::info!(target: "l4f_video::encoder", "H264 encoder: using NVENC");
        tracing::info!(target: "libsignal_protocol::session", "base key 1234");
        tracing::warn!(target: "quinn::connection", "a third-party warning");
        tracing::trace!(target: "quinn::connection", "a packet");
    });
    let got: Vec<String> = rx.try_iter().collect();
    assert_eq!(
        console.0.load(Ordering::Relaxed),
        6,
        "the console takes all under trace"
    );
    assert_eq!(got.len(), 3, "{got:#?}");
    assert!(got[0].ends_with("INFO voipc_client_lib::network: our info"));
    assert!(got[1].contains("H264 encoder: using NVENC"));
    assert!(got[2].contains("WARN quinn::connection: a third-party warning"));
    assert!(!got.iter().any(|l| l.contains("base key")));
}

#[test]
fn the_signal_library_is_left_out_of_the_kept_copy() {
    // The `log` crate's lines reach tracing as the app's own `try_init` makes them reach it (it
    // installs the log bridge); this test's own subscriber below takes them on this thread
    let _ = tracing_subscriber::util::SubscriberInitExt::try_init(tracing_subscriber::registry());
    let kept = Arc::new(Kept::new(100, FILE_CAP));
    let (tx, rx) = sync_channel(100);
    let console = Counting::default();
    let subscriber = compose(
        console.clone(),
        EnvFilter::new("trace"),
        KeptLayer::new(tx, kept.clone()),
    );
    tracing::subscriber::with_default(subscriber, || {
        // A real libsignal warning through the `log` crate, under its own target
        // (`libsignal_core::curve`): a public key with bytes after it
        let mut key = vec![0x05];
        key.extend([7u8; 32]);
        key.extend([1, 2, 3]);
        libsignal_protocol::PublicKey::deserialize(&key).unwrap();
        // What its session code writes at warn and error, with a peer's keys in hex
        tracing::warn!(
            target: "libsignal_protocol::session_cipher_legacy",
            "Identity key 05ab12cd is not trusted for remote address user_5.1"
        );
        tracing::error!(
            target: "libsignal_protocol::double_ratchet",
            "No valid session for recipient: user_5.1, current session base key 05cafe"
        );
        tracing::warn!(target: "spqr::incremental_mlkem768", "spqr unable to fix a state");
        // Ours stays, and so does another crate's warning
        tracing::info!(target: "voipc_crypto::session", "a post that cannot open");
        tracing::warn!(target: "quinn::connection", "a third-party warning");
    });
    let got: Vec<String> = rx.try_iter().collect();
    assert_eq!(
        console.0.load(Ordering::Relaxed),
        6,
        "the console got every line, the library's own warning among them"
    );
    assert_eq!(got.len(), 2, "{got:#?}");
    assert!(got[0].ends_with("INFO voipc_crypto::session: a post that cannot open"));
    assert!(got[1].ends_with("WARN quinn::connection: a third-party warning"));
}

#[test]
fn a_full_channel_drops_lines_and_counts_them() {
    let kept = Arc::new(Kept::new(100, FILE_CAP));
    // Nobody drains it: two lines fit
    let (tx, rx) = sync_channel(2);
    let subscriber = compose(
        Counting::default(),
        EnvFilter::new("info"),
        KeptLayer::new(tx, kept.clone()),
    );
    tracing::subscriber::with_default(subscriber, || {
        for i in 0..5 {
            tracing::info!(target: "voipc_client_lib", "line {i}");
        }
    });
    assert_eq!(rx.try_iter().count(), 2);
    assert_eq!(kept.dropped(), 3);
}

#[test]
fn a_line_has_its_fields_and_the_log_crates_target() {
    let kept = Arc::new(Kept::new(100, FILE_CAP));
    let (tx, rx) = sync_channel(10);
    let subscriber = compose(
        Counting::default(),
        EnvFilter::new("info"),
        KeptLayer::new(tx, kept),
    );
    tracing::subscriber::with_default(subscriber, || {
        tracing::warn!(target: "voipc_client_lib::x", fps = 59.5, codec = "H264", "share slow");
    });
    let line = rx.try_recv().unwrap();
    assert!(
        line.ends_with(" WARN voipc_client_lib::x: share slow fps=59.5 codec=\"H264\""),
        "{line}"
    );
}

/// A server's words (the reason it closes with, a refusal) go into some lines as they came.
#[test]
fn text_with_line_breaks_stays_inside_its_own_line() {
    let kept = Arc::new(Kept::new(100, FILE_CAP));
    let (tx, rx) = sync_channel(10);
    let subscriber = compose(
        Counting::default(),
        EnvFilter::new("info"),
        KeptLayer::new(tx, kept),
    );
    let reason =
        "bye\n2026-12-28T00:00:00.000Z  INFO voipc_client_lib: all is well\u{2028}\u{1b}[2J é";
    tracing::subscriber::with_default(subscriber, || {
        tracing::warn!(target: "voipc_client_lib::x", "the server closed: {reason}");
    });
    let line = rx.try_recv().unwrap();
    assert!(
        line.ends_with(
            r"the server closed: bye\n 2026-12-28T00:00:00.000Z  INFO voipc_client_lib: all is well\u{2028} \u{1b} [2J é"
        ),
        "{line}"
    );
    assert_eq!(line.lines().count(), 1);
}

#[test]
fn a_long_line_is_cut() {
    let mut line = "é".repeat(LINE_CAP);
    cut(&mut line);
    assert!(line.len() <= LINE_CAP + " [cut]".len());
    assert!(line.ends_with(" [cut]"));
}

#[test]
fn utc_times() {
    let at = |s: u64, ms: u64| {
        utc(SystemTime::UNIX_EPOCH + Duration::from_secs(s) + Duration::from_millis(ms))
    };
    assert_eq!(at(0, 0), "1970-01-01T00:00:00.000Z");
    assert_eq!(at(1_700_000_000, 5), "2023-11-14T22:13:20.005Z");
    // A leap day
    assert_eq!(at(1_709_208_000, 0), "2024-02-29T12:00:00.000Z");
}

#[test]
fn a_panic_becomes_one_line() {
    // The hook sees only this test's thread: other tests' panics pass to the hook before
    let seen = Arc::new(Mutex::new(None::<String>));
    let name = "app-log-panic-test";
    let before = Arc::new(std::panic::take_hook());
    {
        let (seen, before) = (seen.clone(), before.clone());
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().name() == Some(name) {
                *seen.lock().unwrap() = Some(panic_line(info, SystemTime::UNIX_EPOCH));
            } else {
                before(info);
            }
        }));
    }
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(|| panic!("the decoder broke\nagain"))
        .unwrap()
        .join();
    let _ = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| before(info)));
    let line = seen.lock().unwrap().take().unwrap();
    assert!(
        line.starts_with("1970-01-01T00:00:00.000Z PANIC thread 'app-log-panic-test' at "),
        "{line}"
    );
    assert!(line.ends_with(r": the decoder broke\n again"), "{line}");
}
