//! A JSON value, a parser and a writer.
//!
//! Nothing here reflects over a type. A type says how it becomes JSON by implementing `ToJson`, and how it is read
//! back by implementing `FromJson`, so what runs is what that code says.

mod convert;
mod error;
mod parse;
mod value;
mod write;

pub use convert::{FromJson, ToJson};
pub use error::JsonError;
pub use value::Json;

#[cfg(test)]
mod tests;
