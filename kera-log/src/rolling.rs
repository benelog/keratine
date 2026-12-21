use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::linux;
use std::sync::Mutex;

use crate::appender::Appender;
use crate::clock::millis_of;
use crate::date::{day_of, iso_day};
use crate::logger::{report, Record};
use crate::pattern::Pattern;

/// Writes records to a file and rolls it, as Logback's `SizeAndTimeBasedRollingPolicy` does: at a size, at the change
/// of day (UTC), or both.
///
/// The active file keeps its path, such as `logs/todo.log`, and a rolled one is renamed to `logs/todo.2026-12-20.0.log`:
/// the day its records began and an index that counts up within that day. With `keep` or `keep_days`, the oldest
/// archives are deleted after each roll and when the file is first opened, those of an earlier run included. One that
/// can't be deleted is left, and said once on standard error, while the records and the other deletions go on.
///
/// Days come from the records' own times, so a test clock rolls the file. A file left by an earlier run counts as
/// begun on the day it was last changed. A record of a day before the file's, as threads that log around midnight can
/// bring, goes into the file as it is. The file's directory is made if it is missing.
///
/// A record that would take the file past the process's file size limit (`ulimit -f`) is dropped, and the append fails,
/// since Linux ends a process that writes at that limit with `SIGXFSZ`, which Rattle's std can't ignore.
pub struct RollingFile {
    path: String,
    directory: String,
    stem: String,
    extension: String,
    max_size: Option<u64>,
    daily: bool,
    keep: Option<usize>,
    keep_days: Option<u64>,
    pattern: Pattern,
    /// A file size limit that tests set in place of the process's, which the library can read but not set.
    fixed_limit: Option<u64>,
    state: Mutex<State>,
}

struct State {
    file: Option<File>,
    size: u64,
    day: u64,
    /// The file size limit (`RLIMIT_FSIZE`) read when the file was opened, or `None` for no limit.
    limit: Option<u64>,
    /// Whether the last pass over the old archives failed, so that a failure is said once and not at every roll.
    deletion_failing: bool,
    /// How many times such a failure was said, since the appender was made.
    deletion_reports: u64,
}

/// An archive's name, read back: its day as `2026-12-20` and its index.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Archive {
    name: String,
    day: String,
    index: u64,
}

impl RollingFile {
    /// A file at `path` that never rolls until `max_size` or `daily` says when, laid out as
    /// `%d %-5level [%thread] %logger - %msg%n`.
    pub fn new(path: &str) -> RollingFile {
        let (directory, file_name) = match path.rfind('/') {
            Some(slash) => (String::from(&path[..slash]), &path[slash + 1..]),
            None => (String::new(), path),
        };
        let (stem, extension) = match file_name.rfind('.') {
            Some(dot) if dot > 0 => (String::from(&file_name[..dot]), String::from(&file_name[dot..])),
            _ => (String::from(file_name), String::new()),
        };
        RollingFile {
            path: String::from(path),
            directory,
            stem,
            extension,
            max_size: None,
            daily: false,
            keep: None,
            keep_days: None,
            pattern: Pattern::default_file(),
            fixed_limit: None,
            state: Mutex::new(State { file: None, size: 0, day: 0, limit: None, deletion_failing: false, deletion_reports: 0 }),
        }
    }

    /// Rolls before a record that would take the file past `bytes`. A record longer than that still goes in, alone.
    pub fn max_size(mut self, bytes: u64) -> RollingFile {
        self.max_size = Some(bytes);
        self
    }

    /// Rolls at the first record of a later day than the file's, in UTC.
    pub fn daily(mut self) -> RollingFile {
        self.daily = true;
        self
    }

    /// Keeps at most `archives` rolled files, deleting the oldest.
    pub fn keep(mut self, archives: usize) -> RollingFile {
        self.keep = Some(archives);
        self
    }

    /// Deletes rolled files whose day is `days` or more days before the current record's.
    pub fn keep_days(mut self, days: u64) -> RollingFile {
        self.keep_days = Some(days);
        self
    }

    pub fn pattern(mut self, pattern: Pattern) -> RollingFile {
        self.pattern = pattern;
        self
    }

    /// Takes `bytes` as the file size limit in place of the process's.
    #[cfg(test)]
    pub(crate) fn size_limit(mut self, bytes: u64) -> RollingFile {
        self.fixed_limit = Some(bytes);
        self
    }

    /// How many times a failure to delete old archives was said on standard error.
    #[cfg(test)]
    pub(crate) fn deletion_reports(&self) -> u64 {
        self.state.lock().unwrap().deletion_reports
    }

    /// The names of the rolled files in the directory, oldest first.
    pub fn archives(&self) -> Result<Vec<String>, String> {
        Ok(self.list_archives()?.into_iter().map(|archive| archive.name).collect())
    }

    fn directory_or_here(&self) -> &str {
        if self.directory.is_empty() {
            "."
        } else {
            &self.directory
        }
    }

    fn list_archives(&self) -> Result<Vec<Archive>, String> {
        let entries = fs::read_dir(self.directory_or_here()).map_err(|error| format!("cannot list {}: {}", self.directory_or_here(), error))?;
        let mut archives = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            let name = match entry.file_name().into_string() {
                Ok(name) => name,
                Err(_) => continue,
            };
            if let Some(archive) = self.read_archive_name(&name) {
                archives.push(archive);
            }
        }
        archives.sort_by(|a, b| (a.day.as_str(), a.index).cmp(&(b.day.as_str(), b.index)));
        Ok(archives)
    }

    /// `todo.2026-12-20.3.log` as day `2026-12-20` and index 3, if the name is one of this file's archives.
    fn read_archive_name(&self, name: &str) -> Option<Archive> {
        let middle = name.strip_prefix(self.stem.as_str())?.strip_prefix('.')?.strip_suffix(self.extension.as_str())?;
        let (day, index) = middle.split_once('.')?;
        let is_day = day.len() == 10
            && day.char_indices().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
        if !is_day || index.is_empty() || !index.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(Archive { name: String::from(name), day: String::from(day), index: index.parse().ok()? })
    }

    fn archive_path(&self, name: &str) -> String {
        if self.directory.is_empty() {
            String::from(name)
        } else {
            format!("{}/{}", self.directory, name)
        }
    }

    /// Opens the active file for appending, and reads how long it is and the day it began.
    fn open(&self, state: &mut State, today: u64) -> Result<(), String> {
        if !self.directory.is_empty() {
            fs::create_dir_all(&self.directory).map_err(|error| format!("cannot make {}: {}", self.directory, error))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|error| format!("cannot open {}: {}", self.path, error))?;
        let metadata = file.metadata().map_err(|error| format!("cannot read {}: {}", self.path, error))?;
        state.size = metadata.len();
        state.day = today;
        if state.size > 0 {
            if let Ok(modified) = metadata.modified() {
                if let Ok(elapsed) = modified.duration_since(std::time::UNIX_EPOCH) {
                    state.day = day_of(millis_of(elapsed.as_secs(), elapsed.subsec_nanos()));
                }
            }
        }
        state.limit = match self.fixed_limit {
            Some(limit) => Some(limit),
            None => file_size_limit(),
        };
        state.file = Some(file);
        Ok(())
    }

    /// Renames the active file to the next archive of its day and opens a new one, whose day is never before the old
    /// one's, so that a late record that rolls the file at its size doesn't make the next one roll it again.
    fn roll(&self, state: &mut State, today: u64) -> Result<(), String> {
        state.file = None;
        let today = today.max(state.day);
        let day = iso_day(state.day);
        let mut next = 0;
        for archive in self.list_archives()? {
            if archive.day == day && archive.index >= next {
                next = archive.index + 1;
            }
        }
        let name = format!("{}.{}.{}{}", self.stem, day, next, self.extension);
        fs::rename(&self.path, &self.archive_path(&name)).map_err(|error| format!("cannot roll {} to {}: {}", self.path, name, error))?;
        self.open(state, today)?;
        state.day = today;
        self.delete_old(state, today);
        Ok(())
    }

    /// Deletes the archives that `keep` and `keep_days` leave out. A failure is no failure of the append, which would
    /// drop the record though the file can be written, so it is said here, once until a pass has none (#105).
    fn delete_old(&self, state: &mut State, today: u64) {
        match self.try_delete_old(today) {
            Ok(()) => state.deletion_failing = false,
            Err(message) => {
                if !state.deletion_failing {
                    state.deletion_failing = true;
                    state.deletion_reports = state.deletion_reports.saturating_add(1);
                    report(&format!(
                        "the {} appender failed to delete old archives, and goes on writing records: {}",
                        self.path, message
                    ));
                }
            }
        }
    }

    /// Tries each archive that is to go, and returns the first failure after the rest were tried.
    fn try_delete_old(&self, today: u64) -> Result<(), String> {
        if self.keep.is_none() && self.keep_days.is_none() {
            return Ok(());
        }
        let archives = self.list_archives()?;
        let mut doomed = vec![false; archives.len()];
        if let Some(keep) = self.keep {
            let excess = archives.len().saturating_sub(keep);
            for slot in doomed.iter_mut().take(excess) {
                *slot = true;
            }
        }
        if let Some(days) = self.keep_days {
            let oldest_kept = iso_day(today.saturating_sub(days.saturating_sub(1)));
            for (i, archive) in archives.iter().enumerate() {
                if archive.day < oldest_kept {
                    doomed[i] = true;
                }
            }
        }
        let mut first_failure = None;
        for (archive, doomed) in archives.iter().zip(doomed) {
            if doomed {
                if let Err(message) = delete_archive(&self.archive_path(&archive.name)) {
                    if first_failure.is_none() {
                        first_failure = Some(message);
                    }
                }
            }
        }
        match first_failure {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }

    /// Writes lines, each with the day of its record, rolling between them where `max_size` or `daily` says. What
    /// lies between two rolls goes in one write.
    fn write(&self, state: &mut State, lines: &[(String, u64)]) -> Result<(), String> {
        let mut pending: Vec<u8> = Vec::new();
        for (line, today) in lines {
            let today = *today;
            if state.file.is_none() {
                self.open(state, today)?;
                self.delete_old(state, today);
            }
            // Threads that log around midnight can bring a record of the day before after one of the new day, and rolling
            // back for it would roll twice and delete two archives more than `keep` means to (#104).
            let new_day = self.daily && today > state.day;
            let too_big = match self.max_size {
                Some(max) => state.size > 0 && state.size.saturating_add(line.len() as u64) > max,
                None => false,
            };
            if new_day || too_big {
                self.write_out(state, &mut pending)?;
                self.roll(state, today)?;
            }
            if let Some(limit) = state.limit {
                if state.size.saturating_add(line.len() as u64) > limit {
                    // What fits goes in, and this record and those after it in the batch are dropped.
                    self.write_out(state, &mut pending)?;
                    return Err(format!("cannot write {}: it would pass the file size limit of {} bytes", self.path, limit));
                }
            }
            pending.extend_from_slice(line.as_bytes());
            // Counted before it is written; after a failure the file is opened again and its length read anew.
            state.size = state.size.saturating_add(line.len() as u64);
        }
        self.write_out(state, &mut pending)
    }

    /// Writes what is pending to the active file and empties it.
    fn write_out(&self, state: &mut State, pending: &mut Vec<u8>) -> Result<(), String> {
        if pending.is_empty() {
            return Ok(());
        }
        let file = match state.file.as_mut() {
            Some(file) => file,
            None => return Err(format!("{} is not open", self.path)),
        };
        if let Some(limit) = state.limit {
            // The count of what this appender wrote misses what another process appends, so the file's own length
            // decides: a write that starts below the limit is cut at it, and write_all's next write would start at it.
            let size = file.metadata().map_err(|error| format!("cannot read {}: {}", self.path, error))?.len();
            if size.saturating_add(pending.len() as u64) > limit {
                pending.clear();
                return Err(format!("cannot write {}: it would pass the file size limit of {} bytes", self.path, limit));
            }
        }
        file.write_all(pending).map_err(|error| format!("cannot write {}: {}", self.path, error))?;
        pending.clear();
        Ok(())
    }

    /// Writes the lines under the lock, and closes the file after a failure so that it is opened again at the next
    /// record, and a directory made again or a disk with room works again.
    fn write_locked(&self, lines: &[(String, u64)]) -> Result<(), String> {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => return Err(String::from("its lock is poisoned")),
        };
        let written = self.write(&mut state, lines);
        if written.is_err() {
            state.file = None;
        }
        written
    }
}

/// Deletes an archive; one that is gone already, as another process may have deleted it, is no failure.
pub(crate) fn delete_archive(path: &str) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot delete {}: {}", path, error)),
    }
}

/// The process's file size limit (`ulimit -f`, `RLIMIT_FSIZE`), or `None` if there is none or Linux doesn't say.
///
/// Linux sends `SIGXFSZ` to a process that writes a regular file at or past it, and the signal's default action ends the
/// process; ignored, the write would fail with `EFBIG`, but Rattle's std has no `rt_sigaction` to ignore it with, so
/// the appender keeps below the limit instead (#77).
fn file_size_limit() -> Option<u64> {
    const RLIMIT_FSIZE: u32 = 1;
    let mut limits = [0u8; 16];
    if linux::prlimit64(0, RLIMIT_FSIZE, 0, &mut limits) != 0 {
        return None;
    }
    let mut soft = [0u8; 8];
    soft.copy_from_slice(&limits[..8]);
    match u64::from_le_bytes(soft) {
        u64::MAX => None,
        soft => Some(soft),
    }
}

impl Appender for RollingFile {
    fn name(&self) -> String {
        self.path.clone()
    }

    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        let line = self.pattern.to_line(record);
        self.write_locked(&[(line, day_of(record.time_millis))])
    }

    /// The records' lines in one write, or one between each roll, under one taking of the lock.
    fn append_all(&self, records: &[Record<'_>]) -> Result<(), String> {
        let mut lines = Vec::with_capacity(records.len());
        for record in records {
            lines.push((self.pattern.to_line(record), day_of(record.time_millis)));
        }
        self.write_locked(&lines)
    }
}
