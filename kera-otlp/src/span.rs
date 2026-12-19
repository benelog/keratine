use crate::{SpanContext, SpanId};

/// An attribute's value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
    Double(f64),
}

impl From<&str> for Value {
    fn from(text: &str) -> Value {
        Value::Str(text.to_string())
    }
}

impl From<String> for Value {
    fn from(text: String) -> Value {
        Value::Str(text)
    }
}

impl From<i64> for Value {
    fn from(number: i64) -> Value {
        Value::Int(number)
    }
}

impl From<u16> for Value {
    fn from(number: u16) -> Value {
        Value::Int(number as i64)
    }
}

impl From<bool> for Value {
    fn from(flag: bool) -> Value {
        Value::Bool(flag)
    }
}

impl From<f64> for Value {
    fn from(number: f64) -> Value {
        Value::Double(number)
    }
}

/// What part a span plays, as OTLP numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanKind {
    Internal,
    Server,
    Client,
    Producer,
    Consumer,
}

impl SpanKind {
    pub fn code(self) -> i64 {
        match self {
            SpanKind::Internal => 1,
            SpanKind::Server => 2,
            SpanKind::Client => 3,
            SpanKind::Producer => 4,
            SpanKind::Consumer => 5,
        }
    }
}

/// Whether the work failed. OpenTelemetry leaves a span that didn't fail `Unset`, not `Ok`.
#[derive(Clone, Debug, PartialEq)]
pub enum SpanStatus {
    Unset,
    Ok,
    Error(String),
}

/// Something that happened at one moment in a span, such as an exception.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub name: String,
    pub time_unix_nano: u64,
    pub attributes: Vec<(String, Value)>,
}

/// One finished piece of work.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub context: SpanContext,
    pub parent: Option<SpanId>,
    pub name: String,
    pub kind: SpanKind,
    pub start_unix_nano: u64,
    pub end_unix_nano: u64,
    pub attributes: Vec<(String, Value)>,
    pub events: Vec<Event>,
    pub status: SpanStatus,
}

impl Span {
    pub fn new(context: SpanContext, parent: Option<SpanId>, name: &str, kind: SpanKind, start_unix_nano: u64, end_unix_nano: u64) -> Span {
        Span {
            context,
            parent,
            name: name.to_string(),
            kind,
            start_unix_nano,
            end_unix_nano: end_unix_nano.max(start_unix_nano),
            attributes: Vec::new(),
            events: Vec::new(),
            status: SpanStatus::Unset,
        }
    }

    /// Sets an attribute, replacing one of the same key.
    pub fn set<V: Into<Value>>(&mut self, key: &str, value: V) -> &mut Span {
        let value = value.into();
        for entry in self.attributes.iter_mut() {
            if entry.0 == key {
                entry.1 = value;
                return self;
            }
        }
        self.attributes.push((key.to_string(), value));
        self
    }

    pub fn attribute(&self, key: &str) -> Option<&Value> {
        for (name, value) in &self.attributes {
            if name == key {
                return Some(value);
            }
        }
        None
    }

    /// Marks the span failed, with an `exception` event as OpenTelemetry's conventions record one.
    pub fn fail(&mut self, kind: &str, message: &str) -> &mut Span {
        self.status = SpanStatus::Error(message.to_string());
        self.events.push(Event {
            name: "exception".to_string(),
            time_unix_nano: self.end_unix_nano,
            attributes: vec![
                ("exception.type".to_string(), Value::from(kind)),
                ("exception.message".to_string(), Value::from(message)),
            ],
        });
        self
    }
}

/// What made the spans: the service, as OpenTelemetry's resource attributes describe it.
#[derive(Clone, Debug, PartialEq)]
pub struct Resource {
    pub attributes: Vec<(String, Value)>,
}

impl Resource {
    /// A service named `name`, with the SDK's attributes that collectors expect.
    pub fn service(name: &str) -> Resource {
        Resource {
            attributes: vec![
                ("service.name".to_string(), Value::from(name)),
                ("telemetry.sdk.name".to_string(), Value::from("kera-otlp")),
                ("telemetry.sdk.language".to_string(), Value::from("rattle")),
                ("process.pid".to_string(), Value::Int(std::process::id() as i64)),
            ],
        }
    }

    pub fn with<V: Into<Value>>(mut self, key: &str, value: V) -> Resource {
        self.attributes.push((key.to_string(), value.into()));
        self
    }
}

/// The library that made the spans.
#[derive(Clone, Debug, PartialEq)]
pub struct Scope {
    pub name: String,
    pub version: String,
}

impl Scope {
    pub fn new(name: &str, version: &str) -> Scope {
        Scope { name: name.to_string(), version: version.to_string() }
    }
}
