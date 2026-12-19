use kera_json::Json;

use crate::encode::attributes;
use crate::{Resource, Scope, Value};

/// A data point's number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    Int(i64),
    Double(f64),
}

/// One value of a gauge or a sum, for one set of attributes.
#[derive(Clone, Debug, PartialEq)]
pub struct NumberPoint {
    pub attributes: Vec<(String, Value)>,
    /// When a cumulative sum began counting; a gauge's is ignored.
    pub start_unix_nano: u64,
    pub time_unix_nano: u64,
    pub value: Number,
}

/// A histogram's buckets for one set of attributes, counted since `start_unix_nano`.
#[derive(Clone, Debug, PartialEq)]
pub struct HistogramPoint {
    pub attributes: Vec<(String, Value)>,
    pub start_unix_nano: u64,
    pub time_unix_nano: u64,
    pub count: u64,
    pub sum: f64,
    /// The buckets' upper bounds, inclusive; `bucket_counts` has one more entry, for the values above the last.
    pub bounds: Vec<f64>,
    pub bucket_counts: Vec<u64>,
    pub min: f64,
    pub max: f64,
}

/// What a metric's points are. Sums and histograms are cumulative: each point counts from its start.
#[derive(Clone, Debug, PartialEq)]
pub enum MetricData {
    Gauge(Vec<NumberPoint>),
    /// `monotonic` for a counter that only rises; an up-down counter, such as connections in use, is not.
    Sum { points: Vec<NumberPoint>, monotonic: bool },
    Histogram(Vec<HistogramPoint>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Metric {
    pub name: String,
    pub description: String,
    /// UCUM, as OpenTelemetry writes units: `s`, `{connection}`, `By`.
    pub unit: String,
    pub data: MetricData,
}

impl Metric {
    pub fn new(name: &str, description: &str, unit: &str, data: MetricData) -> Metric {
        Metric { name: name.to_string(), description: description.to_string(), unit: unit.to_string(), data }
    }
}

/// Counts values into buckets, as a histogram point reports them.
#[derive(Clone, Debug, PartialEq)]
pub struct Histogram {
    bounds: Vec<f64>,
    bucket_counts: Vec<u64>,
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
}

/// The bounds that OpenTelemetry's HTTP and database conventions advise for durations in seconds.
pub const DURATION_BOUNDS: [f64; 14] = [0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0];

impl Histogram {
    /// An empty histogram over `bounds`, which rise.
    pub fn new(bounds: &[f64]) -> Histogram {
        Histogram { bounds: bounds.to_vec(), bucket_counts: vec![0; bounds.len() + 1], count: 0, sum: 0.0, min: 0.0, max: 0.0 }
    }

    /// Counts `value` into the first bucket whose bound it doesn't pass. A value that isn't a number is ignored.
    pub fn record(&mut self, value: f64) {
        if value.is_nan() {
            return;
        }
        let mut bucket = self.bounds.len();
        for (i, bound) in self.bounds.iter().enumerate() {
            if value <= *bound {
                bucket = i;
                break;
            }
        }
        if let Some(slot) = self.bucket_counts.get_mut(bucket) {
            *slot = slot.saturating_add(1);
        }
        if self.count == 0 {
            self.min = value;
            self.max = value;
        } else {
            self.min = self.min.min(value);
            self.max = self.max.max(value);
        }
        self.count = self.count.saturating_add(1);
        self.sum += value;
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    /// The point for `attributes`, counted from `start_unix_nano` to `time_unix_nano`.
    pub fn point(&self, attributes: &[(String, Value)], start_unix_nano: u64, time_unix_nano: u64) -> HistogramPoint {
        HistogramPoint {
            attributes: attributes.to_vec(),
            start_unix_nano,
            time_unix_nano,
            count: self.count,
            sum: self.sum,
            bounds: self.bounds.clone(),
            bucket_counts: self.bucket_counts.clone(),
            min: self.min,
            max: self.max,
        }
    }
}

const CUMULATIVE: i64 = 2;

fn number_point(point: &NumberPoint, with_start: bool) -> Json {
    let mut out = Json::object().with("attributes", attributes(&point.attributes));
    if with_start {
        out.insert("startTimeUnixNano", point.start_unix_nano.to_string());
    }
    out.insert("timeUnixNano", point.time_unix_nano.to_string());
    match point.value {
        // int64 is a string in protobuf's JSON mapping.
        Number::Int(value) => out.insert("asInt", value.to_string()),
        Number::Double(value) => out.insert("asDouble", value),
    };
    out
}

fn histogram_point(point: &HistogramPoint) -> Json {
    let mut counts = Json::array();
    for count in &point.bucket_counts {
        counts.push(count.to_string());
    }
    let mut bounds = Json::array();
    for bound in &point.bounds {
        bounds.push(*bound);
    }
    let mut out = Json::object()
        .with("attributes", attributes(&point.attributes))
        .with("startTimeUnixNano", point.start_unix_nano.to_string())
        .with("timeUnixNano", point.time_unix_nano.to_string())
        .with("count", point.count.to_string())
        .with("sum", point.sum)
        .with("bucketCounts", counts)
        .with("explicitBounds", bounds);
    if point.count > 0 {
        out.insert("min", point.min);
        out.insert("max", point.max);
    }
    out
}

fn metric(metric: &Metric) -> Json {
    let mut out = Json::object().with("name", metric.name.as_str());
    if !metric.description.is_empty() {
        out.insert("description", metric.description.as_str());
    }
    if !metric.unit.is_empty() {
        out.insert("unit", metric.unit.as_str());
    }
    match &metric.data {
        MetricData::Gauge(points) => {
            let mut list = Json::array();
            for point in points {
                list.push(number_point(point, false));
            }
            out.insert("gauge", Json::object().with("dataPoints", list));
        }
        MetricData::Sum { points, monotonic } => {
            let mut list = Json::array();
            for point in points {
                list.push(number_point(point, true));
            }
            out.insert(
                "sum",
                Json::object().with("dataPoints", list).with("aggregationTemporality", CUMULATIVE).with("isMonotonic", *monotonic),
            );
        }
        MetricData::Histogram(points) => {
            let mut list = Json::array();
            for point in points {
                list.push(histogram_point(point));
            }
            out.insert("histogram", Json::object().with("dataPoints", list).with("aggregationTemporality", CUMULATIVE));
        }
    }
    out
}

/// An `ExportMetricsServiceRequest` in OTLP's JSON form: one resource, one scope, and the metrics.
pub fn encode_metrics(resource: &Resource, scope: &Scope, metrics: &[Metric]) -> String {
    let mut list = Json::array();
    for item in metrics {
        list.push(metric(item));
    }
    let scope_metrics = Json::object()
        .with("scope", Json::object().with("name", scope.name.as_str()).with("version", scope.version.as_str()))
        .with("metrics", list);
    let resource_metrics = Json::object()
        .with("resource", Json::object().with("attributes", attributes(&resource.attributes)))
        .with("scopeMetrics", Json::array().with_item(scope_metrics));
    Json::object().with("resourceMetrics", Json::array().with_item(resource_metrics)).to_compact()
}
