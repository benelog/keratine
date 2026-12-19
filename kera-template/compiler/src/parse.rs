//! A template's syntax: a header of `@import` and `@param` lines, then a body of text with `${...}`, `@if`, `@for`
//! and `@raw` in it.

/// How a template prints values: escaped for HTML, or as they are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Html,
    Text,
}

/// A piece of a template's body. Text keeps its line breaks; the others hold Rust code as the template wrote it.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Text(String),
    Value(String),
    If(String),
    ElseIf(String),
    Else,
    EndIf,
    For(String),
    EndFor,
}

impl Node {
    fn is_control(&self) -> bool {
        !matches!(self, Node::Text(_) | Node::Value(_))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Template {
    pub name: String,
    pub mode: Mode,
    pub imports: Vec<String>,
    pub params: Vec<Param>,
    pub nodes: Vec<Node>,
}

/// What is wrong with a template, and on which line, counted from 1.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplateError {
    pub line: usize,
    pub message: String,
}

fn error(line: usize, message: &str) -> TemplateError {
    TemplateError { line, message: message.to_string() }
}

const KEYWORDS: [&str; 39] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
    "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "yield",
];

/// Whether `name` can name a Rust function or parameter: ASCII letters, digits and `_`, not first a digit, no keyword.
pub fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let first_fits = match chars.next() {
        Some(c) => c.is_ascii_alphabetic() || c == '_',
        None => false,
    };
    first_fits && chars.all(|c| c.is_ascii_alphanumeric() || c == '_') && name != "_" && !KEYWORDS.contains(&name)
}

/// A template file's function name and mode, from its name: `todo-list.html` is `todo_list`, escaped for HTML.
pub fn name_and_mode(file_name: &str) -> Result<(String, Mode), String> {
    let (stem, mode) = if let Some(stem) = file_name.strip_suffix(".html") {
        (stem, Mode::Html)
    } else if let Some(stem) = file_name.strip_suffix(".txt") {
        (stem, Mode::Text)
    } else {
        return Err(format!("{} is neither an .html nor a .txt template", file_name));
    };
    let name = stem.replace('-', "_");
    if !is_identifier(&name) {
        return Err(format!("{} can't name a function, so rename the file to letters, digits, - and _", file_name));
    }
    Ok((name, mode))
}

/// Reads a template whose function will be called `name`.
pub fn parse(name: &str, mode: Mode, source: &str) -> Result<Template, TemplateError> {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let mut imports = Vec::new();
    let mut params: Vec<Param> = Vec::new();

    // The header: blank lines, and @import and @param lines, until the first line that is neither.
    let mut first_body = lines.len();
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(path) = trimmed.strip_prefix("@import ") {
            let path = path.trim().trim_end_matches(';').trim();
            if path.is_empty() {
                return Err(error(number, "@import names nothing"));
            }
            imports.push(path.to_string());
        } else if let Some(param) = trimmed.strip_prefix("@param ") {
            let (name, ty) = match param.split_once(':') {
                Some((name, ty)) => (name.trim(), ty.trim()),
                None => return Err(error(number, "@param is written `@param name: Type`")),
            };
            if !is_identifier(name) {
                return Err(error(number, &format!("`{}` can't name a parameter", name)));
            }
            if ty.is_empty() {
                return Err(error(number, &format!("@param {} has no type", name)));
            }
            if params.iter().any(|known| known.name == name) {
                return Err(error(number, &format!("@param {} is declared twice", name)));
            }
            params.push(Param { name: name.to_string(), ty: ty.to_string() });
        } else {
            first_body = index;
            break;
        }
    }

    let mut body = Body { nodes: Vec::new(), open: Vec::new() };
    let mut raw_since = None;
    for index in first_body..lines.len() {
        let number = index + 1;
        let line = lines[index];
        let trimmed = line.trim();
        if raw_since.is_some() {
            if trimmed == "@endraw" {
                raw_since = None;
            } else {
                body.push_text(line);
            }
            continue;
        }
        if trimmed == "@raw" {
            raw_since = Some(number);
            continue;
        }

        let parts = scan_line(line, number)?;
        let controls = parts.iter().filter(|part| part.is_control()).count();
        let only_blank_text = parts.iter().all(|part| match part {
            Node::Text(text) => text.trim().is_empty(),
            Node::Value(_) => false,
            _ => true,
        });
        // A line that holds one directive and nothing else leaves no trace in the output, not even its line break.
        let standalone = controls == 1 && only_blank_text;
        for part in parts {
            if standalone && !part.is_control() {
                continue;
            }
            body.push(part, number)?;
        }
    }

    if let Some(number) = raw_since {
        return Err(error(number, "@raw is never closed with @endraw"));
    }
    if let Some(open) = body.open.last() {
        let message = match open.kind {
            Open::If { .. } => "@if is never closed with @endif",
            Open::For => "@for is never closed with @endfor",
        };
        return Err(error(open.line, message));
    }
    Ok(Template { name: name.to_string(), mode, imports, params, nodes: body.nodes })
}

#[derive(Clone, Copy)]
enum Open {
    If { has_else: bool },
    For,
}

struct OpenBlock {
    kind: Open,
    line: usize,
}

/// The nodes so far, and the blocks still open, so that each directive is checked where it appears.
struct Body {
    nodes: Vec<Node>,
    open: Vec<OpenBlock>,
}

impl Body {
    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(Node::Text(last)) = self.nodes.last_mut() {
            last.push_str(text);
            return;
        }
        self.nodes.push(Node::Text(text.to_string()));
    }

    fn push(&mut self, node: Node, line: usize) -> Result<(), TemplateError> {
        match &node {
            Node::Text(text) => {
                self.push_text(text);
                return Ok(());
            }
            Node::Value(_) => {}
            Node::If(_) => self.open.push(OpenBlock { kind: Open::If { has_else: false }, line }),
            Node::For(_) => self.open.push(OpenBlock { kind: Open::For, line }),
            Node::ElseIf(_) | Node::Else => {
                let name = if matches!(node, Node::Else) { "@else" } else { "@elseif" };
                match self.open.last_mut() {
                    Some(OpenBlock { kind: Open::If { has_else }, .. }) => {
                        if *has_else {
                            return Err(error(line, &format!("{} comes after @else", name)));
                        }
                        if matches!(node, Node::Else) {
                            *has_else = true;
                        }
                    }
                    _ => return Err(error(line, &format!("{} has no @if to belong to", name))),
                }
            }
            Node::EndIf => match self.open.pop() {
                Some(OpenBlock { kind: Open::If { .. }, .. }) => {}
                Some(OpenBlock { kind: Open::For, line: opened }) => {
                    return Err(error(line, &format!("@endif closes the @for of line {}", opened)));
                }
                None => return Err(error(line, "@endif has no @if to close")),
            },
            Node::EndFor => match self.open.pop() {
                Some(OpenBlock { kind: Open::For, .. }) => {}
                Some(OpenBlock { kind: Open::If { .. }, line: opened }) => {
                    return Err(error(line, &format!("@endfor closes the @if of line {}", opened)));
                }
                None => return Err(error(line, "@endfor has no @for to close")),
            },
        }
        self.nodes.push(node);
        Ok(())
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whether `line` has the directive `word` at `at`, not followed by more of a word, as in `@elsewhere`.
fn has_word(line: &str, at: usize, word: &str) -> bool {
    let bytes = line.as_bytes();
    let end = at + word.len();
    line[at..].starts_with(word) && (end >= bytes.len() || !is_word_byte(bytes[end]))
}

/// One line of the body as nodes. Every directive and value closes on the line where it opens.
fn scan_line(line: &str, number: usize) -> Result<Vec<Node>, TemplateError> {
    let bytes = line.as_bytes();
    let mut parts = Vec::new();
    let mut text_start = 0;
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        // Only `$` and `@` start anything, and both are ASCII, so `at` is on a character's boundary when sliced.
        if byte != b'$' && byte != b'@' {
            at += 1;
            continue;
        }
        let rest = &line[at..];
        let found = if byte == b'$' && rest.starts_with("${") {
            let (inside, end) = enclosed(line, at + 2, b'{', b'}', number, "${")?;
            Some((Node::Value(code(inside, number, "${}")?), end))
        } else if byte != b'@' {
            None
        } else if rest.starts_with("@if(") {
            let (inside, end) = enclosed(line, at + 4, b'(', b')', number, "@if(")?;
            Some((Node::If(code(inside, number, "@if()")?), end))
        } else if rest.starts_with("@elseif(") {
            let (inside, end) = enclosed(line, at + 8, b'(', b')', number, "@elseif(")?;
            Some((Node::ElseIf(code(inside, number, "@elseif()")?), end))
        } else if has_word(line, at, "@else") {
            Some((Node::Else, at + 5))
        } else if has_word(line, at, "@endif") {
            Some((Node::EndIf, at + 6))
        } else if rest.starts_with("@for(") {
            let (inside, end) = enclosed(line, at + 5, b'(', b')', number, "@for(")?;
            let inside = code(inside, number, "@for()")?;
            if !inside.contains(" in ") {
                return Err(error(number, "@for is written `@for(item in items)`"));
            }
            Some((Node::For(inside), end))
        } else if has_word(line, at, "@endfor") {
            Some((Node::EndFor, at + 7))
        } else if has_word(line, at, "@raw") || has_word(line, at, "@endraw") {
            return Err(error(number, "@raw and @endraw each stand alone on their line"));
        } else {
            None
        };
        match found {
            Some((node, end)) => {
                if text_start < at {
                    parts.push(Node::Text(line[text_start..at].to_string()));
                }
                parts.push(node);
                at = end;
                text_start = end;
            }
            None => at += 1,
        }
    }
    if text_start < bytes.len() {
        parts.push(Node::Text(line[text_start..].to_string()));
    }
    Ok(parts)
}

fn code(inside: &str, number: usize, what: &str) -> Result<String, TemplateError> {
    let trimmed = inside.trim();
    if trimmed.is_empty() {
        return Err(error(number, &format!("{} is empty", what)));
    }
    Ok(trimmed.to_string())
}

/// The Rust code from `start` up to the `close` that balances the one before `start`, and the index after that.
/// Brackets inside string and character literals don't count.
fn enclosed<'a>(line: &'a str, start: usize, open: u8, close: u8, number: usize, what: &str) -> Result<(&'a str, usize), TemplateError> {
    let bytes = line.as_bytes();
    let mut depth = 1;
    let mut at = start;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'"' {
            at += 1;
            while at < bytes.len() && bytes[at] != b'"' {
                if bytes[at] == b'\\' {
                    at += 1;
                }
                at += 1;
            }
        } else if byte == b'\'' && at + 1 < bytes.len() && bytes[at + 1] == b'\\' {
            at += 3;
            while at < bytes.len() && bytes[at] != b'\'' {
                at += 1;
            }
        } else if byte == b'\'' && at + 2 < bytes.len() && bytes[at + 2] == b'\'' {
            at += 2;
        } else if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return Ok((&line[start..at], at + 1));
            }
        }
        at += 1;
    }
    Err(error(number, &format!("{} is not closed on its line", what)))
}
