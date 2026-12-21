use kera_otlp::{Histogram, Metric, MetricData, Number, NumberPoint, Value, DURATION_BOUNDS};
use keratine_db::{DbTarget, PoolView};

/// One histogram, for one set of attributes.
struct Series {
    attributes: Vec<(String, Value)>,
    histogram: Histogram,
}

fn record(list: &mut Vec<Series>, attributes: Vec<(String, Value)>, seconds: f64) {
    for series in list.iter_mut() {
        if series.attributes == attributes {
            series.histogram.record(seconds);
            return;
        }
    }
    let mut histogram = Histogram::new(&DURATION_BOUNDS);
    histogram.record(seconds);
    list.push(Series { attributes, histogram });
}

fn histogram(name: &str, description: &str, list: &[Series], start: u64, now: u64) -> Option<Metric> {
    if list.is_empty() {
        return None;
    }
    let points = list.iter().map(|series: &Series| series.histogram.point(&series.attributes, start, now)).collect();
    Some(Metric::new(name, description, "s", MetricData::Histogram(points)))
}

/// A pool's name for `db.client.connection.pool.name`: what it connects to, as a URL without the user.
pub(crate) fn pool_name(target: &DbTarget) -> String {
    let namespace = target.namespace.as_deref().unwrap_or("");
    match &target.host {
        Some(host) => format!("{}://{}:{}/{}", target.system, host, target.port.unwrap_or(0), namespace),
        None if !namespace.is_empty() => format!("{}:{}", target.system, namespace),
        None => target.system.clone(),
    }
}

/// What the metrics are made from, between two exports: the durations seen so far, and the pools to read.
pub(crate) struct MetricState {
    /// When counting began, the start of every cumulative point.
    start: u64,
    requests: Vec<Series>,
    statements: Vec<Series>,
    pools: Vec<PoolView>,
}

impl MetricState {
    pub(crate) fn new(start: u64) -> MetricState {
        MetricState { start, requests: Vec::new(), statements: Vec::new(), pools: Vec::new() }
    }

    pub(crate) fn request(&mut self, attributes: Vec<(String, Value)>, seconds: f64) {
        record(&mut self.requests, attributes, seconds);
    }

    pub(crate) fn statement(&mut self, attributes: Vec<(String, Value)>, seconds: f64) {
        record(&mut self.statements, attributes, seconds);
    }

    pub(crate) fn pool(&mut self, pool: PoolView) {
        self.pools.push(pool);
    }

    /// The metrics as they stand at `now`.
    pub(crate) fn collect(&self, now: u64) -> Vec<Metric> {
        let mut out = Vec::new();
        out.extend(histogram("http.server.request.duration", "Duration of HTTP server requests.", &self.requests, self.start, now));
        out.extend(histogram("db.client.operation.duration", "Duration of database client operations.", &self.statements, self.start, now));
        if self.pools.is_empty() {
            return out;
        }
        let mut counts = Vec::new();
        let mut maxima = Vec::new();
        let mut pending = Vec::new();
        for pool in &self.pools {
            let state = pool.state();
            let name = (String::from("db.client.connection.pool.name"), Value::from(pool_name(pool.target())));
            let point = |attributes: Vec<(String, Value)>, value: usize| NumberPoint {
                attributes,
                start_unix_nano: self.start,
                time_unix_nano: now,
                value: Number::Int(value.min(i64::MAX as usize) as i64),
            };
            for (label, value) in [("used", state.used), ("idle", state.idle)] {
                counts.push(point(vec![name.clone(), (String::from("db.client.connection.state"), Value::from(label))], value));
            }
            maxima.push(point(vec![name.clone()], state.max));
            pending.push(point(vec![name], state.waiting));
        }
        let sum = |points: Vec<NumberPoint>| MetricData::Sum { points, monotonic: false };
        out.push(Metric::new("db.client.connection.count", "The connections that are used or idle.", "{connection}", sum(counts)));
        out.push(Metric::new("db.client.connection.max", "The most connections the pool opens.", "{connection}", sum(maxima)));
        out.push(Metric::new(
            "db.client.connection.pending_requests",
            "The callers waiting for a connection.",
            "{request}",
            sum(pending),
        ));
        out
    }
}
