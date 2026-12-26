//! What a connection says to the server and what it takes for the answer, once for both halves of the driver, as futures
//! that wait for nothing but the connection's `Wire`.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::sync::Arc;

use kera_async::Reactor;
use kera_tls::{TlsConfig, TrustAnchors};
use keratine_db::{DbError, ErrorKind, Fetch, Limit, Lock, Row, TransactionOptions, Value};
use keratine_db_wire::Wire;

use crate::channel::Channel;
use crate::message::{broken, Fields, Message, Writer};
use crate::scram::{self, Scram};
use crate::sql;
use crate::{PostgresOptions, SslMode};

/// SQLSTATE 26000: the server has no statement of that name, as after a `DISCARD ALL`.
const NO_SUCH_STATEMENT: &str = "26000";
/// SQLSTATE 0A000, which a kept statement gets when its table changed so that its result's columns differ.
const FEATURE_NOT_SUPPORTED: &str = "0A000";
/// SQLSTATE 42883, which `insert` gets for a key whose type has no `&` with a `bigint`.
const UNDEFINED_FUNCTION: &str = "42883";

/// One session with a PostgreSQL server: what each method of a connection sends and what it takes for the answer, for
/// `PostgresConnection`, which blocks, and `AsyncPostgresConnection`, whose calls are futures, alike.
pub(crate) struct Session {
    channel: Channel,
    statements: Statements,
    /// The transaction status of the last ReadyForQuery: `I` idle, `T` in a transaction, `E` in a failed one.
    status: u8,
    server_version: String,
    /// Statements that the cache gave up and that the next round closes on the server.
    to_close: Vec<String>,
    /// How `query_each` reads rows when its caller leaves it to the options: so many at a time if `fetch_size` is set.
    fetch: Fetch,
    /// Whether `execute_many` sends an INSERT's rows as statements of many rows.
    rewrites_inserts: bool,
    /// `read_timeout`, which holds each wait of a statement for the server, and which a check of the connection sets aside.
    limit: Option<Limit>,
}

/// The statements that a connection keeps parsed, by their SQL text, under names of their own, so that a statement
/// used again skips Parse. At most `capacity` are kept, and the one used longest ago is closed to make room.
/// The SQL text may come from input, so the map's hasher has a random key.
struct Statements {
    by_sql: HashMap<String, Kept, RandomState>,
    capacity: usize,
    clock: u64,
    named: u64,
}

struct Kept {
    name: String,
    used: u64,
}

impl Statements {
    fn new(capacity: usize) -> Statements {
        Statements { by_sql: HashMap::with_hasher(RandomState::new()), capacity, clock: 0, named: 0 }
    }

    fn get(&mut self, sql: &str) -> Option<String> {
        self.clock += 1;
        let clock = self.clock;
        let kept = self.by_sql.get_mut(sql)?;
        kept.used = clock;
        Some(kept.name.clone())
    }

    /// A new name kept for `sql`, and the name that it pushed out, which the server should close.
    fn keep(&mut self, sql: &str) -> (String, Option<String>) {
        let mut evicted = None;
        if self.by_sql.len() >= self.capacity {
            let oldest = self.by_sql.iter().min_by_key(|(_, kept)| kept.used).map(|(sql, _)| sql.clone());
            if let Some(oldest) = oldest {
                evicted = self.by_sql.remove(&oldest).map(|kept| kept.name);
            }
        }
        self.named += 1;
        self.clock += 1;
        let name = format!("keratine_{}", self.named);
        self.by_sql.insert(String::from(sql), Kept { name: name.clone(), used: self.clock });
        (name, evicted)
    }

    fn forget(&mut self, sql: &str) {
        self.by_sql.remove(sql);
    }
}

/// What a round of messages brought back, but its rows, which went to a `Rows`.
#[derive(Default)]
struct Outcome {
    columns: Option<Arc<Vec<String>>>,
    types: Vec<u32>,
    tag: Vec<u8>,
    /// The rows that the command tags counted, added up over a batch.
    counted: u64,
    /// How many CommandComplete arrived.
    completes: usize,
    /// Whether the server parsed the statement that the round sent with Parse.
    parsed: bool,
    /// Whether the portal stopped at Execute's row limit, with rows left.
    suspended: bool,
    error: Option<DbError>,
}

/// Where the rows of a round go as they are read.
///
/// It is a trait and no `dyn`, since what the plain half hands rows to need not be `Send`, and a future that holds it, as
/// the async half's does, has to be.
trait Rows {
    fn take(&mut self, names: &Arc<Vec<String>>, values: Vec<Value>);

    /// Whether the rest of the rows is of no use.
    fn has_failed(&self) -> bool {
        false
    }
}

/// Read and dropped.
struct Discard;

impl Rows for Discard {
    fn take(&mut self, _names: &Arc<Vec<String>>, _values: Vec<Value>) {}
}

/// Kept, for `query`.
struct Keep {
    rows: Vec<Row>,
}

impl Rows for Keep {
    fn take(&mut self, names: &Arc<Vec<String>>, values: Vec<Value>) {
        self.rows.push(Row::new(names.clone(), values));
    }
}

/// Handed to a callback one at a time and dropped, for `query_each`. After the callback's first error, the rest are read
/// and dropped, so that the connection stays in step with the server.
struct Each<F> {
    each: F,
    count: u64,
    failed: Option<DbError>,
}

impl<F: FnMut(&Row) -> Result<(), DbError>> Rows for Each<F> {
    fn take(&mut self, names: &Arc<Vec<String>>, values: Vec<Value>) {
        if self.failed.is_none() {
            self.count += 1;
            if let Err(error) = (self.each)(&Row::new(names.clone(), values)) {
                self.failed = Some(error);
            }
        }
    }

    fn has_failed(&self) -> bool {
        self.failed.is_some()
    }
}

/// When `read` stops: at ReadyForQuery, or as soon as the portal's Execute ends, as it does after a Flush.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Until {
    Ready,
    /// The end of an Execute: a CommandComplete, PortalSuspended or EmptyQueryResponse, or an error.
    ExecuteEnds,
    /// This many CommandComplete, or an error.
    Completes(usize),
}

/// The most runs of a batch that go out before their answers are read, so that neither side's buffers fill while
/// the other waits on them, and the most bytes that such a chunk grows to.
const BATCH_CHUNK: usize = 1000;
const BATCH_BYTES: usize = 4 << 20;

/// The most rows in one statement that `rewrite_batched_inserts` writes, as PostgreSQL's JDBC driver has it.
const MAX_REWRITTEN_ROWS: usize = 128;

/// An ErrorResponse's fields, as a `DbError` whose kind follows its SQLSTATE.
pub(crate) fn server_error(body: &[u8]) -> DbError {
    let mut fields = Fields::new(body);
    let mut severity = String::new();
    let mut code = String::new();
    let mut message = String::new();
    let mut detail = String::new();
    while let Ok(field) = fields.u8() {
        if field == 0 {
            break;
        }
        let value = match fields.c_string() {
            Ok(value) => String::from_utf8_lossy(value).to_string(),
            Err(_) => break,
        };
        match field {
            b'V' => severity = value,
            b'S' if severity.is_empty() => severity = value,
            b'C' => code = value,
            b'M' => message = value,
            b'D' => detail = value,
            _ => {}
        }
    }
    let kind = match code.as_str() {
        "23505" => ErrorKind::UniqueViolation,
        "23503" => ErrorKind::ForeignKeyViolation,
        // serialization_failure, deadlock_detected, and lock_not_available for NOWAIT and lock_timeout.
        "40001" | "40P01" | "55P03" => ErrorKind::Concurrency,
        _ if code.starts_with("08") || code.starts_with("28") || code.starts_with("57P") => ErrorKind::Connection,
        _ if severity == "FATAL" || severity == "PANIC" => ErrorKind::Connection,
        _ => ErrorKind::Statement,
    };
    if message.is_empty() {
        message = String::from("the PostgreSQL server reported an error");
    }
    if !detail.is_empty() {
        message = format!("{}; {}", message, detail);
    }
    if code.is_empty() { DbError::new(kind, &message) } else { DbError::with_sql_state(kind, &code, &message) }
}

/// Whether an error ends the session, after which the server closes the connection and sends nothing more.
fn is_fatal(body: &[u8]) -> bool {
    let mut fields = Fields::new(body);
    while let Ok(field) = fields.u8() {
        if field == 0 {
            return false;
        }
        match fields.c_string() {
            Ok(value) if field == b'S' || field == b'V' => return value == b"FATAL" || value == b"PANIC",
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

/// RowDescription: the columns' names and their types.
pub(crate) fn row_description(body: &[u8]) -> Result<(Vec<String>, Vec<u32>), DbError> {
    let mut fields = Fields::new(body);
    let count = fields.i16()?;
    if count < 0 {
        return Err(broken("the PostgreSQL server described a negative number of columns"));
    }
    let mut names = Vec::with_capacity((count as usize).min(64));
    let mut types = Vec::with_capacity((count as usize).min(64));
    for _ in 0..count {
        names.push(String::from_utf8_lossy(fields.c_string()?).to_string());
        fields.i32()?; // the table
        fields.i16()?; // the column's number in it
        types.push(fields.i32()? as u32);
        fields.i16()?; // the type's size
        fields.i32()?; // its modifier
        fields.i16()?; // the format, text as Bind asked
    }
    Ok((names, types))
}

/// DataRow: one value for each described column, each NULL or text.
pub(crate) fn data_row(body: &[u8], types: &[u32]) -> Result<Vec<Value>, DbError> {
    let mut fields = Fields::new(body);
    let count = fields.i16()?;
    if count < 0 || count as usize != types.len() {
        return Err(broken("a row from the PostgreSQL server has another number of values than its columns"));
    }
    let mut values = Vec::with_capacity(types.len());
    for &type_oid in types {
        let length = fields.i32()?;
        if length < 0 {
            values.push(Value::Null);
        } else {
            values.push(sql::value_of(fields.bytes(length as usize)?, type_oid));
        }
    }
    if fields.remaining() != 0 {
        return Err(broken("a row from the PostgreSQL server has bytes after its last value"));
    }
    Ok(values)
}

/// The key of the lock `name`: PostgreSQL's advisory locks have a `bigint` each, so it is a digest's first eight bytes.
pub(crate) fn lock_key(name: &str) -> i64 {
    let mut key: u64 = 0;
    for &byte in kera_sha::sha256(name.as_bytes()).iter().take(8) {
        key = (key << 8) | byte as u64;
    }
    key as i64
}

/// Asks for TLS if `ssl_mode` wants it, and runs the handshake if the server agrees.
async fn negotiate_tls(channel: &mut Channel, options: &PostgresOptions) -> Result<(), DbError> {
    if options.ssl_mode == SslMode::Disable {
        return Ok(());
    }
    channel.write_all(&crate::message::ssl_request()).await?;
    match channel.read_ssl_answer().await? {
        b'S' => {}
        b'N' if options.ssl_mode == SslMode::Prefer => return Ok(()),
        b'N' => return Err(DbError::connection("TLS is required, and the PostgreSQL server doesn't offer it")),
        _ => return Err(broken("the PostgreSQL server answered SSLRequest with neither S nor N")),
    }
    let anchors = match &options.ssl_root_cert {
        Some(path) => TrustAnchors::from_pem_file(path),
        None => TrustAnchors::system(),
    };
    let anchors = anchors.map_err(|e| DbError::connection(&format!("cannot read the certificates to trust: {}", e)))?;
    if anchors.is_empty() {
        return Err(DbError::connection("no certificate to trust was read"));
    }
    let config = TlsConfig::new(&options.host, Arc::new(anchors)).verify_host_name(options.ssl_mode != SslMode::VerifyCa);
    channel.start_tls(&config).await
}

async fn send(channel: &mut Channel, write: impl FnOnce(&mut Writer) -> Result<(), DbError>) -> Result<(), DbError> {
    let mut out = Writer::new();
    write(&mut out)?;
    channel.write_all(out.bytes()).await
}

/// The authentication exchange, up to AuthenticationOk.
async fn authenticate(channel: &mut Channel, options: &PostgresOptions) -> Result<(), DbError> {
    let mut scram: Option<Scram> = None;
    let mut verified = false;
    loop {
        let message = channel.read_message().await?;
        match message.kind {
            b'R' => {}
            b'E' => return Err(server_error(&message.body)),
            b'N' => continue,
            _ => return Err(broken("the PostgreSQL server sent something else than an authentication request")),
        }
        let mut fields = Fields::new(&message.body);
        match fields.i32()? {
            0 => {
                // A server that started SCRAM has to prove that it knows the password before it may let us in.
                if matches!(&scram, Some(exchange) if exchange.has_proved()) && !verified {
                    return Err(DbError::connection("the PostgreSQL server ended SCRAM without proving that it knows the password"));
                }
                return Ok(());
            }
            3 => {
                if !channel.is_tls() {
                    return Err(DbError::connection(
                        "the PostgreSQL server asks for the password in clear, which is sent only over TLS; use scram-sha-256 or sslmode",
                    ));
                }
                send(channel, |out| out.password(&options.password)).await?;
            }
            5 => {
                return Err(DbError::connection(
                    "the PostgreSQL server asks for md5 authentication, which this driver doesn't support; use scram-sha-256",
                ))
            }
            10 => {
                let mut offered = Vec::new();
                loop {
                    let name = fields.c_string()?;
                    if name.is_empty() {
                        break;
                    }
                    offered.push(String::from_utf8_lossy(name).to_string());
                }
                if !offered.iter().any(|name| name == scram::MECHANISM) {
                    return Err(DbError::connection(&format!("the PostgreSQL server offers no SASL mechanism this driver knows: {}", offered.join(", "))));
                }
                let exchange = Scram::new("", &options.password, &scram::random_nonce()?);
                send(channel, |out| out.sasl_initial(scram::MECHANISM, exchange.client_first().as_bytes())).await?;
                scram = Some(exchange);
            }
            11 => {
                let exchange = match scram.as_mut() {
                    Some(exchange) => exchange,
                    None => return Err(broken("the PostgreSQL server continued a SASL exchange that hadn't started")),
                };
                let answer = exchange.client_final(fields.rest())?;
                send(channel, |out| out.sasl_response(answer.as_bytes())).await?;
            }
            12 => {
                match &scram {
                    Some(exchange) => exchange.verify(fields.rest())?,
                    None => return Err(broken("the PostgreSQL server ended a SASL exchange that hadn't started")),
                }
                verified = true;
            }
            other => return Err(DbError::connection(&format!("the PostgreSQL server asks for an authentication method this driver doesn't support ({})", other))),
        }
    }
}

impl Session {
    /// Connects and logs in, holding each wait on the way to `limit`: on `reactor` if there is one, and otherwise inside the
    /// call, so that this and every other future of the session is ready at its first poll.
    pub(crate) async fn open(reactor: Option<&Reactor>, options: &PostgresOptions, limit: Limit) -> Result<Session, DbError> {
        let mut channel = Channel::new(Wire::connect(reactor, "PostgreSQL", &options.host, options.port, limit).await?);
        negotiate_tls(&mut channel, options).await?;

        let mut parameters = vec![("user", options.user.as_str()), ("client_encoding", "UTF8")];
        if let Some(database) = &options.database {
            parameters.push(("database", database.as_str()));
        }
        parameters.push(("application_name", options.application_name.as_str()));
        send(&mut channel, |out| out.startup(&parameters)).await?;
        authenticate(&mut channel, options).await?;

        let mut session = Session {
            channel,
            statements: Statements::new(options.statement_cache),
            status: b'I',
            server_version: String::new(),
            to_close: Vec::new(),
            fetch: match options.fetch_size {
                Some(rows) if rows > 0 => Fetch::Cursor(rows),
                _ => Fetch::Stream,
            },
            rewrites_inserts: options.rewrite_batched_inserts,
            limit: options.read_timeout.map(Limit::ReadTimeout),
        };
        // ParameterStatus and BackendKeyData, then ReadyForQuery.
        let outcome = session.read_round(&mut Discard).await?;
        if let Some(error) = outcome.error {
            return Err(error);
        }
        session.channel.set_limit(session.limit);
        Ok(session)
    }

    pub(crate) fn server_version(&self) -> &str {
        &self.server_version
    }

    pub(crate) fn tls_cipher_suite(&self) -> Option<&'static str> {
        self.channel.tls_cipher_suite()
    }

    pub(crate) fn cached_statements(&self) -> usize {
        self.statements.by_sql.len()
    }

    fn handle_parameter(&mut self, body: &[u8]) {
        let mut fields = Fields::new(body);
        if let (Ok(name), Ok(value)) = (fields.c_string(), fields.c_string()) {
            if name == b"server_version" {
                self.server_version = String::from_utf8_lossy(value).to_string();
            }
        }
    }

    /// Reads messages into `outcome`, giving rows to `sink`, until `until` says. A fatal error, or a message the
    /// protocol doesn't allow, returns at once as an `Err`, since nothing in step follows it; other errors go into
    /// `outcome.error`, the first of them kept.
    async fn read<S: Rows>(&mut self, outcome: &mut Outcome, sink: &mut S, until: Until) -> Result<(), DbError> {
        loop {
            let Message { kind, body } = self.channel.read_message().await?;
            match kind {
                b'1' => outcome.parsed = true,
                b'2' | b'3' | b'n' | b'K' | b'N' | b'A' => {}
                b'S' => self.handle_parameter(&body),
                b'T' => {
                    let (names, types) = row_description(&body)?;
                    outcome.columns = Some(Arc::new(names));
                    outcome.types = types;
                }
                // Rows that no RowDescription announced, such as a SELECT's in a batch, have nowhere to go.
                b'D' => {
                    if let Some(names) = &outcome.columns {
                        let values = data_row(&body, &outcome.types)?;
                        if outcome.error.is_none() {
                            sink.take(names, values);
                        }
                    }
                }
                b'C' => {
                    outcome.tag = Fields::new(&body).c_string()?.to_vec();
                    outcome.counted = outcome.counted.saturating_add(sql::rows_of_tag(&outcome.tag));
                    outcome.completes += 1;
                    outcome.suspended = false;
                    match until {
                        Until::ExecuteEnds => return Ok(()),
                        Until::Completes(count) if outcome.completes >= count => return Ok(()),
                        _ => {}
                    }
                }
                b's' | b'I' => {
                    outcome.suspended = kind == b's';
                    if until == Until::ExecuteEnds {
                        return Ok(());
                    }
                }
                b'E' => {
                    if is_fatal(&body) {
                        return Err(server_error(&body));
                    }
                    if outcome.error.is_none() {
                        outcome.error = Some(server_error(&body));
                    }
                    // After a Flush, nothing follows an error until the Sync that the caller sends.
                    if until != Until::Ready {
                        return Ok(());
                    }
                }
                // COPY FROM STDIN waits for data; refuse it, and the server answers with an error. While it waits it
                // drops a Sync, so in the extended protocol a COPY goes with Flush, and its Sync after this.
                b'G' => send(&mut self.channel, |out| out.copy_fail("COPY FROM STDIN is not supported")).await?,
                // COPY TO STDOUT's data has nowhere to go.
                b'H' | b'd' | b'c' | b'W' => {}
                b'Z' => {
                    self.status = *body.first().unwrap_or(&b'I');
                    return Ok(());
                }
                _ => return Err(broken(&format!("the PostgreSQL server sent an unexpected message ({})", kind as char))),
            }
        }
    }

    /// Reads up to ReadyForQuery.
    async fn read_round<S: Rows>(&mut self, sink: &mut S) -> Result<Outcome, DbError> {
        let mut outcome = Outcome::default();
        self.read(&mut outcome, sink, Until::Ready).await?;
        Ok(outcome)
    }

    /// Ends an extended query that Flush left open: Sync, and its answers up to ReadyForQuery.
    async fn sync(&mut self, outcome: &mut Outcome) -> Result<(), DbError> {
        send(&mut self.channel, |out| out.sync()).await?;
        self.read(outcome, &mut Discard, Until::Ready).await
    }

    /// The name to bind `text` to, whether Parse has to come first, and the name that the cache gave up for it; the
    /// unnamed statement when the cache is off.
    fn statement_for(&mut self, text: &str) -> (String, bool, Option<String>) {
        match self.statements.get(text) {
            Some(name) => (name, false, None),
            None if self.statements.capacity == 0 => (String::new(), true, None),
            None => {
                let (name, evicted) = self.statements.keep(text);
                (name, true, evicted)
            }
        }
    }

    /// Starts an extended query in `out`: Close for what the cache gave up, then Parse if the statement is new.
    /// Returns the statement's name, whether it is new, and the names to close if nothing goes out after all.
    fn begin_query(&mut self, out: &mut Writer, text: &str) -> Result<(String, bool, Vec<String>), DbError> {
        let mut closes = std::mem::take(&mut self.to_close);
        let (name, is_new, evicted) = self.statement_for(text);
        closes.extend(evicted);
        let written = (|| {
            for name in &closes {
                out.close_statement(name)?;
            }
            if is_new {
                out.parse(&name, text)?;
            }
            Ok(())
        })();
        if let Err(error) = written {
            self.abandon(text, &name, is_new, closes);
            return Err(error);
        }
        Ok((name, is_new, closes))
    }

    /// Undoes `begin_query` when its messages never went out: the closes wait for the next round, and a new
    /// statement isn't kept.
    fn abandon(&mut self, text: &str, name: &str, is_new: bool, closes: Vec<String>) {
        self.to_close.extend(closes);
        if is_new && !name.is_empty() {
            self.statements.forget(text);
        }
    }

    /// After a round, forgets a new statement that the server didn't parse.
    fn settle(&mut self, text: &str, name: &str, is_new: bool, outcome: &Outcome) {
        if is_new && !name.is_empty() && !outcome.parsed {
            self.statements.forget(text);
        }
    }

    /// Whether a round that used a kept statement failed because the statement is gone or out of date; then it is
    /// forgotten, and the caller may run the round again if no transaction was aborted by the failure.
    fn lost_statement(&mut self, text: &str, name: &str, is_new: bool, outcome: &Outcome) -> bool {
        let state = match &outcome.error {
            Some(error) if !is_new => error.sql_state().unwrap_or(""),
            _ => return false,
        };
        if state != NO_SUCH_STATEMENT && state != FEATURE_NOT_SUPPORTED {
            return false;
        }
        self.statements.forget(text);
        if state == FEATURE_NOT_SUPPORTED {
            self.to_close.push(String::from(name));
        }
        self.status == b'I'
    }

    /// `sql` with its `?` numbered, after checking that `params` has one value for each.
    fn numbered(sql: &str, params: usize) -> Result<String, DbError> {
        let (text, count) = sql::number_placeholders(sql);
        // SQL written with PostgreSQL's own `$1` has no `?`, and the server counts its parameters.
        if count > 0 && count != params {
            return Err(DbError::statement(&format!("the statement has {} parameters, but {} were given", count, params)));
        }
        Ok(text)
    }

    /// One statement with `?` placeholders, in one round trip: Parse if the statement isn't kept, Bind, Describe,
    /// Execute and Sync. Its rows go to `sink`; with `fetch_rows`, Execute asks for that many at a time, with Flush in
    /// place of Sync until the last, so that the portal stays open between them. A COPY goes with Flush too, and Sync
    /// once it has ended: the server drops a Sync that comes while it waits for a COPY's data.
    async fn run<S: Rows>(&mut self, sql: &str, params: &[Value], fetch_rows: u32, sink: &mut S) -> Result<Outcome, DbError> {
        let text = Session::numbered(sql, params.len())?;
        let mut outcome = self.run_once(&text, params, fetch_rows, sink).await?;
        if outcome.1 {
            // The kept statement was lost before any row: parse it again.
            outcome = self.run_once(&text, params, fetch_rows, sink).await?;
        }
        match outcome.0.error.take() {
            Some(error) => Err(error),
            None => Ok(outcome.0),
        }
    }

    /// `run` without the retry; says whether to retry.
    async fn run_once<S: Rows>(&mut self, text: &str, params: &[Value], fetch_rows: u32, sink: &mut S) -> Result<(Outcome, bool), DbError> {
        let flushes = fetch_rows > 0 || sql::is_copy(text);
        let mut out = Writer::new();
        let (name, is_new, closes) = self.begin_query(&mut out, text)?;
        let written = (|| {
            out.bind(&name, params)?;
            out.describe_portal()?;
            out.execute(fetch_rows)?;
            if flushes { out.flush() } else { out.sync() }
        })();
        if let Err(error) = written {
            self.abandon(text, &name, is_new, closes);
            return Err(error);
        }
        self.channel.write_all(out.bytes()).await?;
        let mut outcome = Outcome::default();
        if !flushes {
            self.read(&mut outcome, sink, Until::Ready).await?;
        } else {
            self.read(&mut outcome, sink, Until::ExecuteEnds).await?;
            while outcome.suspended && outcome.error.is_none() && !sink.has_failed() {
                send(&mut self.channel, |out| {
                    out.execute(fetch_rows)?;
                    out.flush()
                })
                .await?;
                self.read(&mut outcome, sink, Until::ExecuteEnds).await?;
            }
            // Sync closes the portal, with any rows left in it, outside a transaction.
            self.sync(&mut outcome).await?;
        }
        self.settle(text, &name, is_new, &outcome);
        let retry = self.lost_statement(text, &name, is_new, &outcome);
        Ok((outcome, retry))
    }

    /// A batch of runs, each a numbered statement and its parameters: Parse once for each statement that isn't kept,
    /// then Bind and Execute for each run, a chunk at a time with Flush between, and one Sync at the end. The server
    /// runs them all in one implicit transaction, and after an error skips the rest up to the Sync. Says whether to
    /// run the batch again, because a kept statement was lost before anything was committed.
    async fn run_batch(&mut self, runs: &[(&str, &[Value])]) -> Result<(Outcome, bool), DbError> {
        let mut distinct: Vec<&str> = Vec::new();
        for (text, _) in runs {
            if !distinct.contains(text) {
                distinct.push(text);
            }
        }
        // Each statement keeps its name for the whole pipeline only if the cache holds them all at once; otherwise the
        // unnamed statement is parsed again whenever the text changes.
        let named = self.statements.capacity >= distinct.len();
        // A COPY's runs go one at a time: a server that waits for a COPY's data ends the session at a Bind.
        let chunk = if distinct.iter().any(|text| sql::is_copy(text)) { 1 } else { BATCH_CHUNK };
        let mut closes = std::mem::take(&mut self.to_close);
        let mut statements: Vec<(&str, String, bool)> = Vec::new();
        if named {
            for text in &distinct {
                let (name, is_new, evicted) = self.statement_for(text);
                closes.extend(evicted);
                statements.push((text, name, is_new));
            }
        }
        let mut out = Writer::new();
        let mut outcome = Outcome::default();
        let mut parsed: Vec<&str> = Vec::new();
        let mut last_unnamed: Option<&str> = None;
        let mut sent_any = false;
        let mut start = 0;
        let mut write_error = None;
        for name in &closes {
            if let Err(error) = out.close_statement(name) {
                write_error = Some(error);
            }
        }
        while start < runs.len() && write_error.is_none() {
            let mut end = start;
            let mut written = Ok(());
            while end < runs.len() && end - start < chunk && out.bytes().len() < BATCH_BYTES {
                let (text, params) = runs[end];
                written = (|| {
                    let name = if named {
                        let (_, name, is_new) = match statements.iter().find(|(kept, _, _)| *kept == text) {
                            Some(statement) => statement,
                            None => return Err(DbError::statement("a run of the batch has no statement")),
                        };
                        if *is_new && !parsed.contains(&text) {
                            out.parse(name, text)?;
                            parsed.push(text);
                        }
                        name.as_str()
                    } else {
                        if last_unnamed != Some(text) {
                            out.parse("", text)?;
                            last_unnamed = Some(text);
                        }
                        ""
                    };
                    out.bind(name, params)?;
                    out.execute(0)
                })();
                if written.is_err() {
                    break;
                }
                end += 1;
            }
            if let Err(error) = written.and_then(|_| out.flush()) {
                write_error = Some(error);
                break;
            }
            self.channel.write_all(out.bytes()).await?;
            sent_any = true;
            out = Writer::new();
            let expected = outcome.completes + (end - start);
            self.read(&mut outcome, &mut Discard, Until::Completes(expected)).await?;
            if outcome.error.is_some() {
                break;
            }
            start = end;
        }
        if let Some(error) = write_error {
            if !sent_any {
                // Nothing went out: the closes wait for the next round, and no new statement is kept.
                self.to_close.extend(closes);
                for (text, name, is_new) in &statements {
                    self.settle_failed(text, name, *is_new);
                }
                return Err(error);
            }
            outcome.error.get_or_insert(error);
        }
        if outcome.error.is_some() {
            // The statements parsed in this pipeline may or may not exist now; close them, which is no error if they
            // don't, and keep none.
            for (text, name, is_new) in &statements {
                self.settle_failed(text, name, *is_new);
            }
        }
        self.sync(&mut outcome).await?;
        let mut retry = false;
        for (text, name, is_new) in &statements {
            if self.lost_statement(text, name, *is_new, &outcome) {
                retry = true;
            }
        }
        Ok((outcome, retry))
    }

    /// Forgets a statement that a failed batch parsed, and has the next round close it on the server.
    fn settle_failed(&mut self, text: &str, name: &str, is_new: bool) {
        if is_new && !name.is_empty() {
            self.statements.forget(text);
            self.to_close.push(String::from(name));
        }
    }

    /// What the server's function says of the lock `name`.
    async fn ask_about_lock(&mut self, sql: &str, name: &str) -> Result<bool, DbError> {
        match self.query(sql, &[Value::Int(lock_key(name))]).await?.first() {
            Some(row) => row.get_at(0),
            None => Err(DbError::statement(&format!("the PostgreSQL server said nothing of the lock {}", name))),
        }
    }

    // What a connection does, by the names of `keratine_db::Connection`'s methods.

    pub(crate) async fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        let outcome = self.run(sql, params, 0, &mut Discard).await?;
        Ok(sql::rows_of_tag(&outcome.tag))
    }

    /// PostgreSQL's BEGIN takes the options as standard SQL writes them, as `BEGIN ISOLATION LEVEL SERIALIZABLE READ
    /// ONLY`, and the server refuses changes in a read-only transaction (SQLSTATE 25006).
    /// COMMIT, ROLLBACK and the savepoints are the trait's own, each one simple query.
    pub(crate) async fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        self.execute_batch(&options.begin_sql()).await
    }

    /// PostgreSQL answers the COMMIT of a transaction that an error aborted with ROLLBACK, and no error, so a closure
    /// that swallowed the error would be told that its changes were kept. That is an error here, as it is in
    /// PostgreSQL's JDBC driver (`raiseExceptionOnSilentRollback`).
    pub(crate) async fn commit(&mut self) -> Result<(), DbError> {
        let aborted = self.status == b'E';
        self.execute_batch("COMMIT").await?;
        if aborted {
            return Err(DbError::with_sql_state(ErrorKind::Statement, "25P02", "the transaction had failed at an earlier statement, so its COMMIT rolled it back"));
        }
        Ok(())
    }

    /// The status in the last ReadyForQuery, which ends every round, one that failed too.
    pub(crate) fn in_transaction(&self) -> bool {
        self.status != b'I'
    }

    /// A session's advisory lock, asked for with no wait; its key is the database's own, and no COMMIT or ROLLBACK ends it.
    /// It takes one session for the connection, so not a proxy that gives each transaction another one.
    pub(crate) async fn lock(&mut self, name: &str) -> Result<Lock, DbError> {
        Ok(if self.ask_about_lock("SELECT pg_try_advisory_lock(?)", name).await? { Lock::Held } else { Lock::Busy })
    }

    pub(crate) async fn unlock(&mut self, name: &str) -> Result<(), DbError> {
        if self.ask_about_lock("SELECT pg_advisory_unlock(?)", name).await? {
            return Ok(());
        }
        Err(DbError::statement(&format!("this PostgreSQL session no longer held the lock {}", name)))
    }

    pub(crate) async fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        let mut sink = Keep { rows: Vec::new() };
        self.run(sql, params, 0, &mut sink).await?;
        Ok(sink.rows)
    }

    /// `Fetch::Stream` reads the result a row at a time as the server sends it; `Fetch::Cursor` has Execute stop
    /// every so many rows, and asks for the next ones only once those are read, as PostgreSQL's JDBC driver does with
    /// a fetch size, but outside a transaction too.
    pub(crate) async fn query_each<F>(&mut self, sql: &str, params: &[Value], fetch: Fetch, each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        let fetch = if fetch == Fetch::Configured { self.fetch } else { fetch };
        let rows = match fetch {
            Fetch::Cursor(rows) => rows,
            _ => 0,
        };
        let mut sink = Each { each, count: 0, failed: None };
        self.run(sql, params, rows, &mut sink).await?;
        match sink.failed {
            Some(error) => Err(error),
            None => Ok(sink.count),
        }
    }

    /// The whole batch goes in one round trip for each thousand rows, under one Sync, so outside a transaction it is
    /// all or nothing: an error rolls back the rows before it too.
    pub(crate) async fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        if batch.is_empty() {
            return Ok(0);
        }
        let (text, count) = sql::number_placeholders(sql);
        if count > 0 {
            if let Some(params) = batch.iter().find(|params| params.len() != count) {
                return Err(DbError::statement(&format!("the statement has {} parameters, but {} were given", count, params.len())));
            }
        }
        // With rewrite_batched_inserts, an INSERT of one row goes as statements of many rows.
        let shape = if self.rewrites_inserts && count > 0 && batch.len() > 1 { sql::row_insert(sql) } else { None };
        let mut texts: Vec<(usize, String)> = Vec::new();
        let mut flat: Vec<(usize, Vec<Value>)> = Vec::new();
        if let Some(shape) = shape.filter(|shape| shape.params == count) {
            let mut start = 0;
            for size in sql::rewritten_sizes(batch.len(), count, MAX_REWRITTEN_ROWS) {
                if !texts.iter().any(|(rows, _)| *rows == size) {
                    texts.push((size, sql::number_placeholders(&shape.with_rows(size)).0));
                }
                let mut params = Vec::with_capacity(size * count);
                for row in &batch[start..start + size] {
                    params.extend(row.iter().cloned());
                }
                flat.push((size, params));
                start += size;
            }
        }
        let runs: Vec<(&str, &[Value])> = if flat.is_empty() {
            batch.iter().map(|params| (text.as_str(), params.as_slice())).collect()
        } else {
            flat.iter()
                .map(|(size, params)| {
                    let text = texts.iter().find(|(rows, _)| rows == size).map(|(_, text)| text.as_str()).unwrap_or("");
                    (text, params.as_slice())
                })
                .collect()
        };
        let (mut outcome, retry) = self.run_batch(&runs).await?;
        if retry {
            outcome = self.run_batch(&runs).await?.0;
        }
        match outcome.error {
            Some(error) => Err(error),
            None => Ok(outcome.counted),
        }
    }

    /// The script goes over the simple protocol, which runs every statement in it, in one implicit transaction unless
    /// it has its own BEGIN and COMMIT.
    pub(crate) async fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        let mut out = Writer::new();
        for name in std::mem::take(&mut self.to_close) {
            out.close_statement(&name)?;
        }
        if !out.is_empty() {
            out.sync()?;
            self.channel.write_all(out.bytes()).await?;
            self.read_round(&mut Discard).await?;
        }
        send(&mut self.channel, |out| out.query(sql)).await?;
        match self.read_round(&mut Discard).await?.error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// PostgreSQL has no generated id to report after an INSERT, so the statement asks for the column with
    /// `RETURNING`, as PostgreSQL's JDBC driver does for generated keys, and one with a `RETURNING` of its own returns
    /// it after its own columns, so the key is the last. If the key's type is no integer, the server refuses the
    /// statement before it runs (#128).
    pub(crate) async fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        let rows = match self.query(&sql::with_returning(sql, &sql::integer_column(key)), params).await {
            // The types' names are the server's, and the rest of its message is in its language.
            Err(error) if error.sql_state() == Some(UNDEFINED_FUNCTION) && error.message().contains(" & bigint") => {
                let message = format!("no row was added or changed: insert can't give {} as an integer: {}", key, error.message());
                return Err(DbError::with_sql_state(error.kind(), UNDEFINED_FUNCTION, &message));
            }
            ran => ran?,
        };
        match rows.first().map(|row| row.get_at::<i64>(row.len().saturating_sub(1))) {
            Some(Ok(id)) => Ok(id),
            Some(Err(_)) => Err(DbError::statement(&format!("the row's {} is NULL, not an integer", key))),
            None => Err(DbError::statement("the INSERT added no row")),
        }
    }

    /// Sync alone is answered by ReadyForQuery, a round trip that runs nothing.
    pub(crate) async fn ping(&mut self) -> Result<(), DbError> {
        send(&mut self.channel, |out| out.sync()).await?;
        match self.read_round(&mut Discard).await?.error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// `ping` with a limit of its own for each wait, to write and to read, after which the statements have theirs again.
    pub(crate) async fn ping_within(&mut self, limit: Limit) -> Result<(), DbError> {
        self.channel.set_limit(Some(limit));
        let answered = self.ping().await;
        self.channel.set_limit(self.limit);
        answered
    }
}

impl Drop for Session {
    /// Terminate, unless a part of an earlier message may have gone out before it, as after a write that was dropped.
    fn drop(&mut self) {
        let mut out = Writer::new();
        if out.terminate().is_ok() {
            self.channel.goodbye(out.bytes());
        }
    }
}
