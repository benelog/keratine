/// The words of a statement up to its first `;`, without quotes and commas, for naming its span. A parenthesis is a
/// word of its own, so that `FROM (SELECT ...)` names no table.
fn words(sql: &str) -> Vec<String> {
    let statement = match sql.split_once(';') {
        Some((first, _)) => first,
        None => sql,
    };
    statement
        .replace('(', " ( ")
        .replace(')', " ) ")
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(|word: &str| String::from(word.trim_matches(|c: char| c == '`' || c == '"' || c == '[' || c == ']')))
        .filter(|word: &String| !word.is_empty())
        .collect()
}

/// A statement's operation, such as `SELECT`, and the first table it names, as OpenTelemetry's database conventions
/// name a span `SELECT todo`. A statement that this simple reading can't place gets only its operation, or nothing.
pub(crate) fn summarize(sql: &str) -> (Option<String>, Option<String>) {
    let words = words(sql);
    let operation = match words.first() {
        Some(word) if word.chars().all(|c: char| c.is_ascii_alphabetic()) => word.to_ascii_uppercase(),
        _ => return (None, None),
    };
    let after = |keyword: &str| -> Option<String> {
        let at = words.iter().position(|word: &String| word.eq_ignore_ascii_case(keyword))?;
        let table = words.get(at + 1)?;
        if table.chars().all(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
            Some(table.to_string())
        } else {
            None
        }
    };
    let table = match operation.as_str() {
        "SELECT" | "DELETE" => after("FROM"),
        "INSERT" | "REPLACE" => after("INTO"),
        "UPDATE" => after("UPDATE"),
        _ => None,
    };
    (Some(operation), table)
}
