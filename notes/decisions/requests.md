# Decisions: what a request carries

One part of the decisions; `notes/decisions.md` lists the others.
How its bytes come is in `server.md`, and the parser's contracts are in `proofs.md`.

## What the parser refuses (#136)

The parser refuses anything that two HTTP implementations could read two ways, since that is how requests are smuggled past a proxy: `Content-Length` with `Transfer-Encoding`, conflicting lengths, whitespace before a header's colon, folded lines, two `Host` fields, a missing `Host` in HTTP/1.1, and an absolute form whose authority has no host or has user information (#136).

## A parameter read as a type (#172)

A parameter is read as a type through its `FromStr` (#172).
`path_param_as`, `param_as` and `require_param_as` are `path_param`, `param` and `require_param` with a type, as `body_as` is `body_json` with one.
A path value that doesn't parse names no resource, so it is a 404; a query or form one is a 400 that names the parameter and says what the type's `FromStr` said, so `T::Err` has to be `Display` there.
Missing is `None` in `param_as`, a 400 in `require_param_as`, and in a path a 500, since the pattern lacks the name.
An empty value, as a form sends for a field left blank, is there, so it is wrong for a number.
`param_as` drops the space around the value, as `param_i64` does; a path has none to drop.
`path_param_i64` and `param_i64` stay with the messages they had, since applications use them.

- **A closed set, `param_bool`, `param_u32` and so on.**
  Rejected: a method for each type and place, and none for an application's own enum, which `FromStr` covers.
- **`query_param_as` and `form_param_as`.**
  Left out: `param_as` reads both, the query string first, as `param_i64` does, and the client writes both, so telling them apart protects nothing.
- **A `bool` that takes `on`, `1` and `yes`.**
  Left out: Rattle's `FromStr` takes `true` and `false` alone, as Rust's does, and a type of the application's own can take more.
