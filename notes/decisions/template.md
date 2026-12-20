# Decisions: templates

One part of the decisions; `notes/decisions.md` lists the others.

## Templates: `kera-template`

A page that the server renders is a template, which becomes a Rust function at build time: `templates/index.html` with `@param todos: &[Todo]` becomes `pub fn index(todos: &[Todo]) -> Html` in a module `templates`.
A misspelt field or a value of the wrong type is then a compile error, and nothing is looked up by name at run time, which is what the design principles ask and what Spider Silk gets from jte.
Rejected: a template read at run time against a map of values, like Mustache over a `Json`, which would find a misspelt name only when the page is served.
Rejected too: building HTML with function calls in code, which keeps the types but makes a page hard to read once it is longer than a few elements.

The syntax follows jte's: `${expr}`, `@if(...)`, `@elseif(...)`, `@else`, `@endif`, `@for(x in xs)`, `@endfor`, and a header of `@import` and `@param` lines.
`@raw` and `@endraw` keep the lines between them as they are, for a `<script>` that uses JavaScript's own `${...}`.
Every directive and value closes on the line where it opens, so the compiler can say which line is wrong without knowing Rust's grammar; inside `${...}` and `@if(...)` it only balances brackets, skipping string and character literals, and leaves the code to Rust's compiler.
A line that holds one directive and nothing else is dropped with its line break, so a template's blocks can be indented without leaving blank lines in the output.

An `.html` template escapes `&`, `<`, `>`, `"` and `'` in every value it prints, unless the value is already `Html`; a `.txt` template prints values as they are, for mail and other text.
That makes a value safe in an element's text and in a quoted attribute, and not in an unquoted attribute, a script, a style or a URL, which the template has to avoid.
`Html::trusted` is the one way to make markup that isn't escaped, and its name says who answers for it.
The crate isn't called `kera-html`, since the compiler and `Render` serve text templates as well and only the escaping is HTML's.

Rattle has no procedural macros and no build scripts, so Bazel runs the compiler, `//kera-template/compiler`, a Rattle program.
Rattle looks for a module's file beside the crate's root, and a generated file sits under `bazel-bin`, so `template_sources` in `kera-template/templates.bzl` copies `src/` there and writes the module beside the copy, and the crate's `root` is the copy's.
The compiler's errors then name the copy, whose path after the macro's name is the same as after `src/`.
The compiler is in the genrule's `srcs`, not its `tools`: as a tool, Bazel built it in the exec configuration and proved Rattle's standard library again there, for more than ten minutes; Rattle builds only for x86-64 Linux, where the build runs too, so the target's build serves.

The compiler's tests cover the syntax and the code it writes, and `kera-template/check` compiles two templates with the macro and tests what they print.
### What is proved about escaping

A page is safe only as far as `escape_html` is right, so it is plain Rattle with contracts, in `kera-template/src/escape.rt`, which the build proves (#22).
The rest of the crate, `Html`, `Render` and the compiler, is dialect code, proved memory safe with no functional contract.

- **It writes what its twin says.**
  `out.new ≡ out.old ++ escape text`, where `escape` in `specs/Escape.antt` replaces each of the five bytes by its reference and keeps every other byte.
  The twin works on bytes, not characters, since every byte of a character beyond ASCII is 128 or more; the code goes a character at a time, and a lemma shows that the two agree for any character.
- **The output is safe, for any text.**
  `Safe (escape text)`: read from the start, every `&` begins one of `&amp;`, `&lt;`, `&gt;`, `&quot;` and `&#39;`, and none of `<`, `>`, `"` and `'` stands outside them.
  A reader of HTML then takes the output as characters only, whichever references it knows besides these five.
- **The output decodes back.**
  `decode (escape text) ≡ text`, where `decode` turns the five references into their characters and keeps every other byte, a `&` that begins none of them included.
  Both clauses hold of any bytes, UTF-8 or not, so they need no `requires`, and `Html::escape` and `Render::render_html`, which are dialect code, call it as before.
- **What it doesn't say.**
  That the output is safe in an unquoted attribute, a `<script>`, a `<style>` or a URL: it isn't, and a template has to keep values out of them.
- **Planted bugs were refused.**
  With the `'` case dropped from the code alone, the build refused `escape_char`'s contract; dropped from the code and from the twin alike, so that the first clause still held, it refused the `'` case of the lemma that `Safe` rests on.
- **The proof is short.**
  `proofs/Escape.antt` has four lemmas by induction and six by cases: one splits a byte into the five and the rest, and the others use it.
  `decode` and `Safe` skip the bytes of a reference with a count, so they recur on the list and need no measure.
