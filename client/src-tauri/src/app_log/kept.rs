//! The kept copy's store: the last lines in memory and the file they also go to, each file
//! capped, the last run's moved aside at start by the one VoIPC that holds the folder's lock.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

/// This run's file, and the last run's.
pub(crate) const FILE: &str = "voipc.log";
pub(crate) const PREVIOUS: &str = "voipc.previous.log";
/// Held while a VoIPC writes the files: a second one started meanwhile leaves them alone.
pub(crate) const LOCK: &str = "voipc.lock";

/// Room kept at the end of a file for the line that says it stopped.
const CAP_NOTE_ROOM: u64 = 256;
/// Past the cap, this much more for panic lines only: a crash after a long run still leaves its
/// line on the disk, and a panic loop cannot fill it.
pub(crate) const PANIC_ROOM: u64 = 64 * 1024;

/// The kept lines: a tail in memory, and a file once [`Kept::keep_in`] named its directory.
pub(crate) struct Kept {
    inner: Mutex<Inner>,
    dropped: AtomicU64,
    lines_cap: usize,
    file_cap: u64,
}

#[derive(Default)]
struct Inner {
    tail: VecDeque<String>,
    /// `keep_in` ran: a second call changes nothing.
    named: bool,
    /// Where the files are, once named and ours.
    dir: Option<PathBuf>,
    file: Option<File>,
    /// `voipc.lock`, held for as long as this process lives.
    lock: Option<File>,
    /// Another VoIPC held the lock: this run's lines stay in memory.
    another: bool,
    written: u64,
    /// The file reached its cap: the rest stays in memory, but for panic lines.
    full: bool,
}

impl Kept {
    pub(crate) fn new(lines_cap: usize, file_cap: u64) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            dropped: AtomicU64::new(0),
            lines_cap,
            file_cap,
        }
    }

    /// The files go to `dir` from now on: the last run's `voipc.log` becomes
    /// `voipc.previous.log`, and the new one starts with the lines held so far. A second call
    /// changes nothing. When another VoIPC holds `voipc.lock` (started earlier, still running)
    /// its files are left alone and this run's lines stay in memory ([`Kept::another_running`]).
    pub(crate) fn keep_in(&self, dir: &Path) -> io::Result<()> {
        let mut inner = self.lock();
        if inner.named {
            return Ok(());
        }
        inner.named = true;
        private_dir(dir)?;
        let lock = private_file(OpenOptions::new().create(true).truncate(false).write(true))
            .open(dir.join(LOCK))?;
        // Per open file (flock on Linux, LockFileEx on Windows): a second open conflicts even
        // in the same process
        match lock.try_lock() {
            Ok(()) => inner.lock = Some(lock),
            Err(std::fs::TryLockError::WouldBlock) => {
                inner.another = true;
                return Ok(());
            }
            // A file system without locks: the files as before the lock, rotated at each start
            Err(std::fs::TryLockError::Error(e)) => {
                eprintln!("app log: the log folder cannot be locked ({e})")
            }
        }
        match std::fs::rename(dir.join(FILE), dir.join(PREVIOUS)) {
            Ok(()) => private_mode(&dir.join(PREVIOUS)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            // Kept apart from this run's anyway: it is overwritten below
            Err(e) => eprintln!("app log: the last run's log was not kept ({e})"),
        }
        inner.dir = Some(dir.to_path_buf());
        let file = private_file(OpenOptions::new().create(true).write(true).truncate(true))
            .open(dir.join(FILE))?;
        private_mode(&dir.join(FILE));
        inner.file = Some(file);
        inner.written = 0;
        let held: Vec<String> = inner.tail.iter().cloned().collect();
        self.write(&mut inner, &held);
        Ok(())
    }

    /// Another VoIPC held the log folder when [`Kept::keep_in`] ran: this run has no file, and
    /// no run before of its own.
    pub(crate) fn another_running(&self) -> bool {
        self.lock().another
    }

    /// Lines into the tail, and into the file while it has room.
    pub(crate) fn push(&self, lines: &[String]) {
        let mut inner = self.lock();
        self.remember(&mut inner, lines);
        self.write(&mut inner, lines);
    }

    /// A panic's line: as [`Kept::push`], but it gives up after a short wait for the lock rather
    /// than wait forever (the panicking thread may be the one that holds it), and it goes to a
    /// file past its cap too, within [`PANIC_ROOM`].
    pub(crate) fn push_urgent(&self, line: String) {
        for _ in 0..100 {
            let mut inner = match self.inner.try_lock() {
                Ok(inner) => inner,
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
            };
            let lines = [line];
            self.remember(&mut inner, &lines);
            if self.write(&mut inner, &lines) == 0 {
                self.write_past_cap(&mut inner, &lines[0]);
            }
            return;
        }
    }

    /// This run's lines in memory, oldest first.
    pub(crate) fn tail(&self) -> Vec<String> {
        self.lock().tail.iter().cloned().collect()
    }

    /// The last `n` lines of the previous run's file, oldest first; none before
    /// [`Kept::keep_in`].
    pub(crate) fn previous(&self, n: usize) -> Vec<String> {
        let Some(dir) = self.lock().dir.clone() else {
            return Vec::new();
        };
        let Ok(bytes) = std::fs::read(dir.join(PREVIOUS)) else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(n)..]
            .iter()
            .map(|l| l.to_string())
            .collect()
    }

    /// A line the writer could not take in time.
    pub(crate) fn note_dropped(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn remember(&self, inner: &mut Inner, lines: &[String]) {
        for line in lines {
            if inner.tail.len() == self.lines_cap {
                inner.tail.pop_front();
            }
            inner.tail.push_back(line.clone());
        }
    }

    /// Appends what fits under the cap; the first line that does not ends the file with a
    /// line that says so. The lines it wrote.
    fn write(&self, inner: &mut Inner, lines: &[String]) -> usize {
        if inner.full || inner.file.is_none() {
            return 0;
        }
        let room = self.file_cap.saturating_sub(CAP_NOTE_ROOM);
        let mut out = String::new();
        let mut full = false;
        let mut count = 0;
        for line in lines {
            let len = line.len() as u64 + 1;
            if inner.written + out.len() as u64 + len > room {
                full = true;
                break;
            }
            out.push_str(line);
            out.push('\n');
            count += 1;
        }
        if full {
            out.push_str(&format!(
                "[the log stops here: it reached {} KiB. Later lines are only in memory, and a \
                 problem report made in this run carries them]\n",
                self.file_cap / 1024
            ));
        }
        let Some(file) = inner.file.as_mut() else {
            return 0;
        };
        match file.write_all(out.as_bytes()) {
            Ok(()) => inner.written += out.len() as u64,
            Err(e) => {
                // A disk that says no once will say it again: memory only from here
                eprintln!("app log: writing failed ({e}); memory only from now on");
                inner.file = None;
                return 0;
            }
        }
        // Still open: a panic's line may follow (`write_past_cap`)
        inner.full |= full;
        count
    }

    /// A panic's line into a file past its cap, while [`PANIC_ROOM`] lasts.
    fn write_past_cap(&self, inner: &mut Inner, line: &str) {
        let len = line.len() as u64 + 1;
        if inner.written + len > self.file_cap + PANIC_ROOM {
            return;
        }
        let Some(file) = inner.file.as_mut() else {
            return;
        };
        if file.write_all(format!("{line}\n").as_bytes()).is_ok() {
            inner.written += len;
        }
    }
}

/// `dir`, made if missing, that only this user reads (0700 on unix), as the data directory is
/// (`config::data_dir`): the log names servers and accounts.
fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    // One made before the mode was set
    #[cfg(unix)]
    private_mode_of(dir, 0o700);
    Ok(())
}

/// A file this opens is made 0600 on unix.
fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// An existing file made 0600 on unix (one an older build made, the last run's moved aside).
fn private_mode(_path: &Path) {
    #[cfg(unix)]
    private_mode_of(_path, 0o600);
}

#[cfg(unix)]
fn private_mode_of(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        eprintln!(
            "app log: {} could not be made private ({e})",
            path.display()
        );
    }
}
