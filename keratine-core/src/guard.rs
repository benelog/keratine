use crate::{HandlerResult, HttpError, Request};

/// A handler that runs `guard` first and hands `handler` what it found, such as the user behind a session's cookie:
/// `app.get("/me", guarded(current_user(&users), |req: &Request, user: User| ...))`.
///
/// The guard's error is answered as the handler's own would be, and `handler` doesn't run then. A handler that takes
/// the value can't be registered without a guard that gives it, and what the guard looked up is looked up once.
///
/// It runs as part of its route, so it can read the path's parameters, and it guards no other path; a `before` filter
/// guards every path under a prefix. For two guards, `guard` is a closure that calls both and returns a tuple.
///
/// A guard or a handler that needs the application's state takes it from `with`:
/// `guarded(with(&users, current_user), with(&todos, rename))`.
pub fn guarded<T, G, H>(guard: G, handler: H) -> impl Fn(&Request) -> HandlerResult + Send + Sync + 'static
where
    G: Fn(&Request) -> Result<T, HttpError> + Send + Sync + 'static,
    H: Fn(&Request, T) -> HandlerResult + Send + Sync + 'static,
{
    move |req: &Request| handler(req, guard(req)?)
}
