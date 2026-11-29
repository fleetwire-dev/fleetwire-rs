//! A ledger file that keeps the day's total across runs, written atomically.
//!
//! The ledger is a plain text file holding one record: the day being counted and what has been
//! spent on it. [`save_ledger`] never changes the file in place. It writes the whole record to a
//! new file in the same directory, flushes it to disk, and renames it over the old one, so a crash
//! at any point leaves either the previous file or the complete new record, never a part of one.
//! [`load_ledger`] accepts only a complete record and reports anything else as
//! [`LedgerError::Corrupt`] instead of reading it as nothing spent.
//!
//! The ledger works with [`DailyLimitGuard`](crate::DailyLimitGuard): load the entry, resume the
//! guard from it, and save the guard's entry after a paid call is admitted and before it is sent.
//! Saving before sending means a crash between the two counts the call rather than forgets it.
//!
//! ```
//! use fleetwire::api::vehicles::{DataEndpoint, GetVehicleData};
//! use fleetwire_cost::{DailyLimitGuard, DayKey, Microdollars, load_ledger, save_ledger};
//!
//! # let dir = std::env::temp_dir().join(format!("fleetwire-cost-doc-{}", std::process::id()));
//! # std::fs::create_dir_all(&dir).unwrap();
//! let path = dir.join("ledger.txt");
//! let limit = Microdollars::new(10_000);
//! let today = DayKey::new(1);
//! // A made-up VIN. The request is only built, never sent.
//! let req = GetVehicleData::new("00000000000000000", vec![DataEndpoint::ChargeState]).unwrap();
//!
//! let mut guard = match load_ledger(&path).unwrap() {
//!     Some(entry) => DailyLimitGuard::resume(limit, entry),
//!     None => DailyLimitGuard::new(limit),
//! };
//! guard.admit(today, &req).unwrap();
//! save_ledger(&path, guard.entry().unwrap()).unwrap();
//! // ... now send the request exactly once.
//!
//! // The next run starts from what was saved.
//! let entry = load_ledger(&path).unwrap().unwrap();
//! assert_eq!(DailyLimitGuard::resume(limit, entry).spent(today), Microdollars::new(2_000));
//! # std::fs::remove_dir_all(&dir).unwrap();
//! ```
//!
//! One process writes a given ledger at a time. Two writers do not tear the file, but the later
//! save replaces the earlier one, so their totals are not added together. There is no file lock.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::limit::DayKey;
use crate::money::Microdollars;

/// The first line of every ledger file. A file that does not start with it is not a ledger.
const HEADER: &str = "fleetwire-cost ledger v1";

/// The most bytes [`load_ledger`] reads. The longest valid record is well under this, so a larger
/// file is not a ledger and is refused without reading all of it.
const MAX_LEDGER_BYTES: u64 = 128;

/// Makes temporary file names unique within one process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The day being counted and what has been spent on it, as kept in the ledger file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerEntry {
    /// The day the total is for.
    pub day: DayKey,
    /// What has been counted against that day.
    pub spent: Microdollars,
}

impl LedgerEntry {
    /// The file contents for this entry. Every line, the last included, ends with a newline, so
    /// a file cut short anywhere is missing at least its final newline.
    fn to_bytes(self) -> Vec<u8> {
        format!(
            "{HEADER}\nday {}\nspent {}\n",
            self.day.get(),
            self.spent.get()
        )
        .into_bytes()
    }

    /// The entry in `bytes`, or `None` unless they are exactly what [`LedgerEntry::to_bytes`]
    /// writes for some entry.
    fn parse(bytes: &[u8]) -> Option<LedgerEntry> {
        let text = std::str::from_utf8(bytes).ok()?;
        let body = text.strip_suffix('\n')?;
        let mut lines = body.split('\n');
        if lines.next()? != HEADER {
            return None;
        }
        let day: i64 = canonical(lines.next()?.strip_prefix("day ")?)?;
        let spent: u64 = canonical(lines.next()?.strip_prefix("spent ")?)?;
        if lines.next().is_some() {
            return None;
        }
        Some(LedgerEntry {
            day: DayKey::new(day),
            spent: Microdollars::new(spent),
        })
    }
}

/// `text` as a number, only when it is written the way `to_string` writes it (no sign on a
/// positive number, no leading zeros, no spaces), so each entry has exactly one file form.
fn canonical<T: std::str::FromStr + ToString>(text: &str) -> Option<T> {
    let value: T = text.parse().ok()?;
    (value.to_string() == text).then_some(value)
}

/// Why the ledger could not be read or written.
#[derive(Debug)]
#[non_exhaustive]
pub enum LedgerError {
    /// Reading, writing, flushing or renaming the file failed.
    Io(io::Error),
    /// The file exists but does not hold one complete record. It is not taken to mean that
    /// nothing has been spent.
    Corrupt,
}

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LedgerError::Io(e) => write!(f, "ledger file could not be read or written: {e}"),
            LedgerError::Corrupt => f.write_str("ledger file does not hold one complete record"),
        }
    }
}

impl std::error::Error for LedgerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LedgerError::Io(e) => Some(e),
            LedgerError::Corrupt => None,
        }
    }
}

impl From<io::Error> for LedgerError {
    fn from(e: io::Error) -> LedgerError {
        LedgerError::Io(e)
    }
}

/// The entry in the ledger file at `path`, or `None` if there is no file yet.
///
/// A file that exists but does not hold exactly one complete record is
/// [`LedgerError::Corrupt`]. The caller decides what to do then; this function never turns it
/// into an empty ledger.
pub fn load_ledger(path: &Path) -> Result<Option<LedgerEntry>, LedgerError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let bytes = read_capped(file)?;
    LedgerEntry::parse(&bytes)
        .map(Some)
        .ok_or(LedgerError::Corrupt)
}

/// All of `reader`, or [`LedgerError::Corrupt`] if it holds more than [`MAX_LEDGER_BYTES`].
fn read_capped<R: Read>(reader: R) -> Result<Vec<u8>, LedgerError> {
    let mut bytes = Vec::new();
    // One byte past the limit, to tell a file at the limit from a longer one.
    reader.take(MAX_LEDGER_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_LEDGER_BYTES {
        return Err(LedgerError::Corrupt);
    }
    Ok(bytes)
}

/// Replace the ledger file at `path` with `entry`, atomically.
///
/// The record is written to a new file next to `path`, flushed to disk, and renamed over `path`.
/// A reader, or the next run after a crash, sees either the previous file or the complete new
/// record. On Unix the directory is flushed as well, so the rename itself survives a power loss.
///
/// On an error the previous file is left as it was, except when only the final directory flush
/// failed: the new record is then in place but may not survive a power loss. A temporary file
/// left behind by a crash has a name starting with a dot and the ledger's name, and is never read.
pub fn save_ledger(path: &Path, entry: LedgerEntry) -> Result<(), LedgerError> {
    save_with(path, entry, |file, bytes| file.write_all(bytes))
}

/// [`save_ledger`] with the write step supplied by the caller, so tests can make it fail half-way.
fn save_with<W>(path: &Path, entry: LedgerEntry, write: W) -> Result<(), LedgerError>
where
    W: FnOnce(&mut File, &[u8]) -> io::Result<()>,
{
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "ledger path has no file name")
    })?;
    let dir = parent_dir(path);
    let temp = temp_path(dir, name);

    let written = (|| {
        // create_new refuses an existing file or symbolic link at the temporary path.
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        write(&mut file, &entry.to_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if let Err(e) = written {
        // The temporary file may not exist (create_new failed); either way it is not the ledger.
        let _ = fs::remove_file(&temp);
        return Err(e.into());
    }
    sync_dir(dir)?;
    Ok(())
}

/// The directory `path` is in. A bare file name has an empty parent, which names no directory to
/// open, so it is read as the current directory.
fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// A temporary path in `dir` that no other save in this or another process is using.
fn temp_path(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp = std::ffi::OsString::from(".");
    temp.push(name);
    temp.push(format!(".tmp-{}-{n}", std::process::id()));
    dir.join(temp)
}

/// Flush the directory entry for a rename to disk. Unix only: other systems do not open a
/// directory as a file.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
