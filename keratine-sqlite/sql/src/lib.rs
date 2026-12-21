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
