# Templates: `kera-template`

`kera-template` turns HTML and text templates into typed Rust functions at build time.
A template `templates/index.html` with `@param todos: &[Todo]` becomes `pub fn index(todos: &[Todo]) -> Html` in a module `templates`, so a misspelt field is a compile error and nothing is looked up by name at run time.

The syntax follows jte's.
There is no template macro, no derive on a struct, no `{{ }}` or `{% %}`, and no template read at run time.
`example-todo/` in Keratine's repository is the worked example, and `kera-template/check/` a smaller one with a text template.

## Wiring it into a build

Rattle has no procedural macros and no build scripts, so Bazel runs the compiler.
`template_sources` copies the package's `src/` into a generated directory and writes the module beside the copy, and the crate is then built from that copy.

```starlark
load("@rattle//bazel:rules.bzl", "rattle_binary")
load("@keratine//kera-template:templates.bzl", "template_sources")

template_sources(
    name = "app_src",
    templates = glob(["templates/*.html", "templates/*.txt"]),
)

rattle_binary(
    name = "app",
    srcs = [":app_src"],               # the copy, not glob(["src/**"])
    root = "app_src/main.rs",          # the copy's main.rs, not src/main.rs
    deps = [
        "@keratine//kera-template:kera_template",
        "@rattle//library/std",
    ],
)
```

`src/main.rs` (or `src/lib.rs`, with `rattle_library` and `root = "app_src/lib.rs"`) declares the module:

```rust
mod templates;
```

Three things change on the rule, and each is easy to miss:

- `srcs = [":app_src"]`, the name given to `template_sources`;
- `root = "NAME/main.rs"`, the path under that name that `src/main.rs` was copied to;
- `kera_template` in `deps`, since the generated code calls `kera_template::Html` and `kera_template::Render`.

`template_sources(name, templates, module = "templates", srcs = None)`:

- `module` renames the generated module, for a crate that already has `src/templates.rs`; the build fails with a message that says so otherwise.
- `srcs` defaults to `glob(["src/**"])`, and only files under `src/` are copied.
- An empty `templates` fails the build with `NAME has no templates`.

Never create `src/templates.rs` by hand, and never run the compiler by hand: the build writes the module under `bazel-bin`.

## The function a template becomes

| File | Function | Returns |
|---|---|---|
| `templates/index.html` | `templates::index(...)` | `kera_template::Html` |
| `templates/receipt-mail.txt` | `templates::receipt_mail(...)` | `String` |

- The function's name is the file's name without its extension, with `-` turned into `_`.
  It has to be a Rust identifier and not a keyword, so `2col.html` and `for.html` are refused.
- Only `.html` and `.txt` are templates.
- Two files that give the same name, such as `mail.html` and `mail.txt`, are refused.
- The parameters are the `@param` lines, in order, with the types as written.
- All templates of one `template_sources` share one module and its `use` lines.

```rust
use kera_template::Html;

let page: Html = templates::index(&todos);
let body: String = page.into_string();       // or String::from(page), page.as_str(), page.to_string()
```

In a Keratine handler, `Response::html(templates::index(&todos))` takes the `Html` as it is.

## The syntax

```html
@import crate::Item
@import kera_template::Html
@param customer: &str
@param items: &[Item]
@param note: Option<Html>

<h1>Order for ${customer}</h1>
@if(items.is_empty())
<p>Nothing yet.</p>
@elseif(items.len() == 1)
<p>One item.</p>
@else
<p>${items.len()} items.</p>
@endif
<ul>
  @for(item in items)
  <li title="${item.name}"@if(item.count > 9) class="bulk"@endif>${item.count} × ${item.name}</li>
  @endfor
</ul>
${note}
<script>
@raw
const total = `${count} items`;
@endraw
</script>
```

| Form | Meaning |
|---|---|
| `@import path` | A `use path;` in the generated module; `crate::` is the application's crate |
| `@param name: Type` | One parameter of the function |
| `${expr}` | Prints a Rust expression of a type that is `Render` |
| `@if(cond)`, `@elseif(cond)`, `@else`, `@endif` | Rust's `if`, `else if`, `else` |
| `@for(pattern in iterable)`, `@endfor` | Rust's `for` |
| `@raw`, `@endraw` | The lines between are kept as they are, each directive alone on its line |

The rules that the compiler holds a template to:

- **The header comes first.**
  `@import` and `@param` lines, and blank lines, are read until the first line that is neither; after that an `@param` is plain text.
- **Everything closes on the line where it opens.**
  A `${...}`, `@if(...)` or `@for(...)` can't span lines, and the error is `${ is not closed on its line`.
  A block's `@endif` may be lines away; only the directive itself is one line.
- **The code inside is Rust, left to Rust's compiler.**
  The template compiler only balances brackets, skipping string and character literals, so `${format!("{}.{:02}", cents / 100, cents % 100)}` works, and a type error is reported by the Rattle build against the generated file.
- **A line with one directive and nothing else leaves no trace,** not even its line break, so blocks can be indented without blank lines in the output.
- **Directives work inline too,** as in `<li@if(todo.done) class="done"@endif>`.
- **`@for` needs ` in `,** and the loop variable is a reference when the iterable is a slice, as in Rust.
- **There is no `@include`, layout, `@let`, comment or `@else if`.**
  A template calls another as an expression, `${crate::templates::header(title)}`, whose `Html` is printed unescaped; a value is computed in Rust and passed as a parameter.
- **JavaScript's own `${...}` goes inside `@raw`,** or the compiler reads it as a value.
- **Any other `@` is plain text.**
  `@` starts a directive only before `if(`, `elseif(`, `else`, `endif`, `for(`, `endfor`, `raw` and `endraw`, each as a whole word, so `kim@example.com` and `@elsewhere` are text, and `me@else.org` is the one kind of address that isn't.

## Escaping

An `.html` template escapes `&`, `<`, `>`, `"` and `'` in every value it prints, unless the value is already `Html`.
A `.txt` template prints values as they are.

That makes a value safe in an element's text and inside a quoted attribute.
It is not safe in an unquoted attribute, inside `<script>` or `<style>`, or as a URL, which could still be `javascript:`, so write `title="${name}"` with the quotes and keep values out of scripts.

```rust
Html::escape("<b>")                          // &lt;b&gt;, safe text made into Html
Html::trusted("<p>Thanks!</p>".to_string())  // markup that the caller vouches for, printed as it is
```

`Html::trusted` is the one way to print markup unescaped.
Never give it text that came from a request or a database.

`escape_html(text, &mut out)` is the function under both, for code that builds a `String` itself.

## What `${...}` can print

`Render` is implemented for `&str`, `String`, `Html`, the integers `i8` to `i64`, `u8` to `u64`, `usize` and `isize`, `f32`, `f64`, `bool`, `char`, a reference to any of these, and `Option<T>`, where `None` prints nothing.

A type of the application's own implements `render_text` and gets the escaped form with it:

```rust
use kera_template::Render;

impl Render for Money {
    fn render_text(&self, out: &mut String) {
        out.push_str(&format!("{}.{:02}", self.cents / 100, self.cents % 100));
    }
}
```

A `Vec`, a `Json` or a type with only `Display` is not `Render`: print its parts in a `@for`, or write `${value.to_string()}`.

## Errors

The template compiler stops the build with `PATH:LINE: message`.

| Message | Cause |
|---|---|
| `${ is not closed on its line` (also `@if(`, `@for(`) | A value or directive runs past the end of its line |
| `@if is never closed with @endif`, `@for is never closed with @endfor` | A block is left open; the line is the opening one |
| `@endif closes the @for of line N`, `@endfor closes the @if of line N` | Blocks cross |
| `@else has no @if to belong to`, `@elseif comes after @else` | A branch out of place |
| `@for is written `@for(item in items)`` | No ` in ` |
| `@param is written `@param name: Type``, `@param x is declared twice` | A malformed header line |
| `@raw and @endraw each stand alone on their line` | Text beside `@raw` |
| `NAME is neither an .html nor a .txt template` | Another extension in `templates` |
| `NAME can't name a function, so rename the file ...` | A file name that isn't an identifier after `-` becomes `_` |

Errors in the Rust code come later, from the Rattle compiler, and name the generated copy under `bazel-bin`, such as `bazel-bin/PKG/app_src/templates.rs`.
The path after `app_src/` is the same as after `src/`, the generated code follows the template line by line, and the fix goes into the template or `src/`, never into the copy.
The usual ones are a misspelt field, a type missing its `@import`, and a value that is not `Render`.

## What is proved

`escape_html` is plain Rattle with contracts that the build proves: its output is its twin's, it holds none of `&`, `<`, `>`, `"` and `'` except as the start of the five references it writes, and it decodes back to its input, for any bytes.
`Html`, `Render` and the compiler are dialect code, proved memory safe with no functional contract.
`notes/decisions/template.md` in Keratine's repository has the reasoning.
