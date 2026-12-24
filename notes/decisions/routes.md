# Decisions: routes, filters and handlers

One part of the decisions; `notes/decisions.md` lists the others.
What a handler reads is in `requests.md`, and what it answers with in `responses.md`.

## A filter that fails (#155)

A `before` filter returns `Result<Option<Response>, HttpError>`, named `BeforeResult` (#155).
`Ok(None)` goes on, `Ok(Some(response))` answers, and `Err(error)` is answered as a handler's error is: by `on_error` or the default page, with a 5xx logged and its message hidden, then through the `after` filters, and in an observer's `Outcome::error`, with no route.
It returned an `Option<Response>` until then, so a filter that refused a request wrote the refusal by hand, in a form of its own beside `on_error`'s, no observer saw an error, and a `DbError` had to become a response in the filter, with nothing in the log.
A redirect to a login page is no error, so a filter can still answer with a response of its own.
`after` stays as it is: it sees a response that is made, and what fails there has nowhere to go.

- **A second method beside `before`, for filters that fail.**
  Rejected: it would be two of `before` and two of `before_path` for one difference.
- **`Result<(), Response>`.**
  Rejected: an error would be a response that the filter wrote again, which is what this ends, and a redirect that is no error would be an `Err`.

## A group, and the filters for its prefix (#114, #156)

A prefix of `App::path` and a path under it join with one slash (#114): the slashes that end the prefix are dropped, for routes, nested prefixes and filters alike.
Joined as they were, `path("/", …)` registered `//nested` for `/nested`, a pattern with an empty segment that no request matched, with no error at startup.
Refusing such a prefix with an `assert!` was rejected, since `/` as "no prefix" and `/api/` each have one plain meaning; a slash that ends a route's own path stays, since `/todos/` is another path than `/todos`.

A group is a `Routes`, whose filters are for the paths under its prefix (#156).
The closure of `App::path` got the `App` itself until then, so `api.before(…)` read as the group's and ran for every request, and `api.config(…)` set the whole application from inside a group.
`Routes` has the methods that add routes, `path`, `before` and `after`, and no other, so those that set the application don't compile there.
There is one `Routes`, at the root of the `App`, which every group's closure gets in turn with its own prefix in force; so the router still sees every route of the application, and the check of #153 finds a route that two groups register.
`App` keeps `get`, `before` and the rest as methods that hand on to it, since `app.get(…)` is how an application is written.

- **A filter goes by the path, not by the routes that the group registered.**
  It is for the prefix itself, with a slash at its end or not, and every path under it, compared segment by segment, whether or not a route is there and wherever a route was registered.
  A filter for the group's own routes alone was rejected: a path with no route would then answer 404 to a client that isn't logged in, which tells it what exists, and a route added elsewhere under `/admin` would be open with nothing in its code to say so.
- **A path is under a prefix however it is written.**
  Segments are decoded before they are compared, as the router does, so `/%61dmin` is `/admin`.
  A segment with an encoded slash is compared both whole, as a parameter takes it, and split, since a route such as `/files/*` gives its handler `private/a` for `/files/private%2Fa`, which a guard on `/files/private` would else let through.
  The path is read once for each place in the prefix where a `*` may begin, whole before it and split after it.
  Two readings, all whole and all split, weren't enough: `/{team}/files/*` served `private/x` for `/a%2Fb/files/private%2Fx` past a guard on `/{team}/files/private`, since neither reading has both the parameter and the prefix.
  A segment that doesn't decode is kept as it came, so the guard runs for `/admin/%ZZ` too, though no route can match it.
  Each of these errs to the side of running: a guard that runs for a path that is served by nothing costs a 401 in place of a 404.
  An empty segment is one, as in the router, so `//admin` isn't under `/admin`, and no route of the group matches it either; a wildcard route whose handler folds slashes or `..` checks what it folded itself.
- **`before` runs from the outside in, and `after` from the inside out, whatever the order of the code.**
  A filter's place is the number of segments in its group's prefix, 0 for the application's, and filters as deep as each other run in the order they were registered.
  So an inner filter can rely on the outer guards having let the request through, and the outermost `after` sees the response as every group left it, which `keratine_gzip::filter` needs.
  The place is found as a filter is registered, so a request pays nothing for it.
  The order of registration alone was rejected: a guard that `main` adds to the application after the routes are built would run after a group's filters, and an `after` that compresses, written above a group, would hand the group's a body that it can't read.
  An `after` in the reverse of its registration within one group, as some frameworks have it, was rejected too: `example-todo` adds gzip last so that it runs last, and two lines of one block run as they are read.
- **`before_path` is gone.**
  `before_path("/admin/*", …)` missed `/admin`, and `before_path("/admin", …)` missed all below it, so each read as a guard over more than it guarded, and one had to be registered twice.
  A group does what it did, `app.path("/admin", |admin| { admin.before(…); })`, with no route in it if the routes are elsewhere, and a prefix may have parameters.
  What is lost is a filter for one exact path or for a pattern with `*`; a filter that wants that reads `req.path()`.
  Keeping it beside the group's was rejected, since the shorter of the two ways would be the one that leaves a path open.

## What a check found, for the handler: `guarded` (#157)

A handler gets what a check found from `guarded(guard, handler)` (#157).
`guard` is `Fn(&Request) -> Result<T, HttpError>`, `handler` is `Fn(&Request, T) -> HandlerResult`, and the two make a handler as any other, which `get` and the rest take.
A filter gets a `&Request` and can't add to it, so a route behind a login filter looked its session up a second time in the handler, and a handler that left the lookup out compiled.
Now the handler names the `User` that it takes, so it can't be registered without a guard that gives one, and the session is looked up once.
The guard runs as part of its route, after the router: its error is answered as the handler's own, an observer sees it with the route's pattern, and it can read path parameters.
So it isn't a way to close a prefix, which stays a group's `before`: a path with no route answers 404 without asking it.
It is a function that returns `impl Fn(&Request) -> HandlerResult`, in `guard.rs`; Rattle infers the closures' types from its bounds and proves it with no answer, so neither a method on `App` nor a boxed struct was needed.

- **Attributes on the request, as a servlet has.**
  Rejected: a lookup by name at run time, which the design principles leave out, and a handler whose filter is missing would compile and fail on a request.
- **Two guards that nest, `guarded(a, guarded(b, handler))`.**
  It doesn't compile, since the inner one takes the request alone, and a form that took it would hand the values over as nested pairs or need a function for each count of guards.
  A guard that calls both and returns a tuple is plain code, stops at the first that fails by `?`, and lets the second use what the first found.
- **A guard for a whole group, whose value every handler of the group gets.**
  Left out: `Routes` would need the value's type as a parameter, and each route names its guard in a few words as it is.

## A handler's state: `with` (#168)

A handler gets its state from `with(&state, handler)` (#168).
`handler` is `Fn(&S, &Request) -> HandlerResult`, a function by its name or a closure, and `with` clones the state once, as the route is registered.
A handler owns what it uses, so `example-todo` cloned its repository into a name of its own before each of six closures, and a handler written as a function needed a closure around it.
With a guard, the two nest: `guarded(current_user, with(&todos, rename))`, where `rename` takes the state, the request and what the guard found.
For that, `with` returns a struct, `With`, in `state.rs`, that implements `Fn` twice, for `(&Request,)` and for `(&Request, T)`, where `guarded` returns an `impl Fn`; Rattle lets a program implement `Fn` for a type of its own, and proves it with no answer.
Which of the two a `With` is follows from the function in it, so a handler that takes a `User` still can't be registered without a guard, and the error names what the function lacks: `` `With<Todos, {closure}>` doesn't implement `Fn<(&Request,), …>`, since `{closure}` doesn't implement `Fn<(&Todos, &Request), …>` ``.
Its result is any type, so a guard and a filter take their state the same way, as `guarded(with(&users, current_user), …)` does.
The price is that a closure under `with` writes the types of its parameters, since `with` has no bound that says how many there are; the handlers' closures already wrote theirs.

- **A third function, `guarded_with(&todos, guard, handler)`, beside a `with` that returns an `impl Fn(&Request)`.**
  It compiled, and closures needed no types under it, but a guard with state and a filter with state would each want one more, where one `with` covers all.
- **`with(&todos, guarded(guard, rename))`, the state outside.**
  `guarded` would have to return a function of the state too, and a guard that needs another store than the handler does would have no place for it.
- **The state as one of the guard's values, in a tuple.**
  It needs no new function, but each request would clone the state, and each guard would be written for the state of the handlers behind it.
- **State on `App`, found by its type, as axum's `Extension` and actix-web's `web::Data` are.**
  Rejected: a lookup at run time, which the design principles leave out, and a handler whose state was never registered would compile and fail on a request.
- **State as a type parameter of `App` and `Routes`, as axum's `State` is.**
  Rejected: every function that takes a `Routes` would name the type, and all routes would share one state, or need a way to take a part of it.
- **A method on `Routes` for each, such as `get_with`.**
  Rejected: it doubles the methods, and doesn't reach `guarded`.

## Two routes of the same shape (#153)

Two routes of one method with the same shape panic as the second is registered (#153).
The same shape is the same literals, parameters and `*` in the same places, whatever the parameters are called, as `/todos/{id}` and `/todos/{name}` have, and one path that two modules register.
The first registered ran and the other never did, with nothing to say so; it is a bug in the application that is there at startup, so `Router::add` asserts it, as `PathPattern::parse` asserts a malformed pattern, and names both patterns.
So there is no rule left for equally specific patterns: two that match one path have equal ranks only where each part is of the same kind, up to a `*` or the path's end, and a literal in one place equals the path's own text there, so the two have one shape.
Patterns that overlap without that, as `/{a}/new` and `/todos/{id}` do on `/todos/new`, are ranked from the first segment on, and both stay.
A HEAD route beside a GET one stays too, since HEAD falls back to GET and a route of its own overrides that.
A name that comes twice in one pattern panics as well, as `/a/{id}/b/{id}`, where `path_param("id")` gave the first and nothing gave the second.
A warning in the log was rejected: a route that never runs has no use to anyone, so the program shouldn't start with it.
