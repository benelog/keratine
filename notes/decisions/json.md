# Decisions: JSON

One part of the decisions; `notes/decisions.md` lists the others, and "What is proved about JSON" in `proofs.md` has the parser's and the writer's contracts.

## Where a JSON error is (#171)

An error in reading a type said which field was wrong and not which object it was in, so a client that sent a list of 100 had to guess.
`JsonError` now has the path, as `field '[2].title' is not a string`.

- **The path is made on the way out.**
  The reader that finds the error knows its own key, and `field_as`, `opt_field_as` and `Vec<T>`'s `from_json` each put their step in front as the error passes them.
  A value that reads well builds no path.
  Rejected: a reader that carries the path down, as a context argument of `from_json`, which every `FromJson` impl would have to pass on and every valid body would pay for.
- **The path goes where the field's name was.**
  The name in quotes grows to the path, so an error at the top says word for word what it said, which programs and tests compare.
  An error with no field in it, from `JsonError::new` or a plain value, gets the path in front, as `address: expected an object`.
  Rejected: the path in front of every message, as `[2]: field 'title' is not a string`, since the reader has to join the two, and a `path` beside an unchanged `message()`, which a handler that sends `message()` would drop.
- **`message()` holds the path, and `JsonError` stores only where in it the path starts.**
  `message()` returns a `&str`, so the text has to exist; each step is an `insert_str` there.
  That place is 0 or the length of a prefix that `error.rs` wrote, so it is always between characters, where `insert_str` doesn't panic.
  A type that contains itself lets a client choose the depth, and the parser's 128 levels bound the path.
- **Two errors are equal if their messages and offsets are.**
  `PartialEq` is written by hand and leaves out where the path starts, so `JsonError::new("missing field 'title'")` still equals what `field("title")` gives.
- **`offset()` is still the place of a syntax error in the text that was parsed.**
  A type that parses JSON out of a string field keeps it, and the path says which string: `q[1]: ... at byte 3`.
- **A `null` goes to `T` in `field_as`, and is `None` in `opt_field_as`,** as `opt_str_field` has it, so `field_as::<Option<T>>` is a field that must be there and may be null.
- **A key is printed as it is.**
  Every key in a path is one that the program asked for, and none comes from the client.

`error.rs`, `convert.rs` and `value.rs` are dialect code, proved memory safe with no contract, and the parser's and the writer's contracts didn't change.

## Integers of every size (#172)

`ToJson` and `FromJson` cover the integers that `keratine_db`'s `FromValue` reads, `i8` to `i64`, `u8` to `u64` and `usize`, so a `Vec<u32>` from a query goes out as JSON with no loop.

- **An integer that doesn't fit is an error with the value and the type,** `the integer 300 does not fit u8`, in the words of `DbError`.
  A cast would turn -1 into a large count.
- **`ToJson` for `u64` and `usize` follows `From<u64>`: above `i64::MAX` the number becomes a `Float`.**
  `Json` holds an integer as an `i64`, and one value shouldn't be written in two ways by `with("n", n)` and `n.to_json()`.
  Such a number loses its low digits, and `u64`'s `from_json` refuses it with `expected an integer`, as it refuses the same digits in a text, so it never comes back as another number.
  Rejected: a string, which a client that expects a number can't read, and an unsigned variant of `Json`, which the parser's and the writer's contracts would have to cover for ids that a program can send as text.
- **A `Vec<u8>` is an array of numbers,** since `u8` is an integer like the others; bytes that should be text are encoded by the program.
- **`opt_f64_field` reads an integer too,** as `f64_field` does.
  The other integers get no `_field` readers of their own: `field_as::<u32>` and `opt_field_as::<u32>` read them.

## A struct's fields in one list: `json_fields!` (#178)

A type that goes out as JSON and comes back named each field three times, in the struct, in `to_json` and in `from_json`, and one that `to_json` forgot was left out without a word.
`json_fields!(Todo { id: "id", created_at: "createdAt" })` writes both impls from one list, and `example-todo` uses it for both of its types.

- **The list has to be complete.**
  `to_json` takes the struct apart with no `..`, and `from_json` builds it, so a field that the list leaves out is ``some fields are missing: `y` ``, one that isn't there or is named twice is an error too, and so is one whose type isn't `ToJson` or `FromJson`.
  Each of these was tried on 25 December 2026 in a scratch crate and refused.
  The pattern binds nothing (`id: _`), so no field's name can meet a constant or a variable of the caller's.
- **Two fields with one key compile,** and the second replaces the first on the way out, as `with` does.
  The macro could compare the keys only in a constant, and a constant that calls a function needs `const_eval = True` on each crate that uses the macro.
- **It bends "code that it writes" and not "no reflection".**
  The macro writes what the type would have, at compile time, so nothing is looked up by a type's or a field's name at run time; the user agreed to it, and `AGENTS.md` has a clause for it.
  Writing the impls by hand stays the way for anything that isn't a field for a key, such as a check, an enum or a computed field.
- **`ToJson for` and `FromJson for` before the type write one impl alone,** in the words of the `impl` that they stand for.
  Without them, a type that only comes in would need `ToJson` for all it holds.
  Rejected: two more macros, which are two more names to pass on and to learn.
- **`FromJson::from_field(object, key)` reads a field, and it is what tells an `Option` from the rest.**
  A macro sees a field's name and not whether its type is an `Option`, but the type's impl knows: the default is `field_as`, for which a missing field is an error, and `Option<T>` gives `None` for one that is missing or null.
  It has a default, so an impl written before it compiles unchanged.
  Rejected: reading a missing field as `null`, as the first experiment did, which tells a client `expected an integer` where the field isn't there.
  Rejected: a method for the missing field alone, `from_missing(key)`, since the errors below need the whole read to be the type's.
- **An error says what the `_field` readers say.**
  `bool`, the integers, `f64` and `String` have a `from_field` that calls `bool_field` and its neighbours, and `Option<T>` hands a value that is there to `T`'s, so `{"title":3}` is still `field 'title' is not a string`, and a type that moves to the macro sends its clients the same text.
  `example-todo` with its impls by hand, built on 22 December 2026, and with the macro gave the same statuses and bodies, but for the time, to the same 15 requests with `curl`, ten of them refused.
  Through `field_as` it would be `title: expected a string`, which `field_as` itself goes on saying, since programs compare it.
- **An `Option` that is `None` goes out as `null`,** as `with` writes one; a type that leaves the field out writes its `to_json` by hand.
- **A value that isn't an object is refused as `expected an object`,** before any field is read, also where every field is optional.
- **A key in the text that the list doesn't have is left alone,** as the readers leave it, so a client may send more than a server knows.
- **Every name that the macro writes is a path from `$crate` or `::std`,** so a caller imports the macro alone, may have a `Result` of its own, and can take it from `keratine`, which passes it on, with no dependency on `kera_json`; a test in `keratine-test`, which has none, calls it so.
- **Defaults come from the type, not the macro:** a type of the application's own may override `from_field`, as `Ok(object.opt_field_as(key)?.unwrap_or_default())`.
  Renaming by a rule, enums and rows of `keratine-db` are left out; a type with parameters works at one type, as `json_fields!(Page<Todo> { … })`, which was free with `$name:ty`.
- **A derive is possible, and wasn't taken.**
  Rattle has no procedural macros, but a `macro_rules!` with `#[macro_derive(attributes(..))]` and `derive()` rules can be derived; one that wrote `ToJson`, with `#[json("createdAt")]` on a field, compiled unproved in the scratch crate, and nothing more was tried.
  It would name each field once, in the struct.
  Its keys would come from the fields' names unless an attribute says otherwise, so a field renamed in the code would rename it in the API without a word, and it is a form that Rust's readers know only from procedural macros; the list was what had been agreed.

`from_field`, the macro and what it writes are dialect code, proved memory safe with no answer to write.
