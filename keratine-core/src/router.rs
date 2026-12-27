use std::borrow::Cow;

use crate::later::AsyncHandler;
use crate::upload::Upload;
use crate::{percent, HandlerResult, HttpError, Method, Request};

/// What a route runs.
pub(crate) enum Handler {
    /// A handler of the whole request.
    Whole(Box<dyn Fn(&Request) -> HandlerResult + Send + Sync>),
    /// An async handler of the whole request (#205).
    Later(AsyncHandler),
    /// One of its head, which says where the body goes, and the most bytes that the body may have.
    Pieces(u64, Box<dyn Fn(&Request) -> Result<Upload, HttpError> + Send + Sync>),
}

#[derive(Debug, Clone)]
enum Part {
    Literal(String),
    Param(String),
    /// `*` at the end: the rest of the path, one segment or more, as the parameter `*`.
    Rest,
}

impl Part {
    /// The name of the parameter that the part gives.
    fn name(&self) -> Option<&str> {
        match self {
            Part::Literal(_) => None,
            Part::Param(name) => Some(name),
            Part::Rest => Some("*"),
        }
    }

    /// Whether the part, in a group's prefix, takes `segment` (decoded).
    fn fits(&self, segment: &str) -> bool {
        match self {
            Part::Literal(text) => segment == text.as_str(),
            Part::Param(_) => !segment.is_empty(),
            Part::Rest => true,
        }
    }

    /// Whether the two match the same text, whatever their parameters' names.
    fn is_like(&self, other: &Part) -> bool {
        match (self, other) {
            (Part::Literal(text), Part::Literal(other)) => text == other,
            (Part::Param(_), Part::Param(_)) | (Part::Rest, Part::Rest) => true,
            _ => false,
        }
    }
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
        // `path_param` would give the first of two with one name, and nothing the second.
        for (i, part) in parts.iter().enumerate() {
            if let Some(name) = part.name() {
                assert!(!parts[..i].iter().any(|before| before.name() == Some(name)), "'{}' names two parameters of a path pattern: {}", name, pattern);
            }
        }
        PathPattern { parts }
    }

    /// Whether the two match exactly the same paths: the same literals, parameters and `*` in the same places. Two that
    /// match one path and are equally specific are always so, since a path has one text for a literal in one place.
    fn has_shape_of(&self, other: &PathPattern) -> bool {
        self.parts.len() == other.parts.len() && self.parts.iter().zip(other.parts.iter()).all(|(part, other)| part.is_like(other))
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

    /// The number of its segments.
    pub(crate) fn depth(&self) -> usize {
        self.parts.len()
    }

    /// Whether the pattern, as a group's prefix, is what `segments` (decoded) begin with, or all of them, where the first
    /// `whole` of them are taken as they are and those after are split at the slashes in them. A parameter takes any text
    /// that isn't empty.
    fn begins(&self, segments: &[Cow<'_, str>], whole: usize) -> bool {
        let mut at = 0;
        for (i, segment) in segments.iter().enumerate() {
            if i < whole {
                match self.parts.get(at) {
                    Some(part) if part.fits(segment.as_ref()) => at += 1,
                    Some(_) => return false,
                    None => return true,
                }
            } else {
                for piece in segment.split('/') {
                    match self.parts.get(at) {
                        Some(part) if part.fits(piece) => at += 1,
                        Some(_) => return false,
                        None => return true,
                    }
                }
            }
        }
        at >= self.parts.len()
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

/// A request's path as a group's filters compare it: decoded, segment by segment.
///
/// A guard has to run for every way to write a path that a handler could take for one under its prefix, so a segment
/// that doesn't decode is kept as it came, and one with an encoded slash is read both ways: whole, as a parameter takes
/// it, and split, as `*` gives its handler `private/a` for `/files/private%2Fa`.
pub(crate) struct PathSegments<'r> {
    segments: Vec<Cow<'r, str>>,
    has_encoded_slash: bool,
}

impl<'r> PathSegments<'r> {
    pub(crate) fn of(request: &'r Request) -> PathSegments<'r> {
        let raw = split_path(request.raw_path());
        let mut segments = Vec::with_capacity(raw.len());
        let mut has_encoded_slash = false;
        for segment in &raw {
            segments.push(match percent::percent_decode(segment, false) {
                Some(text) if segment.contains('%') => {
                    has_encoded_slash = has_encoded_slash || text.contains('/');
                    Cow::Owned(text)
                }
                _ => Cow::Borrowed(*segment),
            });
        }
        PathSegments { segments, has_encoded_slash }
    }

    /// Whether the path is `prefix` or one under it. A route's literals and parameters each take a segment whole, and its
    /// `*` all that follow, so with an encoded slash the path is read once for each place where `*` may begin within the
    /// prefix, which bounds the readings by the prefix and not by what a client sends.
    pub(crate) fn is_under(&self, prefix: &PathPattern) -> bool {
        if prefix.begins(&self.segments, self.segments.len()) {
            return true;
        }
        self.has_encoded_slash && (0..prefix.depth()).any(|whole| prefix.begins(&self.segments, whole))
    }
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
    /// Whether any of them takes its body in pieces.
    pub(crate) has_pieces: bool,
}

impl Router {
    /// Registers a route. One whose method and shape another has already could never run, which is a bug in the app as a
    /// malformed pattern is, so it panics (#153).
    pub(crate) fn add(&mut self, method: Method, pattern: &str, handler: Handler) {
        let text = String::from(pattern);
        let pattern = PathPattern::parse(pattern);
        for route in &self.routes {
            assert!(
                route.method != method || !route.pattern.has_shape_of(&pattern),
                "two {} routes match the same paths, so the second would never run: {} and {}",
                method,
                route.text,
                text
            );
        }
        let rank = pattern.rank();
        self.has_pieces |= matches!(handler, Handler::Pieces(..));
        self.routes.push(Route { method, text, pattern, rank, handler });
    }

    /// The most bytes that the body of such a request may have, if its route takes the body in pieces. It costs nothing in
    /// an application that has no such route.
    pub(crate) fn pieces_limit(&self, method: Method, raw_path: &str) -> Option<u64> {
        if !self.has_pieces {
            return None;
        }
        match self.find(method, raw_path) {
            Lookup::Found(Handler::Pieces(limit, _), _, _) => Some(*limit),
            _ => None,
        }
    }

    /// Whether a route takes such a request, its body with it.
    pub(crate) fn has_route(&self, method: Method, raw_path: &str) -> bool {
        matches!(self.find(method, raw_path), Lookup::Found(..))
    }

    /// The most specific route for the path and method. HEAD falls back to GET, and among equals, which `add` leaves
    /// only to a HEAD and a GET route, its own comes first.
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
