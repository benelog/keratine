use std::fmt;

/// How severe a record is, from `Trace` to `Error`. `Off` is only a threshold: a logger set to it takes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Off,
}

impl Level {
    fn rank(self) -> u8 {
        match self {
            Level::Trace => 0,
            Level::Debug => 1,
            Level::Info => 2,
            Level::Warn => 3,
            Level::Error => 4,
            Level::Off => 5,
        }
    }

    /// Whether a logger whose threshold is `self` takes a record at `level`.
    pub fn takes(self, level: Level) -> bool {
        level != Level::Off && level.rank() >= self.rank()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Trace => "TRACE",
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
            Level::Off => "OFF",
        }
    }

    /// Reads a level's name in any case, with `WARNING` for `WARN`.
    pub fn parse(text: &str) -> Option<Level> {
        match text.trim().to_ascii_uppercase().as_str() {
            "TRACE" => Some(Level::Trace),
            "DEBUG" => Some(Level::Debug),
            "INFO" => Some(Level::Info),
            "WARN" | "WARNING" => Some(Level::Warn),
            "ERROR" => Some(Level::Error),
            "OFF" => Some(Level::Off),
            _ => None,
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A level for each logger name, and one for the root. A logger takes the level of the longest name that is its own
/// or one of its ancestors' (`todo` is an ancestor of `todo.repository`, not of `todos`), as Logback's
/// `<logger name=...>` does.
#[derive(Clone, Debug)]
pub struct Levels {
    root: Level,
    named: Vec<(String, Level)>,
}

impl Levels {
    pub fn new(root: Level) -> Levels {
        Levels { root, named: Vec::new() }
    }

    /// Reads a spec such as `info,todo.repository=debug,keratine=warn`: a level alone is the root's, and `name=level`
    /// sets one name's. Later items win.
    pub fn parse(spec: &str) -> Result<Levels, String> {
        let mut levels = Levels::new(Level::Info);
        levels.apply(spec)?;
        Ok(levels)
    }

    /// Applies a spec over these levels.
    pub fn apply(&mut self, spec: &str) -> Result<(), String> {
        for item in spec.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            match item.split_once('=') {
                Some((name, level)) => {
                    let name = name.trim();
                    if name.is_empty() {
                        return Err(format!("no logger name before = in {:?}", item));
                    }
                    let level = Level::parse(level).ok_or_else(|| format!("not a level: {:?}", level.trim()))?;
                    self.set(name, level);
                }
                None => self.root = Level::parse(item).ok_or_else(|| format!("not a level: {:?}", item))?,
            }
        }
        Ok(())
    }

    pub fn set_root(&mut self, level: Level) {
        self.root = level;
    }

    /// Sets the level of `name` and of its descendants that have none of their own.
    pub fn set(&mut self, name: &str, level: Level) {
        for entry in self.named.iter_mut() {
            if entry.0 == name {
                entry.1 = level;
                return;
            }
        }
        self.named.push((String::from(name), level));
    }

    pub fn root(&self) -> Level {
        self.root
    }

    /// The level of the logger called `name`; the root is called `""`.
    pub fn of(&self, name: &str) -> Level {
        let mut best: Option<(usize, Level)> = None;
        for (prefix, level) in &self.named {
            if is_ancestor_or_self(prefix, name) {
                let longer = match best {
                    Some((length, _)) => prefix.len() > length,
                    None => true,
                };
                if longer {
                    best = Some((prefix.len(), *level));
                }
            }
        }
        match best {
            Some((_, level)) => level,
            None => self.root,
        }
    }
}

fn is_ancestor_or_self(prefix: &str, name: &str) -> bool {
    match name.strip_prefix(prefix) {
        Some(rest) => rest.is_empty() || rest.starts_with('.'),
        None => false,
    }
}
