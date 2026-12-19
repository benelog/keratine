//! Templates compiled at build time, and tests of what they print.

mod templates;

/// A line of an order, which the templates print.
pub struct Item {
    pub name: String,
    pub count: u32,
    pub cents: i64,
}

#[cfg(test)]
mod tests;
