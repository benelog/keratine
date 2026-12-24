use crate::Request;

/// Hands `handler` the application's state, such as a repository, as its first argument:
/// `app.get("/todos/{id}", with(&todos, find))`, where `find` is
/// `fn find(todos: &TodoRepository, req: &Request) -> HandlerResult`.
///
/// It clones `state` once, as the route is registered, so that a route needs no clone of its own; the state is a cheap
/// handle, as a `Database` is, and what handlers change is behind an `Arc`. For two, `state` is a tuple or a struct.
///
/// What it makes takes the arguments that follow the state, so it goes wherever such a function goes: as the handler
/// or the guard of `guarded`, `guarded(with(&users, current_user), with(&todos, rename))`, where `rename` takes
/// `(&TodoRepository, &Request, User)`, and as a filter. A closure writes the types of its parameters, as in
/// `with(&todos, |todos: &TodoRepository, req: &Request| ...)`, since nothing here says how many it has.
pub fn with<S, H>(state: &S, handler: H) -> With<S, H>
where
    S: Clone + Send + Sync + 'static,
    H: Send + Sync + 'static,
{
    With { state: state.clone(), handler }
}

/// What `with` makes: a function of the arguments that `handler` takes after the state.
///
/// It is a type, and not an `impl Fn` as `guarded` returns, since it is a function of the request alone and one of the
/// request and another value, whichever `handler` is.
pub struct With<S, H> {
    state: S,
    handler: H,
}

/// A handler, or a guard.
impl<'a, S, R, H> Fn<(&'a Request,)> for With<S, H>
where
    H: Fn(&S, &Request) -> R,
{
    type Output = R;

    fn call(&self, (req,): (&'a Request,)) -> R {
        (self.handler)(&self.state, req)
    }
}

/// A handler that `guarded` gives what its guard found, or an `after` filter, which gets the response.
impl<'a, S, T, R, H> Fn<(&'a Request, T)> for With<S, H>
where
    H: Fn(&S, &Request, T) -> R,
{
    type Output = R;

    fn call(&self, (req, value): (&'a Request, T)) -> R {
        (self.handler)(&self.state, req, value)
    }
}
