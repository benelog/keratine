//! The JSON of Hrana over HTTP: the requests of a pipeline, and what the server answers to each.
//!
//! Everything here reads what a server sent, so nothing indexes or unwraps: a reply that is not what the protocol
//! says becomes a `Connection` error.

use std::sync::Arc;

use kera_json::Json;
use keratine_db::{DbError, ErrorKind, Row, Value};

/// One statement and its positional arguments.
fn statement(sql: &str, params: &[Value], want_rows: bool) -> Result<Json, DbError> {
    let mut args = Vec::with_capacity(params.len());
    for param in params {
        args.push(argument(param)?);
    }
    Ok(Json::object().with("sql", sql).with("args", Json::Array(args)).with("want_rows", want_rows))
}

/// One `execute` request.
pub fn execute(sql: &str, params: &[Value], want_rows: bool) -> Result<Json, DbError> {
    Ok(Json::object().with("type", "execute").with("stmt", statement(sql, params, want_rows)?))
}

/// One `batch` request that runs `sql` once for each list of parameters, each step only if the one before it
/// succeeded, so that it stops at the first error; and how many steps it has. They end before the first list with a
/// value that can't be sent, and if that is the very first, its error is the result.
pub fn batch(sql: &str, rows: &[Vec<Value>]) -> Result<(Json, usize), DbError> {
    let mut steps = Vec::with_capacity(rows.len());
    for (index, params) in rows.iter().enumerate() {
        let mut step = Json::object();
        if index > 0 {
            step = step.with("condition", Json::object().with("type", "ok").with("step", index - 1));
        }
        match statement(sql, params, false) {
            Ok(statement) => steps.push(step.with("stmt", statement)),
            Err(error) if index == 0 => return Err(error),
            Err(_) => break,
        }
    }
    let count = steps.len();
    Ok((Json::object().with("type", "batch").with("batch", Json::object().with("steps", Json::Array(steps))), count))
}

/// One `sequence` request: a script of statements with no arguments, whose rows are dropped.
pub fn sequence(sql: &str) -> Json {
    Json::object().with("type", "sequence").with("sql", sql)
}

pub fn close() -> Json {
    Json::object().with("type", "close")
}

/// One `get_autocommit` request, which Hrana has from version 3 on: whether the stream has no transaction open, as
/// SQLite's `sqlite3_get_autocommit` says.
pub fn get_autocommit() -> Json {
    Json::object().with("type", "get_autocommit")
}

/// The body of a pipeline request. Without a baton it opens a stream; with one it goes on in that stream.
pub fn pipeline(baton: Option<&str>, requests: Vec<Json>) -> Json {
    let baton = match baton {
        Some(baton) => Json::Str(String::from(baton)),
        None => Json::Null,
    };
    Json::object().with("baton", baton).with("requests", Json::Array(requests))
}

/// An integer goes as text, since a JSON number in another implementation may be a double. A NaN goes as NULL, as
/// SQLite binds it; an infinite float is refused, since JSON has no number for it.
fn argument(value: &Value) -> Result<Json, DbError> {
    Ok(match value {
        Value::Null => Json::object().with("type", "null"),
        Value::Int(number) => Json::object().with("type", "integer").with("value", number.to_string()),
        Value::Float(number) if number.is_nan() => Json::object().with("type", "null"),
        Value::Float(number) if number.is_infinite() => {
            return Err(DbError::usage("an infinite float can't be sent to a libSQL server, since JSON has no number for it"));
        }
        Value::Float(number) => Json::object().with("type", "float").with("value", *number),
        Value::Text(text) => Json::object().with("type", "text").with("value", text.as_str()),
        Value::Blob(bytes) => Json::object().with("type", "blob").with("base64", kera_rsa::encode_base64(bytes)),
    })
}

/// What one statement gave back.
pub struct Outcome {
    pub columns: Arc<Vec<String>>,
    pub rows: Vec<Vec<Value>>,
    pub affected: u64,
    pub last_insert_rowid: Option<i64>,
}

impl Outcome {
    pub fn into_rows(self) -> Vec<Row> {
        let columns = self.columns;
        let mut rows = Vec::with_capacity(self.rows.len());
        for values in self.rows {
            rows.push(Row::new(columns.clone(), values));
        }
        rows
    }
}

/// A whole reply: the stream's baton, if the server kept the stream open, the base URL that the stream's next
/// request goes to, if the server named one, and one result for each request.
pub struct Reply {
    pub baton: Option<String>,
    pub base_url: Option<String>,
    pub results: Vec<Json>,
}

pub fn malformed(what: &str) -> DbError {
    DbError::connection(&format!("the libSQL server's reply is not Hrana's: {}", what))
}

pub fn reply(text: &str) -> Result<Reply, DbError> {
    let json = Json::parse(text).map_err(|error| malformed(&error.to_string()))?;
    let results = match json.get("results").and_then(|results| results.as_array()) {
        Some(results) => results.clone(),
        None => return Err(malformed("it has no results")),
    };
    let baton = json.get("baton").and_then(|baton| baton.as_str()).map(|baton| String::from(baton));
    let base_url = json.get("base_url").and_then(|url| url.as_str()).map(|url| String::from(url));
    Ok(Reply { baton, base_url, results })
}

/// Why the server refused a whole request, from the body of an answer that is no 200, `{"error": …}`; `None` if the body
/// isn't of that form, as one from a proxy in front of the server isn't.
pub fn refusal(text: &str) -> Option<String> {
    Json::parse(text).ok()?.get("error").and_then(|error| error.as_str()).map(|error| String::from(error))
}

/// The response inside one result, or the error that the server gave for that request.
pub fn response_of(result: &Json) -> Result<&Json, DbError> {
    match result.get("type").and_then(|kind| kind.as_str()) {
        Some("ok") => result.get("response").ok_or_else(|| malformed("an ok result has no response")),
        Some("error") => Err(server_error(result.get("error"))),
        _ => Err(malformed("a result is neither ok nor error")),
    }
}

/// The error that the server sent, `{"message": …, "code": …}`, as a `DbError` of the kind its code says.
pub fn server_error(error: Option<&Json>) -> DbError {
    let message = error.and_then(|error| error.get("message")).and_then(|message| message.as_str()).unwrap_or("the statement failed");
    let code = error.and_then(|error| error.get("code")).and_then(|code| code.as_str()).unwrap_or("");
    if code.is_empty() {
        DbError::new(kind_of(code, message), message)
    } else {
        DbError::new(kind_of(code, message), &format!("{} ({})", message, code))
    }
}

/// Whether the server ended the transaction that this error came from, by its code.
pub fn ends_transaction(code: &str) -> bool {
    code == "TRANSACTION_TIMEOUT"
}

/// libSQL names SQLite's result codes, as `SQLITE_CONSTRAINT`, and its own, as `TRANSACTION_TIMEOUT`. A server may
/// give SQLite's extended code, such as `SQLITE_CONSTRAINT_UNIQUE`, or only the primary one, as `sqld` does, and then
/// SQLite's message says which constraint it was.
pub fn kind_of(code: &str, message: &str) -> ErrorKind {
    if code == "SQLITE_CONSTRAINT_UNIQUE" || code == "SQLITE_CONSTRAINT_PRIMARYKEY" {
        ErrorKind::UniqueViolation
    } else if code == "SQLITE_CONSTRAINT_FOREIGNKEY" {
        ErrorKind::ForeignKeyViolation
    } else if code == "SQLITE_CONSTRAINT" && (message.contains("UNIQUE constraint failed") || message.contains("PRIMARY KEY constraint failed")) {
        ErrorKind::UniqueViolation
    } else if code == "SQLITE_CONSTRAINT" && message.contains("FOREIGN KEY constraint failed") {
        ErrorKind::ForeignKeyViolation
    } else if code.starts_with("SQLITE_BUSY") || code.starts_with("SQLITE_LOCKED") || code == "TRANSACTION_TIMEOUT" || code == "TRANSACTION_BUSY" {
        ErrorKind::Concurrency
    } else if code.starts_with("SQLITE_CANTOPEN")
        || code.starts_with("SQLITE_NOTADB")
        || code.starts_with("SQLITE_IOERR")
        || code.starts_with("STREAM_")
        || code.starts_with("BATON_")
    {
        ErrorKind::Connection
    } else {
        ErrorKind::Statement
    }
}

/// The code of the error in a result, or `""`.
pub fn error_code(result: &Json) -> &str {
    result.get("error").and_then(|error| error.get("code")).and_then(|code| code.as_str()).unwrap_or("")
}

/// The result of a `get_autocommit` request: true if no transaction is open.
pub fn is_autocommit(result: &Json) -> Result<bool, DbError> {
    match response_of(result)?.get("is_autocommit") {
        Some(Json::Bool(is_autocommit)) => Ok(*is_autocommit),
        _ => Err(malformed("a get_autocommit response has no is_autocommit")),
    }
}

/// The result of an `execute` request.
pub fn outcome(response: &Json) -> Result<Outcome, DbError> {
    match response.get("result") {
        Some(result) => statement_result(result),
        None => Err(malformed("an execute response has no result")),
    }
}

/// A statement's result, `{"cols": …, "rows": …, "affected_row_count": …, "last_insert_rowid": …}`.
fn statement_result(result: &Json) -> Result<Outcome, DbError> {
    let mut columns = Vec::new();
    if let Some(cols) = result.get("cols").and_then(|cols| cols.as_array()) {
        for col in cols {
            columns.push(String::from(col.get("name").and_then(|name| name.as_str()).unwrap_or("")));
        }
    }
    let mut rows = Vec::new();
    if let Some(sent) = result.get("rows").and_then(|rows| rows.as_array()) {
        for row in sent {
            let cells = row.as_array().ok_or_else(|| malformed("a row is not an array"))?;
            if cells.len() != columns.len() {
                return Err(malformed("a row has another number of values than the result has columns"));
            }
            let mut values = Vec::with_capacity(cells.len());
            for cell in cells {
                values.push(value(cell)?);
            }
            rows.push(values);
        }
    }
    let affected = match result.get("affected_row_count").and_then(integer) {
        Some(count) if count >= 0 => count as u64,
        _ => 0,
    };
    let last_insert_rowid = result.get("last_insert_rowid").and_then(integer);
    Ok(Outcome { columns: Arc::new(columns), rows, affected, last_insert_rowid })
}

/// What a `batch` request did: the rows that its steps changed until the first that failed, and that step's error.
pub struct BatchOutcome {
    pub affected: u64,
    /// How many steps ran before the one that failed, or all of them.
    pub ran: usize,
    pub failed: Option<DbError>,
    /// Whether the failure ended the transaction, as `TRANSACTION_TIMEOUT` does.
    pub ends_transaction: bool,
}

/// The result of a `batch` request of `steps` steps.
pub fn batch_outcome(response: &Json, steps: usize) -> Result<BatchOutcome, DbError> {
    let result = response.get("result").ok_or_else(|| malformed("a batch response has no result"))?;
    let results = result.get("step_results").and_then(|results| results.as_array()).ok_or_else(|| malformed("a batch result has no step_results"))?;
    let errors = result.get("step_errors").and_then(|errors| errors.as_array()).ok_or_else(|| malformed("a batch result has no step_errors"))?;
    if results.len() != steps || errors.len() != steps {
        return Err(malformed("a batch result has another number of steps than were sent"));
    }
    let mut affected = 0u64;
    for (ran, (step, error)) in results.iter().zip(errors.iter()).enumerate() {
        if !error.is_null() {
            let code = error.get("code").and_then(|code| code.as_str()).unwrap_or("");
            return Ok(BatchOutcome { affected, ran, failed: Some(server_error(Some(error))), ends_transaction: ends_transaction(code) });
        }
        if step.is_null() {
            return Err(malformed("a batch step has neither a result nor an error"));
        }
        affected = affected.saturating_add(statement_result(step)?.affected);
    }
    Ok(BatchOutcome { affected, ran: steps, failed: None, ends_transaction: false })
}

/// An integer that came as a JSON number or as text.
fn integer(json: &Json) -> Option<i64> {
    match json {
        Json::Int(number) => Some(*number),
        Json::Str(text) => text.parse::<i64>().ok(),
        _ => None,
    }
}

fn value(cell: &Json) -> Result<Value, DbError> {
    let kind = cell.get("type").and_then(|kind| kind.as_str()).unwrap_or("");
    let held = cell.get("value");
    match kind {
        "null" => Ok(Value::Null),
        "integer" => match held.and_then(integer) {
            Some(number) => Ok(Value::Int(number)),
            None => Err(malformed("an integer value is not one")),
        },
        "float" => match held {
            Some(Json::Float(number)) => Ok(Value::Float(*number)),
            Some(Json::Int(number)) => Ok(Value::Float(*number as f64)),
            _ => Err(malformed("a float value is not a number")),
        },
        "text" => match held.and_then(|text| text.as_str()) {
            Some(text) => Ok(Value::Text(String::from(text))),
            None => Err(malformed("a text value is not a string")),
        },
        "blob" => match cell.get("base64").and_then(|text| text.as_str()).map(kera_rsa::decode_base64) {
            Some(Ok(bytes)) => Ok(Value::Blob(bytes)),
            _ => Err(malformed("a blob value is not base64")),
        },
        _ => Err(malformed("a value has a type that Hrana does not name")),
    }
}
