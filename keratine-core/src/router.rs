use crate::{percent, HandlerResult, Method, Request};

pub(crate) type Handler = Box<dyn Fn(&Request) -> HandlerResult + Send + Sync>;

#[derive(Debug, Clone)]
enum Part {
    Literal(String),
    Param(String),
    /// `*` at the end: the rest of the path, one segment or more, as the parameter `*`.
    Rest,
}

/// A route's path: literal segments, `{name}` segments and an optional trailing `*`.
#[derive(Debug, Clone)]
pub(crate) struct PathPattern {
    parts: Vec<Part>,
}

impl PathPattern {
    /// Parses a pattern. A malformed one is a bug in the app, found when the app is built, so it panics.
    pub(crate) fn parse(pattern: &str) -> PathPattern {
        assert!(pattern.starts_with('/'), "a path pattern starts with '/': {}", pattern);
        let segments: Vec<&str> = pattern[1..].split('/').collect();
        let mut parts = Vec::with_capacity(segments.len());
        for (i, segment) in segments.iter().enumerate() {
            if *segment == "*" {
                assert!(i + 1 == segments.len(), "'*' ends a path pattern: {}", pattern);
                parts.push(Part::Rest);
            } else if segment.starts_with('{') && segment.ends_with('}') && segment.len() > 2 {
                parts.push(Part::Param(String::from(&segment[1..segment.len() - 1])));
            } else {
                assert!(!segment.contains('{') && !segment.contains('}'), "a parameter fills a whole segment: {}", pattern);
                parts.push(Part::Literal(String::from(*segment)));
            }
        }
        PathPattern { parts }
    }

    /// The parameters, if `segments` (still percent-encoded) match.
    pub(crate) fn matches(&self, segments: &[&str]) -> Option<Vec<(String, String)>> {
        let mut params = Vec::new();
        for (i, part) in self.parts.iter().enumerate() {
            match part {
                Part::Rest => {
                    if i >= segments.len() {
                        return None;
                    }
                    let rest = segments[i..].join("/");
                    params.push((String::from("*"), percent::percent_decode(&rest, false)?));
                    return Some(params);
                }
                Part::Literal(text) => {
                    if i >= segments.len() || percent::percent_decode(segments[i], false)? != *text {
                        return None;
                    }
                }
                Part::Param(name) => {
                    if i >= segments.len() || segments[i].is_empty() {
                        return None;
                    }
                    params.push((name.clone(), percent::percent_decode(segments[i], false)?));
                }
            }
        }
        if segments.len() == self.parts.len() { Some(params) } else { None }
    }

    /// How specific the pattern is, segment by segment: a literal beats a parameter, which beats `*`.
    fn rank(&self) -> Vec<u8> {
        let mut rank = Vec::with_capacity(self.parts.len());
        for part in &self.parts {
            rank.push(match part {
                Part::Literal(_) => 2,
                Part::Param(_) => 1,
                Part::Rest => 0,
            });
        }
        rank
    }
}

/// The segments of a raw path, without its leading '/'. "/" is one empty segment.
pub(crate) fn split_path(raw_path: &str) -> Vec<&str> {
    let trimmed = match raw_path.strip_prefix('/') {
        Some(rest) => rest,
        None => raw_path,
    };
    trimmed.split('/').collect()
}

struct Route {
    method: Method,
    /// The pattern as it was registered, such as `/api/todos/{id}`, for observers.
    text: String,
    pattern: PathPattern,
    rank: Vec<u8>,
    handler: Handler,
}

pub(crate) enum Lookup<'a> {
    /// The handler, the path's parameters, and the route's pattern.
    Found(&'a Handler, Vec<(String, String)>, &'a str),
    /// The path matched, but under other methods.
    WrongMethod(Vec<Method>),
    Missing,
}

#[derive(Default)]
pub(crate) struct Router {
    routes: Vec<Route>,
}

impl Router {
    pub(crate) fn add(&mut self, method: Method, pattern: &str, handler: Handler) {
        let text = String::from(pattern);
        let pattern = PathPattern::parse(pattern);
        let rank = pattern.rank();
        self.routes.push(Route { method, text, pattern, rank, handler });
    }

    /// The most specific route for the path and method; among equals, the first registered. HEAD falls back to GET.
    pub(crate) fn find(&self, method: Method, raw_path: &str) -> Lookup<'_> {
        let segments = split_path(raw_path);
        let mut best: Option<(&Route, Vec<(String, String)>, bool)> = None;
        let mut allowed: Vec<Method> = Vec::new();
        for route in &self.routes {
            let params = match route.pattern.matches(&segments) {
                Some(params) => params,
                None => continue,
            };
            let exact = route.method == method;
            if !exact && !(method == Method::Head && route.method == Method::Get) {
                if !allowed.contains(&route.method) {
                    allowed.push(route.method);
                }
                continue;
            }
            let better = match &best {
                None => true,
                Some((current, _, current_exact)) => match compare(&route.rank, &current.rank) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Equal => exact && !*current_exact,
                    std::cmp::Ordering::Less => false,
                },
            };
            if better {
                best = Some((route, params, exact));
            }
        }
        match best {
            Some((route, params, _)) => Lookup::Found(&route.handler, params, &route.text),
            None if !allowed.is_empty() => {
                if allowed.contains(&Method::Get) && !allowed.contains(&Method::Head) {
                    allowed.push(Method::Head);
                }
                Lookup::WrongMethod(allowed)
            }
            None => Lookup::Missing,
        }
    }
}

fn compare(left: &[u8], right: &[u8]) -> std::cmp::Ordering {
    let shorter = left.len().min(right.len());
    for i in 0..shorter {
        if left[i] != right[i] {
            return if left[i] > right[i] { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less };
        }
    }
    std::cmp::Ordering::Equal
}
