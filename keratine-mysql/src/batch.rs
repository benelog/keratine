//! What `rewrite_batched_statements` does to a batch: an INSERT (or REPLACE) of one row of values becomes one
//! statement with many rows, `VALUES (?, ?), (?, ?), …`, in as many statements as `max_allowed_packet` and the
//! 65,535 parameters of a prepared statement require. The rows stay parameters of a prepared statement: the driver
//! never writes a value into SQL text.

use keratine_db::Value;

/// The most parameters that one MySQL prepared statement takes.
pub(crate) const MAX_PARAMETERS: usize = 65_535;

/// What a statement's text costs beyond its rows, and what a COM_STMT_EXECUTE's header and margin take.
const PACKET_MARGIN: usize = 1024;

/// An INSERT or REPLACE of one parenthesized row after VALUES, split around that row.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RowInsert<'a> {
    /// Up to the row: `INSERT INTO t (a, b) VALUES `.
    pub(crate) head: &'a str,
    /// The row itself: `(?, ?)`.
    pub(crate) row: &'a str,
    /// After the row: nothing, or a clause such as `ON DUPLICATE KEY UPDATE b = VALUES(b)`.
    pub(crate) tail: &'a str,
    /// The `?` in the row, which are all the statement has.
    pub(crate) params: usize,
}

fn is_word_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// Where a quoted string, quoted identifier or comment that starts at `at` ends; `None` if none starts there.
fn skip_quoted(bytes: &[u8], at: usize) -> Option<usize> {
    let c = bytes[at];
    let next = bytes.get(at + 1).copied();
    match c {
        b'\'' | b'"' | b'`' => {
            let mut i = at + 1;
            while i < bytes.len() {
                // A backslash escapes in strings, as MySQL reads them by default; not in identifiers.
                if bytes[i] == b'\\' && c != b'`' {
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
        b'#' => Some(line_end(bytes, at)),
        // `--` starts a comment only before a space or a control character.
        b'-' if next == Some(b'-') && bytes.get(at + 2).map_or(true, |&b| b <= b' ') => Some(line_end(bytes, at)),
        b'/' if next == Some(b'*') => {
            let mut i = at + 2;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    return Some(i + 2);
                }
                i += 1;
            }
            Some(bytes.len())
        }
        _ => None,
    }
}

fn line_end(bytes: &[u8], from: usize) -> usize {
    match bytes[from..].iter().position(|&b| b == b'\n') {
        Some(end) => from + end + 1,
        None => bytes.len(),
    }
}

/// The tokens of `sql` outside strings, quoted identifiers and comments, as (start, end) ranges: each word, and each
/// other byte that isn't a space.
fn scan(sql: &str) -> Vec<(usize, usize)> {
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
        if is_word_char(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_word_char(bytes[i]) {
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

/// `sql`'s one row of values, if it is an INSERT or REPLACE that a batch can send as many rows, and `None` otherwise:
/// INSERT … SELECT, INSERT … SET, several rows already, or a `?` or `LAST_INSERT_ID` outside the row.
pub(crate) fn row_insert(sql: &str) -> Option<RowInsert<'_>> {
    let tokens = scan(sql);
    if tokens.is_empty() {
        return None;
    }
    let word = |index: usize| -> &str {
        let (start, end) = tokens[index];
        &sql[start..end]
    };
    let first = word(0);
    if !first.eq_ignore_ascii_case("INSERT") && !first.eq_ignore_ascii_case("REPLACE") {
        return None;
    }
    // VALUES (or VALUE) outside any parentheses, followed by the row's opening parenthesis.
    let mut depth = 0i32;
    let mut values_at = None;
    for index in 0..tokens.len() {
        match word(index) {
            "(" => depth += 1,
            ")" => depth -= 1,
            "?" if values_at.is_none() => return None,
            text if depth == 0 && (text.eq_ignore_ascii_case("VALUES") || text.eq_ignore_ascii_case("VALUE")) => {
                values_at = Some(index);
                break;
            }
            _ => {}
        }
    }
    let values_at = values_at?;
    if values_at + 1 >= tokens.len() || word(values_at + 1) != "(" {
        return None;
    }
    let open = values_at + 1;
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
    // What follows the row: no second row, no statement after it, and no parameter or LAST_INSERT_ID, which would
    // have to repeat or would see one id for many rows.
    for index in close + 1..tokens.len() {
        let text = word(index);
        if text == "?" || text == ";" || text.eq_ignore_ascii_case("LAST_INSERT_ID") || (index == close + 1 && text == ",") {
            return None;
        }
    }
    let row_start = tokens[open].0;
    let row_end = tokens[close].1;
    let head = &sql[..row_start];
    let tail = &sql[row_end..];
    Some(RowInsert { head, row: &sql[row_start..row_end], tail, params })
}

impl RowInsert<'_> {
    /// The statement with `rows` rows.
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

    /// Where the statement that starts at `batch[start]` ends: as many rows as fit in `max_packet`, both as SQL text
    /// to prepare and as values to execute, and in `MAX_PARAMETERS`; always one row at least.
    pub(crate) fn chunk_end(&self, batch: &[Vec<Value>], start: usize, max_packet: usize) -> usize {
        let budget = max_packet.saturating_sub(PACKET_MARGIN).max(1);
        let most_rows = (MAX_PARAMETERS / self.params.max(1)).max(1);
        let fixed_sql = self.head.len() + self.tail.len();
        let mut values = 0usize;
        let mut end = start;
        while end < batch.len() {
            let rows = end - start;
            let row_size = encoded_size(&batch[end]);
            let sql_size = fixed_sql + (rows + 1) * (self.row.len() + 2);
            if rows > 0 && (rows + 1 > most_rows || values + row_size > budget || sql_size > budget) {
                break;
            }
            values += row_size;
            end += 1;
        }
        end
    }
}

/// What a row's values take in a COM_STMT_EXECUTE: two bytes of type, a bit of the null bitmap rounded up to a byte,
/// and each value in the binary protocol.
pub(crate) fn encoded_size(params: &[Value]) -> usize {
    let mut size = 0usize;
    for param in params {
        size += 3 + match param {
            Value::Null => 0,
            Value::Int(_) | Value::Float(_) => 8,
            Value::Text(text) => 9 + text.len(),
            Value::Blob(bytes) => 9 + bytes.len(),
        };
    }
    size
}
