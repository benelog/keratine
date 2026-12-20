//! What templates compiled by `kera-template/compiler` call when they run: `Html`, escaping, and `Render`.
//!
//! A template becomes a Rust function at build time, with its parameters typed as the template declares them, so a
//! misspelt name is a compile error and nothing is looked up by name at run time.
//! An `.html` template escapes every value it prints unless the value is already `Html`; a `.txt` template prints
//! values as they are.

#![targets("x86_64-linux")]

mod escape;
mod html;
mod render;

pub use escape::escape_html;
pub use html::Html;
pub use render::Render;

#[cfg(test)]
mod tests;
