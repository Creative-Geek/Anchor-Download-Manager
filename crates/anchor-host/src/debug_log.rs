//! The host's share of the logs: one file per process under `<data dir>/logs` (P-20).
//!
//! ADR-0013 keeps `debug_mode` in the host's settings table, and the window's console dies with
//! the window — which is exactly the state of the world when a background daemon misbehaves. So
//! every host process keeps its own file for as long as it runs, whether or not a console was
//! asked for: the run that misbehaves is usually the one nobody was watching. The window keeps
//! `anchor.log`, the extension bridge keeps `anchor-nm.log`, and the daemon keeps
//! `anchor-host.log`: one file, one writer, no locking.
//!
//! A file stops at [`MAX_BYTES`] and leaves at most [`HISTORY`] previous copies beside it, so a
//! long run cannot fill the disk. Rotation happens while writing as well as at startup.
//!
//! Best effort throughout. Debug logging is a diagnostic; it never fails a run, so every I/O
//! problem here is reported as an absent file and the host carries on to stderr alone.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The folder both processes keep their logs in, under the data directory.
pub const DIR_NAME: &str = "logs";
/// The daemon's log file.
pub const DAEMON_FILE: &str = "anchor-host.log";
/// The extension bridge's log file (one bridge process per handoff).
pub const BRIDGE_FILE: &str = "anchor-nm.log";
/// A log rotates once it would grow past this: 4 MiB, the same limit as the window's
/// (`Log::kMaxLogBytes`).
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// How many previous files a rotation keeps: the current file plus `.1` and `.2`.
pub const HISTORY: usize = 2;

/// Where `file_name`'s log lives for a given data directory.
pub fn path(data_dir: &Path, file_name: &str) -> PathBuf {
    data_dir.join(DIR_NAME).join(file_name)
}

/// Where rotation slot `slot` (1-based) lives: `anchor-host.log.1`, `anchor-host.log.2`.
fn rotated_path(file_path: &Path, slot: usize) -> PathBuf {
    let Some(name) = file_path.file_name().and_then(|name| name.to_str()) else {
        return file_path.to_path_buf();
    };
    file_path.with_file_name(format!("{name}.{slot}"))
}

/// Opens `file_name`'s log for appending, rotating a file that outgrew [`MAX_BYTES`].
///
/// `None` when the folder or the file cannot be opened (a read-only data directory, say): the
/// run continues with stderr only.
pub fn open(data_dir: &Path, file_name: &str) -> Option<File> {
    let file_path = path(data_dir, file_name);
    let parent = file_path.parent()?;
    std::fs::create_dir_all(parent).ok()?;
    rotate_if_larger_than(&file_path, MAX_BYTES);
    open_append(&file_path)
}

/// Opens `file_name`'s log and wraps it as the sink `tracing` writes through: stderr and the file
/// get the same lines, and the file rotates itself when it reaches the limit.
pub fn sink(data_dir: &Path, file_name: &str) -> Option<StderrAndFile> {
    let file_path = path(data_dir, file_name);
    let file = open(data_dir, file_name)?;
    let written = std::fs::metadata(&file_path).map_or(0, |meta| meta.len());
    Some(StderrAndFile::new(file_path, file, written))
}

fn open_append(file_path: &Path) -> Option<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)
        .ok()
}

/// Renames `file_path` into the history when it is bigger than `max_bytes`. A missing file,
/// too-small file, or failed rename is left alone.
fn rotate_if_larger_than(file_path: &Path, max_bytes: u64) {
    let Ok(meta) = std::fs::metadata(file_path) else {
        return;
    };
    if meta.len() <= max_bytes {
        return;
    }
    rotate(file_path);
}

/// Shifts the history down one: the oldest copy goes, `.1` becomes `.2`, and the file becomes
/// `.1`. The caller closes the file first, because Windows will not rename an open one.
fn rotate(file_path: &Path) {
    let _ = std::fs::remove_file(rotated_path(file_path, HISTORY));
    for slot in (1..HISTORY).rev() {
        let _ = std::fs::rename(
            rotated_path(file_path, slot),
            rotated_path(file_path, slot + 1),
        );
    }
    let _ = std::fs::rename(file_path, rotated_path(file_path, 1));
}

/// The open file behind [`StderrAndFile`], plus how much it holds so a line can rotate it before
/// it crosses the limit.
struct LogFile {
    path: PathBuf,
    file: Option<File>,
    written: u64,
}

impl LogFile {
    fn write_all(&mut self, buf: &[u8]) {
        // The `> 0` guard lets one line larger than the whole limit through instead of rotating
        // an empty file forever.
        if self.written > 0 && self.written + buf.len() as u64 > MAX_BYTES {
            self.rotate();
        }
        if let Some(file) = self.file.as_mut() {
            if file.write_all(buf).is_ok() {
                self.written += buf.len() as u64;
            }
        }
    }

    fn rotate(&mut self) {
        // Dropping the handle before the renames is what lets Windows move the file at all.
        self.file = None;
        rotate(&self.path);
        self.file = open_append(&self.path);
        self.written = 0;
    }
}

/// A `tracing` sink that keeps stderr and the log file in step.
///
/// Two subscriber layers would need the `registry` feature; one writer that writes twice is
/// smaller and gives both places the same formatting.
#[derive(Clone)]
pub struct StderrAndFile {
    sink: Arc<Mutex<LogFile>>,
}

impl StderrAndFile {
    fn new(path: PathBuf, file: File, written: u64) -> Self {
        Self {
            sink: Arc::new(Mutex::new(LogFile {
                path,
                file: Some(file),
                written,
            })),
        }
    }
}

impl Write for StderrAndFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // stderr is a null or closed handle when the window spawns the daemon without a console;
        // a failure there must not cost us the file, and a failed file write must not cost us
        // the run. A poisoned lock means a panic mid-log: the line is dropped, the run goes on.
        let _ = std::io::stderr().write_all(buf);
        if let Ok(mut sink) = self.sink.lock() {
            sink.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stderr().flush();
        if let Ok(mut sink) = self.sink.lock() {
            if let Some(file) = sink.file.as_mut() {
                let _ = file.flush();
            }
        }
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for StderrAndFile {
    type Writer = StderrAndFile;

    fn make_writer(&self) -> Self::Writer {
        self.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_lives_under_the_data_directorys_logs_folder() {
        let data_dir = Path::new("C:/anchor-data");
        assert_eq!(
            path(data_dir, DAEMON_FILE),
            data_dir.join("logs").join("anchor-host.log")
        );
        assert_eq!(
            path(data_dir, BRIDGE_FILE),
            data_dir.join("logs").join("anchor-nm.log")
        );
    }

    #[test]
    fn a_log_that_outgrew_the_limit_rotates_through_two_previous_files() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let file_path = tmp.path().join(DAEMON_FILE);
        let first = rotated_path(&file_path, 1);
        let second = rotated_path(&file_path, 2);

        std::fs::write(&file_path, b"0123456789").expect("seed");
        rotate_if_larger_than(&file_path, 4);
        assert!(!file_path.exists(), "the oversized file moved");
        assert_eq!(std::fs::read(&first).expect("rotated"), b"0123456789");

        std::fs::write(&file_path, b"abcdefghij").expect("seed again");
        rotate_if_larger_than(&file_path, 4);
        assert_eq!(std::fs::read(&first).expect("rotated"), b"abcdefghij");
        assert_eq!(
            std::fs::read(&second).expect("older"),
            b"0123456789",
            "the previous rotation moved down one"
        );

        std::fs::write(&file_path, b"KLMNOPQRST").expect("seed a third time");
        rotate_if_larger_than(&file_path, 4);
        assert_eq!(std::fs::read(&first).expect("rotated"), b"KLMNOPQRST");
        assert_eq!(std::fs::read(&second).expect("older"), b"abcdefghij");
        assert!(
            !rotated_path(&file_path, HISTORY + 1).exists(),
            "a fourth file is never made: the oldest goes instead"
        );

        std::fs::write(&file_path, b"tiny").expect("seed small");
        rotate_if_larger_than(&file_path, 4);
        assert!(file_path.exists(), "a small file stays where it is");
    }

    #[test]
    fn opening_a_log_creates_the_folder_and_appends() {
        let tmp = tempfile::tempdir().expect("temp dir");

        let mut first = open(tmp.path(), DAEMON_FILE).expect("open");
        first.write_all(b"one\n").expect("write");
        drop(first);

        let mut second = open(tmp.path(), DAEMON_FILE).expect("reopen");
        second.write_all(b"two\n").expect("write");
        drop(second);

        let text = std::fs::read_to_string(path(tmp.path(), DAEMON_FILE)).expect("read");
        assert_eq!(text, "one\ntwo\n", "a restart appends to what is there");
    }

    #[test]
    fn a_running_log_rotates_itself_at_the_limit() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let file = open(tmp.path(), DAEMON_FILE).expect("open");
        let mut sink = LogFile {
            path: path(tmp.path(), DAEMON_FILE),
            file: Some(file),
            written: 0,
        };

        // Well under the limit: one file, no history.
        sink.write_all(b"first\n");
        assert!(!rotated_path(&sink.path, 1).exists());

        // Pretend the file already holds `MAX_BYTES`: the next line rotates it, and the line
        // lands in the fresh file.
        sink.written = MAX_BYTES;
        sink.write_all(b"second\n");
        assert_eq!(
            std::fs::read_to_string(rotated_path(&sink.path, 1)).expect("history"),
            "first\n"
        );
        assert_eq!(
            std::fs::read_to_string(&sink.path).expect("current"),
            "second\n",
            "the rotated file took the whole previous content and the new line starts fresh"
        );
    }
}
