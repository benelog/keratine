//! The certificates that a program checks servers against, kept once they have been read, for as long as their file stays as
//! it was.

use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};

use crate::{AnchorsError, TrustAnchors, SYSTEM_BUNDLE};

/// The PEM file of the certificates that a server's chain has to lead to: one that the application names, or the system's
/// bundle.
///
/// ```ignore
/// let ca = CaFile::named("/etc/app/ca.pem");
/// let config = TlsConfig::new("db.example.com", ca.anchors()?);   // for one connection
/// ```
///
/// **The file is read by the first call of `anchors`, and again by the first one after it has changed.** Each call asks the
/// file system whether it is the file that was read, so with a call for each new connection, a CA that is added to the file is
/// trusted by the next connection, and one that is taken out of it is trusted by none. A connection that is open stays so.
///
/// Clones share what was read, so one value serves a whole program.
#[derive(Clone)]
pub struct CaFile {
    /// `None` for the system's bundle.
    path: Option<String>,
    kept: Arc<Mutex<Kept>>,
}

#[derive(Default)]
struct Kept {
    last: Option<(Stamp, Arc<TrustAnchors>)>,
    reads: u64,
}

/// What tells a file from the one that takes its place, and from itself once it has been written to.
///
/// The time of the last change to the inode is what a program can't set, so it tells a copy that kept its original's times
/// (`cp -p`) too. The rest is for a clock that was set back, and for two changes within one tick of it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(file: &Metadata) -> Stamp {
        Stamp {
            device: file.dev(),
            inode: file.ino(),
            size: file.len(),
            modified: (file.mtime(), file.mtime_nsec()),
            changed: (file.ctime(), file.ctime_nsec()),
        }
    }
}

impl CaFile {
    /// The file at `path`, which is not looked at before the first call of `anchors`.
    pub fn named(path: &str) -> CaFile {
        CaFile { path: Some(String::from(path)), kept: Arc::new(Mutex::new(Kept::default())) }
    }

    /// The system's bundle, `SYSTEM_BUNDLE`.
    pub fn system() -> CaFile {
        CaFile { path: None, kept: Arc::new(Mutex::new(Kept::default())) }
    }

    /// The file that the application named; `None` for the system's bundle.
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// The certificates in the file as it is now, for one connection's `TlsConfig`.
    ///
    /// A file that is missing, isn't PEM or has no certificate is an error that names it, even if an earlier one was read, and
    /// the next call looks again. Several callers at once read it once, and wait for the one that does.
    pub fn anchors(&self) -> Result<Arc<TrustAnchors>, AnchorsError> {
        let path = self.path.as_deref().unwrap_or(SYSTEM_BUNDLE);
        let mut kept = self.kept.lock().unwrap();
        if let Some((stamp, anchors)) = &kept.last {
            if matches!(fs::metadata(path), Ok(now) if Stamp::of(&now) == *stamp) {
                return Ok(anchors.clone());
            }
        }
        kept.reads += 1;
        let (stamp, text) = read(path).map_err(|error| AnchorsError::Io(format!("cannot read {}: {}", path, error)))?;
        let anchors = match TrustAnchors::from_pem(&text) {
            Ok(anchors) if anchors.is_empty() => return Err(AnchorsError::Empty(String::from(path))),
            Ok(anchors) => anchors,
            Err(AnchorsError::Pem(reason)) => return Err(AnchorsError::Pem(format!("{}: {}", path, reason))),
            Err(error) => return Err(error),
        };
        let anchors = Arc::new(anchors);
        kept.last = Some((stamp, anchors.clone()));
        Ok(anchors)
    }

    /// How many times the file has been read, by this and its clones, for a test.
    pub fn reads(&self) -> u64 {
        self.kept.lock().unwrap().reads
    }
}

/// The file's text, with the stamp that it had before the first byte was read: of the file that was opened, whatever `path`
/// names by now, and too old for one that is written to meanwhile, which the next call then reads again.
fn read(path: &str) -> io::Result<(Stamp, String)> {
    let mut file = File::open(path)?;
    let stamp = Stamp::of(&file.metadata()?);
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok((stamp, text))
}
