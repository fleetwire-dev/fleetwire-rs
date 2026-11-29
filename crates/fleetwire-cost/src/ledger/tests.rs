use super::*;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;

use crate::limit::DailyLimitGuard;

/// A fresh empty directory under the system temporary directory, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> TempDir {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fleetwire-cost-ledger-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn ledger(&self) -> PathBuf {
        self.0.join("ledger.txt")
    }

    /// Every name in the directory, sorted.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn entry(day: i64, spent: u64) -> LedgerEntry {
    LedgerEntry {
        day: DayKey::new(day),
        spent: Microdollars::new(spent),
    }
}

const OLD: LedgerEntry = LedgerEntry {
    day: DayKey::new(7),
    spent: Microdollars::new(4_000),
};

/// Longer on disk than OLD, so a torn write of it over OLD could not look like either.
const NEW: LedgerEntry = LedgerEntry {
    day: DayKey::new(-9_223_372_036_854_775_808),
    spent: Microdollars::new(18_446_744_073_709_551_615),
};

#[test]
fn a_saved_entry_loads_back() {
    let dir = TempDir::new("roundtrip");
    save_ledger(&dir.ledger(), OLD).unwrap();
    assert_eq!(load_ledger(&dir.ledger()).unwrap(), Some(OLD));
    save_ledger(&dir.ledger(), NEW).unwrap();
    assert_eq!(load_ledger(&dir.ledger()).unwrap(), Some(NEW));
    // Only the ledger is left; no temporary file.
    assert_eq!(dir.names(), ["ledger.txt"]);
}

#[test]
fn the_file_is_plain_text() {
    let dir = TempDir::new("text");
    save_ledger(&dir.ledger(), OLD).unwrap();
    assert_eq!(
        fs::read_to_string(dir.ledger()).unwrap(),
        "fleetwire-cost ledger v1\nday 7\nspent 4000\n"
    );
}

#[test]
fn a_missing_file_is_no_ledger_yet() {
    let dir = TempDir::new("missing");
    assert_eq!(load_ledger(&dir.ledger()).unwrap(), None);
}

#[test]
fn a_write_that_fails_half_way_leaves_the_previous_file() {
    let dir = TempDir::new("halfway");
    save_ledger(&dir.ledger(), OLD).unwrap();
    let before = fs::read(dir.ledger()).unwrap();

    let mut wrote = 0;
    let err = save_with(&dir.ledger(), NEW, counter(0), |file, bytes| {
        // Precondition: the record is long enough to split.
        assert!(bytes.len() > 2);
        wrote = bytes.len() / 2;
        file.write_all(&bytes[..wrote])?;
        Err(io::Error::other(
            "made-up failure in the middle of the write",
        ))
    })
    .unwrap_err();
    assert!(matches!(err, LedgerError::Io(_)), "{err:?}");
    // Precondition: the failure came after part of the record was written.
    assert!(wrote > 0);

    assert_eq!(fs::read(dir.ledger()).unwrap(), before);
    assert_eq!(load_ledger(&dir.ledger()).unwrap(), Some(OLD));
    // The half-written temporary file was removed.
    assert_eq!(dir.names(), ["ledger.txt"]);
}

#[test]
fn a_write_that_fails_with_no_previous_file_leaves_no_ledger() {
    let dir = TempDir::new("halfway-fresh");
    let err = save_with(&dir.ledger(), NEW, counter(0), |file, bytes| {
        file.write_all(&bytes[..bytes.len() / 2])?;
        Err(io::Error::other(
            "made-up failure in the middle of the write",
        ))
    })
    .unwrap_err();
    assert!(matches!(err, LedgerError::Io(_)), "{err:?}");
    assert_eq!(load_ledger(&dir.ledger()).unwrap(), None);
    assert!(dir.names().is_empty(), "{:?}", dir.names());
}

#[test]
fn a_temporary_file_left_by_a_crash_is_not_read() {
    let dir = TempDir::new("crash");
    save_ledger(&dir.ledger(), OLD).unwrap();
    // What a crash after a partial write of the temporary file leaves behind.
    let bytes = NEW.to_bytes();
    let leftover = temp_path(&dir.0, std::ffi::OsStr::new("ledger.txt"), 0);
    fs::write(&leftover, &bytes[..bytes.len() / 2]).unwrap();
    assert_eq!(dir.names().len(), 2);

    assert_eq!(load_ledger(&dir.ledger()).unwrap(), Some(OLD));
    // The next save, numbering its temporary file from zero as a new run does, still succeeds,
    // and leaves the leftover alone.
    save_with(&dir.ledger(), NEW, counter(0), |f, b| f.write_all(b)).unwrap();
    assert_eq!(load_ledger(&dir.ledger()).unwrap(), Some(NEW));
    assert_eq!(fs::read(&leftover).unwrap(), &bytes[..bytes.len() / 2]);
}

/// A temporary-name counter that starts at `start`, as `TEMP_COUNTER` does in a new run.
fn counter(start: u64) -> impl FnMut() -> u64 {
    let mut n = start;
    move || {
        let v = n;
        n += 1;
        v
    }
}

/// Leaves files under the first `count` temporary names, as that many earlier crashes would.
fn leave_temps(dir: &TempDir, count: u64) {
    for n in 0..count {
        fs::write(
            temp_path(&dir.0, std::ffi::OsStr::new("ledger.txt"), n),
            b"left by a crash",
        )
        .unwrap();
    }
}

#[test]
fn a_save_skips_one_short_of_the_attempt_limit_of_leftover_names() {
    let dir = TempDir::new("leftover-below");
    leave_temps(&dir, u64::from(TEMP_ATTEMPTS) - 1);
    save_with(&dir.ledger(), OLD, counter(0), |f, b| f.write_all(b)).unwrap();
    assert_eq!(load_ledger(&dir.ledger()).unwrap(), Some(OLD));
    // The leftovers are untouched and the save left nothing else.
    assert_eq!(dir.names().len(), TEMP_ATTEMPTS as usize);
}

#[test]
fn a_save_fails_when_every_name_it_may_try_is_taken() {
    let dir = TempDir::new("leftover-at");
    save_ledger(&dir.ledger(), OLD).unwrap();
    leave_temps(&dir, u64::from(TEMP_ATTEMPTS));
    let err = save_with(&dir.ledger(), NEW, counter(0), |f, b| f.write_all(b)).unwrap_err();
    assert!(
        matches!(&err, LedgerError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists),
        "{err:?}"
    );
    // The previous ledger and the leftovers are as they were.
    assert_eq!(load_ledger(&dir.ledger()).unwrap(), Some(OLD));
    assert_eq!(dir.names().len(), TEMP_ATTEMPTS as usize + 1);
}

#[test]
fn every_cut_short_record_is_refused() {
    for e in [OLD, NEW, entry(0, 0)] {
        let bytes = e.to_bytes();
        assert_eq!(LedgerEntry::parse(&bytes), Some(e));
        for len in 0..bytes.len() {
            assert_eq!(
                LedgerEntry::parse(&bytes[..len]),
                None,
                "a prefix of {len} of {} bytes was accepted",
                bytes.len()
            );
        }
    }
}

#[test]
fn a_cut_short_file_is_corrupt_not_empty() {
    let dir = TempDir::new("short");
    let bytes = OLD.to_bytes();
    fs::write(dir.ledger(), &bytes[..bytes.len() - 1]).unwrap();
    assert!(matches!(
        load_ledger(&dir.ledger()),
        Err(LedgerError::Corrupt)
    ));
    fs::write(dir.ledger(), b"").unwrap();
    assert!(matches!(
        load_ledger(&dir.ledger()),
        Err(LedgerError::Corrupt)
    ));
}

#[test]
fn anything_but_the_exact_record_is_refused() {
    let bad: &[&[u8]] = &[
        b"fleetwire-cost ledger v2\nday 7\nspent 4000\n",
        b"fleetwire-cost ledger v1\nday 7\nspent 4000\n\n",
        b"fleetwire-cost ledger v1\nday 7\nspent 4000\nextra\n",
        b"fleetwire-cost ledger v1\nspent 4000\nday 7\n",
        b"fleetwire-cost ledger v1\nday +7\nspent 4000\n",
        b"fleetwire-cost ledger v1\nday 07\nspent 4000\n",
        b"fleetwire-cost ledger v1\nday 7\nspent -1\n",
        b"fleetwire-cost ledger v1\nday 7 \nspent 4000\n",
        b"fleetwire-cost ledger v1\r\nday 7\r\nspent 4000\r\n",
        b"fleetwire-cost ledger v1\nday 7\nspent 18446744073709551616\n",
        b"fleetwire-cost ledger v1\nday 7\nspent \xff\n",
    ];
    for b in bad {
        assert_eq!(
            LedgerEntry::parse(b),
            None,
            "{:?}",
            String::from_utf8_lossy(b)
        );
    }
}

#[test]
fn the_longest_record_fits_under_the_size_limit() {
    let longest = entry(i64::MIN, u64::MAX).to_bytes();
    assert!((longest.len() as u64) < MAX_LEDGER_BYTES);
}

#[test]
fn a_read_at_the_size_limit_is_kept() {
    let at = vec![b'x'; MAX_LEDGER_BYTES as usize];
    assert_eq!(read_capped(at.as_slice()).unwrap(), at);
}

#[test]
fn a_read_one_byte_over_the_size_limit_is_refused() {
    let over = vec![b'x'; MAX_LEDGER_BYTES as usize + 1];
    assert!(matches!(
        read_capped(over.as_slice()),
        Err(LedgerError::Corrupt)
    ));
}

#[test]
fn a_valid_record_followed_by_padding_past_the_limit_is_refused() {
    let dir = TempDir::new("size");
    let mut record = OLD.to_bytes();
    record.resize(MAX_LEDGER_BYTES as usize + 1, b'\n');
    fs::write(dir.ledger(), &record).unwrap();
    assert!(matches!(
        load_ledger(&dir.ledger()),
        Err(LedgerError::Corrupt)
    ));
}

#[test]
fn a_reader_never_sees_a_torn_write() {
    let dir = TempDir::new("race");
    let path = dir.ledger();
    save_ledger(&path, OLD).unwrap();

    let done = Arc::new(AtomicBool::new(false));
    let writer = {
        let path = path.clone();
        let done = Arc::clone(&done);
        thread::spawn(move || {
            for i in 0..500 {
                save_ledger(&path, if i % 2 == 0 { NEW } else { OLD }).unwrap();
            }
            done.store(true, Ordering::SeqCst);
        })
    };

    let (mut reads, mut saw_old, mut saw_new) = (0u32, false, false);
    while !done.load(Ordering::SeqCst) {
        match load_ledger(&path) {
            Ok(Some(e)) if e == OLD => saw_old = true,
            Ok(Some(e)) if e == NEW => saw_new = true,
            other => panic!("read {other:?} while a save was in progress"),
        }
        reads += 1;
    }
    writer.join().unwrap();
    // Precondition: the reader ran while the writer was replacing the file, and saw both records.
    assert!(reads > 10, "only {reads} reads overlapped the writer");
    assert!(saw_old && saw_new, "old {saw_old}, new {saw_new}");
    assert_eq!(dir.names(), ["ledger.txt"]);
}

#[test]
fn a_path_without_a_file_name_is_refused() {
    let err = save_ledger(Path::new("/"), OLD).unwrap_err();
    assert!(matches!(&err, LedgerError::Io(e) if e.kind() == io::ErrorKind::InvalidInput));
}

#[test]
fn a_bare_file_name_is_in_the_current_directory() {
    assert_eq!(parent_dir(Path::new("ledger.txt")), Path::new("."));
    assert_eq!(parent_dir(Path::new("a/ledger.txt")), Path::new("a"));
    assert_eq!(parent_dir(Path::new("/ledger.txt")), Path::new("/"));
}

#[test]
fn a_guard_resumes_from_a_saved_entry() {
    use fleetwire::api::vehicles::{DataEndpoint, GetVehicleData};

    let dir = TempDir::new("guard");
    let limit = Microdollars::new(4_000);
    let today = DayKey::new(3);
    // A made-up VIN. The request is only built; nothing is sent.
    let req = GetVehicleData::new("00000000000000000", vec![DataEndpoint::ChargeState]).unwrap();

    {
        // The first run, whose guard is gone once it ends.
        let mut first = DailyLimitGuard::new(limit);
        assert_eq!(first.entry(), None);
        first.admit(today, &req).unwrap();
        first.admit(today, &req).unwrap();
        save_ledger(&dir.ledger(), first.entry().unwrap()).unwrap();
    }

    // A new run: the limit was used up by the earlier one, so the next paid call is refused.
    let mut second = DailyLimitGuard::resume(limit, load_ledger(&dir.ledger()).unwrap().unwrap());
    assert_eq!(second.spent(today), limit);
    assert!(second.admit(today, &req).is_err());
    // The next day starts a new total as before.
    assert!(second.admit(DayKey::new(4), &req).is_ok());
    assert_eq!(second.entry(), Some(entry(4, 2_000)));
}

#[test]
fn error_messages_are_lowercase_without_trailing_punctuation() {
    let messages = [
        LedgerError::Io(io::Error::other("made-up")).to_string(),
        LedgerError::Corrupt.to_string(),
    ];
    for m in messages {
        assert!(m.starts_with(|c: char| c.is_ascii_lowercase()), "{m}");
        assert!(!m.ends_with(['.', '!', '?']), "{m}");
    }
}
