//! What a driver has to read of SQL in SQLite's dialect before it sends it, for `keratine-sqlite` and
//! `keratine-libsql`, so that both take the same statements in the same way.
//!
//! It splits the text into SQLite's tokens (<https://sqlite.org/lang_keywords.html>, <https://sqlite.org/lang_comment.html>)
//! and parses nothing: SQLite is the one that refuses SQL that is wrong.

/// Whether the first word of `sql`, after spaces and comments, is `keyword`, in either case.
pub fn starts_with_keyword(sql: &str, keyword: &str) -> bool {
    match Tokens::new(sql).next() {
        Some(token) => token.is(keyword),
        None => false,
    }
}

/// Whether `sql` holds no statement: nothing but spaces, comments and `;`. A comment that isn't closed runs to the end,
/// as for SQLite.
pub fn holds_no_statement(sql: &str) -> bool {
    let mut tokens = Tokens::new(sql);
    while let Some(token) = tokens.next() {
        if !token.is(";") {
            return false;
        }
    }
    true
}

/// Whether the INSERT `sql` may update a row in place of adding one, `ON CONFLICT … DO UPDATE`.
///
/// SQLite's `last_insert_rowid` says nothing of a row that was updated: it stays at an earlier insert's, perhaps into
/// another table. So such a statement is asked for its key with `returning_integer`.
pub fn may_update(sql: &str) -> bool {
    Ends::of(sql).updates
}

/// The INSERT `sql`, returning its rows' ids by the three names that SQLite has for one.
///
/// SQLite refuses to prepare it for a table that has no rowid, `WITHOUT ROWID`, whose INSERT leaves
/// `last_insert_rowid` at an earlier insert's: `no such column: rowid`. A column may have one of the names, but a table
/// where all three are columns shows its rowid to nobody (<https://sqlite.org/lang_createtable.html#rowid>).
pub fn returning_rowid(sql: &str) -> String {
    Ends::of(sql).with_returning(sql, "rowid, oid, _rowid_")
}

/// The INSERT `sql`, with its column `key` as the last of what it returns, if that is an integer: with a `RETURNING`
/// after its last token, before a `;` or a comment that ends it, or behind a `,` there if it has a `RETURNING` of its
/// own, which is its last clause.
///
/// For any other value it fails with SQLite's `integer overflow`, from `abs` of the least integer, the one error that
/// an expression can raise in every build of SQLite, and SQLite undoes the statement: so no row is written or
/// changed whose key can't be given, without a savepoint around it. `CASE` evaluates no branch that it doesn't take.
pub fn returning_integer(sql: &str, key: &str) -> String {
    let key = quoted(key);
    Ends::of(sql).with_returning(sql, &format!("CASE typeof({}) WHEN 'integer' THEN {} ELSE abs(-9223372036854775808) END", key, key))
}

/// What to say when SQLite refused what `returning_integer` made with `message`, if that was for the key: its value is
/// no integer, or no column has its name.
pub fn refused_key(message: &str, key: &str) -> Option<String> {
    if !message.contains("integer overflow") && !message.contains("no such column") {
        return None;
    }
    Some(format!("no row was added or changed: insert can't give {} as an integer: {}", key, message))
}

/// A column's name in quotes, whose case SQLite ignores as it does a plain name's.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Where a statement ends, and which clauses near its end it has.
struct Ends {
    /// The end of its last token, before a `;` or a comment that ends it. A token ends at a character's end.
    at: usize,
    /// It has a `DO UPDATE`.
    updates: bool,
    /// It has a `RETURNING`, which is its last clause.
    returns: bool,
}

impl Ends {
    fn of(sql: &str) -> Ends {
        let mut tokens = Tokens::new(sql);
        let mut ends = Ends { at: 0, updates: false, returns: false };
        let mut after_do = false;
        while let Some(token) = tokens.next() {
            // UPDATE and RETURNING are words that SQLite reserves, so neither is a name here.
            ends.updates = ends.updates || (after_do && token.is("UPDATE"));
            ends.returns = ends.returns || token.is("RETURNING");
            after_do = token.is("DO");
            if !token.is(";") {
                ends.at = tokens.at;
            }
        }
        ends
    }

    /// `sql` returning `what` too, last.
    fn with_returning(&self, sql: &str, what: &str) -> String {
        let (statement, rest) = sql.split_at_checked(self.at).unwrap_or((sql, ""));
        let clause = if self.returns { "," } else { " RETURNING" };
        format!("{}{} {}{}", statement, clause, what, rest)
    }
}

/// One token: a word, a quoted name or string, or a single byte of anything else.
#[derive(Clone, Copy)]
struct Token<'a> {
    bytes: &'a [u8],
}

impl<'a> Token<'a> {
    /// Whether it is the keyword `keyword`; a quoted name, a string and a parameter never are, for the bytes that open
    /// them are part of the token.
    fn is(&self, keyword: &str) -> bool {
        self.bytes.eq_ignore_ascii_case(keyword.as_bytes())
    }
}

/// The tokens of a statement, without the spaces and comments between them.
struct Tokens<'a> {
    bytes: &'a [u8],
    /// Where the next token is looked for.
    at: usize,
}

/// A byte of an identifier, a keyword or a number: every byte of a character outside ASCII is one, as for SQLite.
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}

impl<'a> Tokens<'a> {
    fn new(sql: &'a str) -> Tokens<'a> {
        Tokens { bytes: sql.as_bytes(), at: 0 }
    }

    /// The byte `ahead` of where the reading is.
    fn peek(&self, ahead: usize) -> Option<u8> {
        self.bytes.get(self.at + ahead).copied()
    }

    /// Goes past the spaces and comments; one that isn't closed runs to the end, as for SQLite.
    fn skip_blank(&mut self) {
        while let Some(byte) = self.peek(0) {
            if byte.is_ascii_whitespace() {
                self.at += 1;
            } else if byte == b'-' && self.peek(1) == Some(b'-') {
                self.at += 2;
                self.skip_until(|byte| byte == b'\n');
            } else if byte == b'/' && self.peek(1) == Some(b'*') {
                self.at += 2;
                while let Some(byte) = self.peek(0) {
                    self.at += 1;
                    if byte == b'*' && self.peek(0) == Some(b'/') {
                        self.at += 1;
                        break;
                    }
                }
            } else {
                return;
            }
        }
    }

    /// Goes to the next byte that `ends` takes, or to the end.
    fn skip_until<F: Fn(u8) -> bool>(&mut self, ends: F) {
        while let Some(byte) = self.peek(0) {
            if ends(byte) {
                return;
            }
            self.at += 1;
        }
    }

    fn next(&mut self) -> Option<Token<'a>> {
        self.skip_blank();
        let start = self.at;
        let first = self.peek(0)?;
        self.at += 1;
        match first {
            // A doubled quote inside, as in `'it''s'`, closes and opens again, which makes two tokens of one string and
            // changes nothing here.
            b'\'' | b'"' | b'`' | b'[' => {
                let close = if first == b'[' { b']' } else { first };
                self.skip_until(|byte| byte == close);
                if self.at < self.bytes.len() {
                    self.at += 1;
                }
            }
            // A word, or a parameter's name after its mark, as `:update`.
            _ if is_word_byte(first) || matches!(first, b':' | b'@' | b'#' | b'?') => self.skip_until(|byte| !is_word_byte(byte)),
            _ => {}
        }
        Some(Token { bytes: &self.bytes[start..self.at] })
    }
}

#[cfg(test)]
mod tests;
