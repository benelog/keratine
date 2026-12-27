use std::sync::Arc;

use crate::app::{BeforeResult, HandlerResult};
use crate::later::Answering;
use crate::router::{Handler, Lookup, PathPattern, PathSegments, Router};
use crate::upload::Upload;
use crate::{HttpError, Method, Request, Response};

type Before = Box<dyn Fn(&Request) -> BeforeResult + Send + Sync>;
type After = Box<dyn Fn(&Request, Response) -> Response + Send + Sync>;

/// A filter and the requests it is for: those under its group's prefix, or every one with no prefix.
struct Scoped<F> {
    prefix: Option<PathPattern>,
    filter: F,
}

impl<F> Scoped<F> {
    /// How deep the group is, in segments of its prefix: 0 for a filter that is for every request.
    fn depth(&self) -> usize {
        match &self.prefix {
            Some(prefix) => prefix.depth(),
            None => 0,
        }
    }

    /// Whether the filter is for a request of `raw_path`, which is split at the first filter that has a prefix and kept in
    /// `path` for the next.
    fn is_for<'r>(&self, raw_path: &'r str, path: &mut Option<PathSegments<'r>>) -> bool {
        match &self.prefix {
            Some(prefix) => path.get_or_insert_with(|| PathSegments::of(raw_path)).is_under(prefix),
            None => true,
        }
    }
}

/// Routes and filters under a prefix: what the closure of `App::path` gets. It adds to the application's, and has none
/// of the methods that set the application, such as `App::config`.
///
/// ```ignore
/// app.path("/admin", |admin| {
///     admin.before(|req: &Request| if is_admin(req)? { Ok(None) } else { Err(HttpError::forbidden("not yours")) });
///     admin.get("/", dashboard);
///     admin.get("/users", users);
/// });
/// ```
pub struct Routes {
    /// Every route of the application, whichever group added it, so that one registered twice is found.
    router: Router,
    /// Those of `before_body`, which all run before any of `befores`. In the order they run: from the shortest prefix to the
    /// longest.
    head_filters: Vec<Scoped<Before>>,
    /// In the order they run, as `head_filters`.
    befores: Vec<Scoped<Before>>,
    /// In the order they run: from the longest prefix to the shortest.
    afters: Vec<Scoped<After>>,
    /// The prefix in force, which ends with no slash.
    prefix: String,
}

impl Routes {
    pub(crate) fn new() -> Routes {
        Routes { router: Router::default(), head_filters: Vec::new(), befores: Vec::new(), afters: Vec::new(), prefix: String::new() }
    }

    /// `App::route`, under the group's prefix.
    pub fn route<F>(&mut self, method: Method, path: &str, handler: F) -> &mut Routes
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        let full = self.full_path(path);
        self.router.add(method, &full, Handler::Whole(Box::new(handler)));
        self
    }

    /// `App::route_async`, under the group's prefix.
    pub fn route_async<F>(&mut self, method: Method, path: &str, handler: F) -> &mut Routes
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        let full = self.full_path(path);
        self.router.add(method, &full, Handler::Later(Arc::new(handler)));
        self
    }

    /// `App::upload`, under the group's prefix.
    pub fn upload<F>(&mut self, method: Method, path: &str, max_bytes: u64, handler: F) -> &mut Routes
    where
        F: Fn(&Request) -> Result<Upload, HttpError> + Send + Sync + 'static,
    {
        let full = self.full_path(path);
        self.router.add(method, &full, Handler::Pieces(max_bytes, Box::new(handler)));
        self
    }

    pub fn get<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Get, path, handler)
    }

    pub fn post<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Post, path, handler)
    }

    pub fn put<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Put, path, handler)
    }

    pub fn patch<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Patch, path, handler)
    }

    pub fn delete<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Delete, path, handler)
    }

    pub fn get_async<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Get, path, handler)
    }

    pub fn post_async<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Post, path, handler)
    }

    pub fn put_async<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Put, path, handler)
    }

    pub fn patch_async<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Patch, path, handler)
    }

    pub fn delete_async<F>(&mut self, path: &str, handler: F) -> &mut Routes
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Delete, path, handler)
    }

    /// A group inside this one, whose prefix is the two joined.
    pub fn path<F: FnOnce(&mut Routes)>(&mut self, prefix: &str, routes: F) -> &mut Routes {
        let outer = self.prefix.clone();
        self.prefix = String::from(self.full_path(prefix).trim_end_matches('/'));
        routes(self);
        self.prefix = outer;
        self
    }

    /// `App::before_body`, for every path under the group's prefix and the prefix itself, as `before` is. An outer group's
    /// run before an inner one's, those of one prefix in the order they were added, and all of them, an inner group's too,
    /// before any filter of `before`.
    pub fn before_body<F>(&mut self, filter: F) -> &mut Routes
    where
        F: Fn(&Request) -> BeforeResult + Send + Sync + 'static,
    {
        let scope = self.scope();
        insert_before(&mut self.head_filters, Scoped { prefix: scope, filter: Box::new(filter) });
        self
    }

    /// A filter that runs before routing, for every path under the group's prefix and the prefix itself, whether or not
    /// a route is there and wherever it was registered. An outer group's run before an inner one's, and those of one
    /// prefix in the order they were added. `App::before` says when it finds the request's body empty,
    /// and `before_body` is for one that needs none of it, as a login check.
    pub fn before<F>(&mut self, filter: F) -> &mut Routes
    where
        F: Fn(&Request) -> BeforeResult + Send + Sync + 'static,
    {
        let scope = self.scope();
        insert_before(&mut self.befores, Scoped { prefix: scope, filter: Box::new(filter) });
        self
    }

    /// A filter that sees every response to a request under the group's prefix, or for the prefix itself, an error
    /// page's included, and may change it. An inner group's run before an outer one's, so the outermost sees the
    /// response as the others left it, and those of one prefix run in the order they were added.
    pub fn after<F>(&mut self, filter: F) -> &mut Routes
    where
        F: Fn(&Request, Response) -> Response + Send + Sync + 'static,
    {
        let added: Scoped<After> = Scoped { prefix: self.scope(), filter: Box::new(filter) };
        let depth = added.depth();
        let at = self.afters.iter().position(|other| other.depth() < depth).unwrap_or(self.afters.len());
        self.afters.insert(at, added);
        self
    }

    /// The prefix in force as a filter compares it, or `None` for the whole application.
    fn scope(&self) -> Option<PathPattern> {
        if self.prefix.is_empty() { None } else { Some(PathPattern::parse(&self.prefix)) }
    }

    /// `path` under the prefix, which ends with no slash, with one slash between the two (#114); `/` is the prefix itself.
    fn full_path(&self, path: &str) -> String {
        if self.prefix.is_empty() {
            return String::from(path);
        }
        match path.strip_prefix('/').unwrap_or(path) {
            "" => self.prefix.clone(),
            rest => format!("{}/{}", self.prefix, rest),
        }
    }

    /// Runs the filters of `before_body` that are for `request`, until one answers or fails.
    pub(crate) fn run_head_filters(&self, request: &Request) -> BeforeResult {
        run(&self.head_filters, request)
    }

    /// Whether a filter of `before_body` is for a request of this path.
    pub(crate) fn has_head_filter(&self, raw_path: &str) -> bool {
        let mut path = None;
        self.head_filters.iter().any(|filter| filter.is_for(raw_path, &mut path))
    }

    /// Runs the `before` filters that are for `request`, until one answers or fails.
    pub(crate) fn run_befores(&self, request: &Request) -> BeforeResult {
        run(&self.befores, request)
    }

    /// Runs the `after` filters that are for `request` over `response`.
    pub(crate) fn run_afters(&self, request: &Request, response: Response) -> Response {
        let mut path = None;
        let mut response = response;
        for after in &self.afters {
            if after.is_for(request.raw_path(), &mut path) {
                response = (after.filter)(request, response);
            }
        }
        response
    }

    pub(crate) fn find(&self, method: Method, raw_path: &str) -> Lookup<'_> {
        self.router.find(method, raw_path)
    }

    pub(crate) fn has_route(&self, method: Method, raw_path: &str) -> bool {
        self.router.has_route(method, raw_path)
    }

    /// Whether any route takes its body in pieces.
    pub(crate) fn has_pieces(&self) -> bool {
        self.router.has_pieces
    }

    pub(crate) fn pieces_limit(&self, method: Method, raw_path: &str) -> Option<u64> {
        self.router.pieces_limit(method, raw_path)
    }
}

/// Puts a filter that runs before the handler among those of its kind: behind those of its depth and of the shallower ones.
fn insert_before(filters: &mut Vec<Scoped<Before>>, added: Scoped<Before>) {
    let depth = added.depth();
    let at = filters.iter().position(|other| other.depth() > depth).unwrap_or(filters.len());
    filters.insert(at, added);
}

/// Runs those of `filters` that are for `request`, until one answers or fails.
fn run(filters: &[Scoped<Before>], request: &Request) -> BeforeResult {
    let mut path = None;
    for before in filters {
        if before.is_for(request.raw_path(), &mut path) {
            if let Some(response) = (before.filter)(request)? {
                return Ok(Some(response));
            }
        }
    }
    Ok(None)
}
