//! A JSON value, a parser and a writer.
//!
//! Nothing here reflects over a type. A type says how it becomes JSON by implementing `ToJson`, and how it is read
//! back by implementing `FromJson`, so what runs is what that code says. For a struct whose fields are its JSON's,
//! `json_fields!` writes both from one list of the fields and their keys, at compile time.

#![targets("x86_64-linux")]

mod convert;
mod error;
mod fields;
mod json;
mod parse;
mod value;
mod write;

pub use convert::{FromJson, ToJson};
pub use error::JsonError;
pub use json::Json;

#[cfg(test)]
mod fields_tests;
#[cfg(test)]
mod tests;
