use crate::date::civil;
use crate::logger::Record;

/// A layout in Logback's pattern syntax, such as `%d %-5level [%thread] %logger{36} - %msg%n`.
///
/// Its conversion words are `%d`/`%date` (with a format such as `%d{yyyy-MM-dd HH:mm:ss.SSS}` or `%d{ISO8601}`,
/// always in UTC), `%level`/`%le`/`%p`, `%logger`/`%lo`/`%c` (with `{n}` to shorten package names to their first
/// letter until the name fits in `n` characters), `%thread`/`%t`, `%msg`/`%message`/`%m`, `%X{key}`/`%mdc{key}`
/// (`%X` alone prints every field as `key=value`), `%n` and `%%`.
/// A word may take a width as Logback's do: `%-5level` pads on the right to 5 characters, `%5level` on the left,
/// `%.10logger` keeps the last 10 characters, and `%.-10logger` the first 10.
#[derive(Clone, Debug)]
pub struct Pattern {
    parts: Vec<Part>,
}

#[derive(Clone, Debug)]
enum Part {
    Literal(String),
    Field { word: Word, width: Width },
}

#[derive(Clone, Copy, Debug, Default)]
struct Width {
    min: usize,
    max: Option<usize>,
    pad_right: bool,
    keep_start: bool,
}

#[derive(Clone, Debug)]
enum Word {
    Date(Vec<DatePart>),
    Level,
    Logger(Option<usize>),
    Thread,
    Message,
    Field(Option<String>),
}

#[derive(Clone, Debug)]
enum DatePart {
    Literal(String),
    Year(usize),
    Month(usize),
    Day(usize),
    Hour(usize),
    Minute(usize),
    Second(usize),
    Millis(usize),
    Zone,
}

const ISO8601: &str = "yyyy-MM-dd HH:mm:ss,SSS";

impl Pattern {
    /// Reads a pattern, and says what is wrong with one it refuses, such as an unknown word.
    pub fn parse(text: &str) -> Result<Pattern, String> {
        let chars: Vec<char> = text.chars().collect();
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            if c != '%' {
                literal.push(c);
                continue;
            }
            if chars.get(i) == Some(&'%') {
                literal.push('%');
                i += 1;
                continue;
            }
            let (width, after_width) = read_width(&chars, i);
            i = after_width;
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let name: String = chars[start..i].iter().collect();
            let mut option = None;
            if chars.get(i) == Some(&'{') {
                let open = i;
                let mut close = None;
                let mut j = i + 1;
                while j < chars.len() {
                    if chars[j] == '}' {
                        close = Some(j);
                        break;
                    }
                    j += 1;
                }
                match close {
                    Some(close) => {
                        option = Some(chars[open + 1..close].iter().collect::<String>());
                        i = close + 1;
                    }
                    None => return Err(format!("no }} closes the {{ after %{}", name)),
                }
            }
            if name == "n" {
                literal.push('\n');
                continue;
            }
            let word = match name.as_str() {
                "d" | "date" => Word::Date(parse_date(option.as_deref().unwrap_or(ISO8601))?),
                "p" | "le" | "level" => Word::Level,
                "c" | "lo" | "logger" => Word::Logger(match &option {
                    Some(length) => Some(length.trim().parse().map_err(|_| format!("not a length: {:?}", length))?),
                    None => None,
                }),
                "t" | "thread" => Word::Thread,
                "m" | "msg" | "message" => Word::Message,
                "X" | "mdc" => Word::Field(option.filter(|key| !key.is_empty())),
                "" => return Err(format!("no conversion word after % at character {}", start)),
                other => return Err(format!("unknown conversion word: %{}", other)),
            };
            if !literal.is_empty() {
                parts.push(Part::Literal(std::mem::take(&mut literal)));
            }
            parts.push(Part::Field { word, width });
        }
        if !literal.is_empty() {
            parts.push(Part::Literal(literal));
        }
        Ok(Pattern { parts })
    }

    /// `%msg%n`, what Keratine printed before it had a logger.
    pub fn message_only() -> Pattern {
        Pattern { parts: vec![Part::Field { word: Word::Message, width: Width::default() }, Part::Literal(String::from("\n"))] }
    }

    /// `%d %-5level [%thread] %logger - %msg%n`, a file's default.
    pub fn default_file() -> Pattern {
        match Pattern::parse("%d %-5level [%thread] %logger - %msg%n") {
            Ok(pattern) => pattern,
            Err(_) => Pattern::message_only(),
        }
    }

    /// `%level %logger - %msg`, with no newline.
    #[cfg(test)]
    pub(crate) fn short() -> Pattern {
        let field = |word| Part::Field { word, width: Width::default() };
        Pattern {
            parts: vec![
                field(Word::Level),
                Part::Literal(" ".to_string()),
                field(Word::Logger(None)),
                Part::Literal(" - ".to_string()),
                field(Word::Message),
            ],
        }
    }

    /// Appends `record` laid out by the pattern to `out`.
    pub fn format(&self, record: &Record<'_>, out: &mut String) {
        for part in &self.parts {
            match part {
                Part::Literal(text) => out.push_str(text),
                Part::Field { word, width } => {
                    let mut text = String::new();
                    convert(word, record, &mut text);
                    fit(&text, width, out);
                }
            }
        }
    }

    /// `record` laid out by the pattern.
    pub fn to_line(&self, record: &Record<'_>) -> String {
        let mut out = String::new();
        self.format(record, &mut out);
        out
    }
}

/// Reads `-`, a minimum, `.`, `-` and a maximum, any of them absent.
fn read_width(chars: &[char], start: usize) -> (Width, usize) {
    let mut width = Width::default();
    let mut i = start;
    if chars.get(i) == Some(&'-') {
        width.pad_right = true;
        i += 1;
    }
    let (min, after) = read_number(chars, i);
    width.min = min.unwrap_or(0);
    i = after;
    if chars.get(i) == Some(&'.') {
        i += 1;
        if chars.get(i) == Some(&'-') {
            width.keep_start = true;
            i += 1;
        }
        let (max, after) = read_number(chars, i);
        width.max = max;
        i = after;
    }
    (width, i)
}

fn read_number(chars: &[char], start: usize) -> (Option<usize>, usize) {
    let mut i = start;
    let mut value: Option<usize> = None;
    while i < chars.len() {
        let digit = match chars[i].to_digit(10) {
            Some(digit) => digit as usize,
            None => break,
        };
        value = Some(value.unwrap_or(0).saturating_mul(10).saturating_add(digit));
        i += 1;
    }
    (value, i)
}

fn convert(word: &Word, record: &Record<'_>, out: &mut String) {
    match word {
        Word::Date(parts) => format_date(parts, record.time_millis, out),
        Word::Level => out.push_str(record.level.as_str()),
        Word::Logger(length) => {
            let name = if record.logger.is_empty() { "ROOT" } else { record.logger };
            match length {
                Some(length) => out.push_str(&abbreviate(name, *length)),
                None => out.push_str(name),
            }
        }
        Word::Thread => out.push_str(record.thread),
        Word::Message => out.push_str(record.message),
        Word::Field(Some(key)) => out.push_str(record.field(key).unwrap_or("")),
        Word::Field(None) => {
            for (i, (key, value)) in record.fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(key);
                out.push('=');
                out.push_str(value);
            }
        }
    }
}

/// Pads or cuts `text` to `width`, counting characters.
fn fit(text: &str, width: &Width, out: &mut String) {
    let count = text.chars().count();
    if let Some(max) = width.max {
        if count > max {
            if width.keep_start {
                out.extend(text.chars().take(max));
            } else {
                out.extend(text.chars().skip(count - max));
            }
            return;
        }
    }
    let padding = width.min.saturating_sub(count);
    if !width.pad_right {
        out.extend(std::iter::repeat(' ').take(padding));
    }
    out.push_str(text);
    if width.pad_right {
        out.extend(std::iter::repeat(' ').take(padding));
    }
}

/// Shortens a dotted name as Logback's `%logger{n}` does: its last segment stays whole, and the segments before it
/// are cut to their first letter, leftmost first, until the name fits. `0` keeps only the last segment.
fn abbreviate(name: &str, length: usize) -> String {
    let segments: Vec<&str> = name.split('.').collect();
    let last = segments.len() - 1;
    if length == 0 {
        return String::from(segments[last]);
    }
    if name.chars().count() <= length {
        return String::from(name);
    }
    let mut shown: Vec<String> = segments.iter().map(|segment| String::from(*segment)).collect();
    let mut total = name.chars().count();
    for i in 0..last {
        if total <= length {
            break;
        }
        let first: String = segments[i].chars().take(1).collect();
        total -= segments[i].chars().count() - first.chars().count();
        shown[i] = first;
    }
    shown.join(".")
}

fn parse_date(format: &str) -> Result<Vec<DatePart>, String> {
    let format = if format.trim() == "ISO8601" { ISO8601 } else { format };
    let chars: Vec<char> = format.chars().collect();
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '\'' {
                literal.push(chars[j]);
                j += 1;
            }
            if j == chars.len() {
                return Err(format!("no ' closes the quote in the date format {:?}", format));
            }
            i = j + 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            literal.push(c);
            i += 1;
            continue;
        }
        let mut run = 1;
        while i + run < chars.len() && chars[i + run] == c {
            run += 1;
        }
        let part = match c {
            'y' => DatePart::Year(run),
            'M' => DatePart::Month(run),
            'd' => DatePart::Day(run),
            'H' => DatePart::Hour(run),
            'm' => DatePart::Minute(run),
            's' => DatePart::Second(run),
            'S' => DatePart::Millis(run),
            'X' | 'Z' => DatePart::Zone,
            other => return Err(format!("the date format {:?} has a letter it doesn't know: {}", format, other)),
        };
        if !literal.is_empty() {
            parts.push(DatePart::Literal(std::mem::take(&mut literal)));
        }
        parts.push(part);
        i += run;
    }
    if !literal.is_empty() {
        parts.push(DatePart::Literal(literal));
    }
    Ok(parts)
}

fn format_date(parts: &[DatePart], millis: u64, out: &mut String) {
    let time = civil(millis);
    for part in parts {
        match part {
            DatePart::Literal(text) => out.push_str(text),
            DatePart::Year(2) => push_padded(out, time.date().year() as u64 % 100, 2),
            DatePart::Year(digits) => push_padded(out, time.date().year() as u64, *digits),
            DatePart::Month(digits) => push_padded(out, time.date().month() as u64, *digits),
            DatePart::Day(digits) => push_padded(out, time.date().day() as u64, *digits),
            DatePart::Hour(digits) => push_padded(out, time.hour() as u64, *digits),
            DatePart::Minute(digits) => push_padded(out, time.minute() as u64, *digits),
            DatePart::Second(digits) => push_padded(out, time.second() as u64, *digits),
            DatePart::Millis(digits) => push_padded(out, (time.nanosecond() / 1_000_000) as u64, *digits),
            DatePart::Zone => out.push('Z'),
        }
    }
}

fn push_padded(out: &mut String, value: u64, digits: usize) {
    let text = value.to_string();
    for _ in text.len()..digits {
        out.push('0');
    }
    out.push_str(&text);
}
