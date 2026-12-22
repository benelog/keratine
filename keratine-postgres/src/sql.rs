//! What the driver reads and writes of SQL itself: `?` placeholders turned into PostgreSQL's `$1`, the counts in
//! command tags, the identifier that `RETURNING` names, and values in PostgreSQL's text format.

use keratine_db::Value;

fn is_identifier_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

/// The end of a dollar quote's opening tag that starts at `at`, as `$$` or `$tag$`; `None` if `$` starts none, as in
/// `$1`.
fn dollar_tag_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    if let Some(&first) = bytes.get(i) {
        if first.is_ascii_digit() {
            return None;
        }
    }
    while let Some(&c) = bytes.get(i) {
        if c == b'$' {
            return Some(i + 1);
        }
        if !is_identifier_char(c) {
            return None;
        }
        i += 1;
    }
    None
}

/// Where the text that starts at `from` stops being in a string, identifier or comment that opens there, given the
/// byte that opens it; `None` if nothing opens there.
fn skip_quoted(bytes: &[u8], from: usize) -> Option<usize> {
    let c = bytes[from];
    let next = bytes.get(from + 1).copied();
    match c {
        b'\'' | b'"' => {
            // E'…' takes backslash escapes; '…' and "…" double their quote.
            let escapes = c == b'\''
                && from > 0
                && (bytes[from - 1] == b'e' || bytes[from - 1] == b'E')
                && (from < 2 || !is_identifier_char(bytes[from - 2]));
            let mut i = from + 1;
            while i < bytes.len() {
                if escapes && bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == c {
                    if bytes.get(i + 1) == Some(&c) {
                        i += 2;
                        continue;
                    }
                    return Some(i + 1);
                }
                i += 1;
            }
            Some(bytes.len())
        }
        // A carriage return ends one too, as in PostgreSQL's own lexer.
        b'-' if next == Some(b'-') => match bytes[from..].iter().position(|&b| b == b'\n' || b == b'\r') {
            Some(end) => Some(from + end + 1),
            None => Some(bytes.len()),
        },
        b'/' if next == Some(b'*') => {
            let mut depth = 1;
            let mut i = from + 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            Some(i)
        }
        b'$' => {
            // A dollar quote, unless the `$` ends an identifier, as in `a$b`.
            if from > 0 && is_identifier_char(bytes[from - 1]) {
                return None;
            }
            let open = dollar_tag_end(bytes, from)?;
            let tag = &bytes[from..open];
            let mut i = open;
            while i + tag.len() <= bytes.len() {
                if &bytes[i..i + tag.len()] == tag {
                    return Some(i + tag.len());
                }
                i += 1;
            }
            Some(bytes.len())
        }
        _ => None,
    }
}

/// `sql` with each `?` outside strings, quoted identifiers, comments and dollar quotes numbered as `$1`, `$2`, …, and
/// how many there were. `??` stands for one `?` that stays, for PostgreSQL's operators that are spelled with one.
pub(crate) fn number_placeholders(sql: &str) -> (String, usize) {
    let bytes = sql.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() + 8);
    let mut count = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = skip_quoted(bytes, i) {
            out.extend_from_slice(&bytes[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'?' {
            if bytes.get(i + 1) == Some(&b'?') {
                out.push(b'?');
                i += 2;
                continue;
            }
            count += 1;
            out.push(b'$');
            out.extend_from_slice(count.to_string().as_bytes());
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    // Only ASCII went in or out at a boundary of the input's characters, so the bytes are still UTF-8.
    match String::from_utf8(out) {
        Ok(text) => (text, count),
        Err(_) => (String::from(sql), 0),
    }
}

/// Whether `sql` is a COPY, whose first word says so, after any spaces, comments and empty statements.
pub(crate) fn is_copy(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = skip_quoted(bytes, i) {
            i = end;
        } else if bytes[i].is_ascii_whitespace() || bytes[i] == 0x0b || bytes[i] == b';' {
            // PostgreSQL's lexer takes a vertical tab for a space, which `is_ascii_whitespace` doesn't.
            i += 1;
        } else {
            let word = bytes[i..].iter().take_while(|&&c| is_identifier_char(c) || c == b'$').count();
            return bytes[i..i + word].eq_ignore_ascii_case(b"COPY");
        }
    }
    false
}

/// The rows that a command tag counts, such as `INSERT 0 3` or `UPDATE 2`; 0 for a command that counts none.
pub(crate) fn rows_of_tag(tag: &[u8]) -> u64 {
    let tag = String::from_utf8_lossy(tag);
    let mut words = tag.split(' ');
    let command = words.next().unwrap_or("");
    let counts = matches!(command, "INSERT" | "UPDATE" | "DELETE" | "SELECT" | "MERGE" | "COPY" | "FETCH" | "MOVE");
    match (counts, tag.rsplit(' ').next()) {
        (true, Some(last)) => last.parse().unwrap_or(0),
        _ => 0,
    }
}

/// `name` as it goes after `RETURNING`: as it is if it is a plain identifier, so that PostgreSQL folds its case as it
/// folds the table's, and in double quotes otherwise.
pub(crate) fn returning_column(name: &str) -> String {
    let bytes = name.as_bytes();
    let plain = !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_');
    if plain { String::from(name) } else { format!("\"{}\"", name.replace('"', "\"\"")) }
}

/// The column `key` as an INSERT returns it, if it is an integer.
///
/// Of all types, only the integers have an `&` with a `bigint`, a domain over one included, so for any other the server
/// finds no operator (42883) as it reads the statement, and runs nothing (#128). `& -1` leaves every value as it is.
pub(crate) fn integer_column(key: &str) -> String {
    format!("{} & -1::bigint", returning_column(key))
}

/// An INSERT with `what` as the last of what it returns: with `RETURNING what` after its last word, string or
/// sign, or `, what` there if it has a `RETURNING` of its own, which is its last clause. The `;`, spaces and comments
/// that may end it stay as they are.
///
/// A `RETURNING` in parentheses is another statement's, as in `WITH x AS (INSERT … RETURNING id) INSERT …`, or a
/// function's, as in `JSON_VALUE(… RETURNING int)`. PostgreSQL reserves the word, so elsewhere it is a name only where
/// any word is one, after a `.` or an `AS`.
pub(crate) fn with_returning(sql: &str, what: &str) -> String {
    let bytes = sql.as_bytes();
    let mut end = 0;
    let mut depth = 0isize;
    let mut returns = false;
    // Whether the next token is a name whatever it says, and whether the last one was a number, whose `.` is its own.
    let mut names = false;
    let mut number = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let quoted = skip_quoted(bytes, i);
        if quoted.is_some() && (c == b'-' || c == b'/') {
            i = quoted.unwrap_or(bytes.len());
            continue;
        }
        if quoted.is_none() && (c.is_ascii_whitespace() || c == 0x0b || c == b';') {
            i += 1;
            continue;
        }
        let start = i;
        let is_word = quoted.is_none() && is_identifier_char(c);
        i = match quoted {
            Some(next) => next,
            None if is_word => start + bytes[start..].iter().take_while(|&&c| is_identifier_char(c) || c == b'$').count(),
            None => start + 1,
        };
        let word: &[u8] = if is_word { &bytes[start..i] } else { b"" };
        let is_name = names;
        names = (!is_name && word.eq_ignore_ascii_case(b"AS")) || (quoted.is_none() && c == b'.' && !number);
        // The digits of `$1` are a parameter's, and a `.` after them is before a field's name.
        number = is_word && c.is_ascii_digit() && (start == 0 || bytes[start - 1] != b'$');
        match c {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => returns = returns || (depth == 0 && !is_name && word.eq_ignore_ascii_case(b"RETURNING")),
        }
        end = i;
    }
    // `end` is after an ASCII byte or the last byte of a character, so it is a boundary.
    let (statement, rest) = sql.split_at_checked(end).unwrap_or((sql, ""));
    let clause = if returns { "," } else { " RETURNING" };
    format!("{}{} {}{}", statement, clause, what, rest)
}

pub(crate) const BOOL: u32 = 16;
pub(crate) const BYTEA: u32 = 17;
pub(crate) const INT8: u32 = 20;
pub(crate) const INT2: u32 = 21;
pub(crate) const INT4: u32 = 23;
pub(crate) const OID: u32 = 26;
pub(crate) const FLOAT4: u32 = 700;
pub(crate) const FLOAT8: u32 = 701;

fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// A bytea in its hex text form, `\x0aff…`.
fn bytea(text: &[u8]) -> Option<Vec<u8>> {
    let hex = text.strip_prefix(b"\\x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.chunks(2) {
        out.push(hex_digit(pair[0])? * 16 + hex_digit(pair[1])?);
    }
    Some(out)
}

fn text_of(bytes: &[u8]) -> Value {
    match String::from_utf8(bytes.to_vec()) {
        Ok(text) => Value::Text(text),
        Err(error) => Value::Blob(error.into_bytes()),
    }
}

/// A column's value from its text form and its type: integers to `Int`, floats to `Float`, a boolean to `Int` 1 or 0
/// as SQLite and MySQL keep one, bytea to `Blob`, and every other type, NUMERIC and dates included, to `Text`.
pub(crate) fn value_of(bytes: &[u8], type_oid: u32) -> Value {
    match type_oid {
        BOOL => match bytes {
            b"t" => Value::Int(1),
            b"f" => Value::Int(0),
            _ => text_of(bytes),
        },
        INT2 | INT4 | INT8 | OID => match std::str::from_utf8(bytes).ok().and_then(|text| text.parse::<i64>().ok()) {
            Some(number) => Value::Int(number),
            None => text_of(bytes),
        },
        FLOAT4 | FLOAT8 => match bytes {
            b"NaN" => Value::Float(f64::NAN),
            b"Infinity" => Value::Float(f64::INFINITY),
            b"-Infinity" => Value::Float(f64::NEG_INFINITY),
            _ => match std::str::from_utf8(bytes).ok().and_then(|text| text.parse::<f64>().ok()) {
                Some(number) => Value::Float(number),
                None => text_of(bytes),
            },
        },
        BYTEA => match bytea(bytes) {
            Some(data) => Value::Blob(data),
            None => Value::Blob(bytes.to_vec()),
        },
        _ => text_of(bytes),
    }
}

/// An INSERT of one parenthesized row after VALUES, split around that row, for `rewrite_batched_inserts`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RowInsert<'a> {
    /// Up to the row: `INSERT INTO t (a, b) VALUES `.
    pub(crate) head: &'a str,
    /// The row: `(?, ?)`.
    pub(crate) row: &'a str,
    /// After the row: nothing, or `ON CONFLICT … DO …`, without a `?`.
    pub(crate) tail: &'a str,
    /// The `?` in the row, which are all the statement has.
    pub(crate) params: usize,
}

/// The tokens of `sql` outside strings, quoted identifiers, comments and dollar quotes, as (start, end): each word,
/// and each other byte that isn't a space.
fn tokens(sql: &str) -> Vec<(usize, usize)> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = skip_quoted(bytes, i) {
            i = end;
            continue;
        }
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if is_identifier_char(bytes[i]) {
            let start = i;
            while i < bytes.len() && (is_identifier_char(bytes[i]) || bytes[i] == b'$') {
                i += 1;
            }
            tokens.push((start, i));
            continue;
        }
        tokens.push((i, i + 1));
        i += 1;
    }
    tokens
}

/// `sql`'s one row of values, if it is an INSERT that a batch can send as many rows: not INSERT … SELECT, not
/// DEFAULT VALUES, not several rows already, and with no `?` outside the row and no second statement.
pub(crate) fn row_insert(sql: &str) -> Option<RowInsert<'_>> {
    let tokens = tokens(sql);
    let word = |index: usize| -> &str {
        let (start, end) = tokens[index];
        &sql[start..end]
    };
    if tokens.is_empty() || !word(0).eq_ignore_ascii_case("INSERT") {
        return None;
    }
    let mut depth = 0i32;
    let mut values_at = None;
    for index in 0..tokens.len() {
        match word(index) {
            "(" => depth += 1,
            ")" => depth -= 1,
            "?" => return None,
            text if depth == 0 && text.eq_ignore_ascii_case("VALUES") => {
                values_at = Some(index);
                break;
            }
            _ => {}
        }
    }
    let open = values_at? + 1;
    if open >= tokens.len() || word(open) != "(" {
        return None;
    }
    let mut depth = 0i32;
    let mut close = None;
    let mut params = 0usize;
    for index in open..tokens.len() {
        match word(index) {
            "(" => depth += 1,
            ")" => {
                depth -= 1;
                if depth == 0 {
                    close = Some(index);
                    break;
                }
            }
            "?" => params += 1,
            _ => {}
        }
    }
    let close = close?;
    for index in close + 1..tokens.len() {
        let text = word(index);
        if text == "?" || text == ";" || (index == close + 1 && text == ",") {
            return None;
        }
    }
    let (row_start, row_end) = (tokens[open].0, tokens[close].1);
    Some(RowInsert { head: &sql[..row_start], row: &sql[row_start..row_end], tail: &sql[row_end..], params })
}

impl RowInsert<'_> {
    /// The statement with `rows` rows, its `?` still to be numbered.
    pub(crate) fn with_rows(&self, rows: usize) -> String {
        let mut sql = String::with_capacity(self.head.len() + self.tail.len() + rows * (self.row.len() + 2));
        sql.push_str(self.head);
        for i in 0..rows {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(self.row);
        }
        sql.push_str(self.tail);
        sql
    }
}

/// How a batch of `rows` rows of `params` parameters each splits into rewritten statements: the largest power of two
/// rows that fits, then the next, as PostgreSQL's JDBC driver splits them, so that a connection keeps few statements,
/// one for each size. A statement takes at most `most_rows` rows, and 32,767 parameters, the most that Bind sends here.
pub(crate) fn rewritten_sizes(rows: usize, params: usize, most_rows: usize) -> Vec<usize> {
    let mut largest = 1usize;
    let cap = most_rows.min(32_767 / params.max(1)).max(1);
    while largest * 2 <= cap {
        largest *= 2;
    }
    let mut sizes = Vec::new();
    let mut left = rows;
    let mut size = largest;
    while left > 0 {
        while size > left {
            size /= 2;
        }
        sizes.push(size);
        left -= size;
    }
    sizes
}
