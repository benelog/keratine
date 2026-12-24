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
