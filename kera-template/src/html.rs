use std::fmt;

/// Appends `text` to `out` with the five characters that HTML gives a meaning replaced by references.
///
/// The result is safe in an element's text and inside a quoted attribute value.
/// It is not safe in an unquoted attribute, inside `<script>` or `<style>`, or as a URL, which could still be `javascript:`.
pub fn escape_html(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
}

/// Markup that is safe to send as it is: escaped text, a template's output, or what a caller vouches for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Html {
    markup: String,
}

impl Html {
    /// Text made safe to place in HTML.
    pub fn escape(text: &str) -> Html {
        let mut markup = String::with_capacity(text.len());
        escape_html(text, &mut markup);
        Html { markup }
    }

    /// Markup that the caller vouches for, which a template prints without escaping.
    /// Never pass it text that came from a request or a database.
    pub fn trusted(markup: String) -> Html {
        Html { markup }
    }

    pub fn as_str(&self) -> &str {
        &self.markup
    }

    pub fn into_string(self) -> String {
        self.markup
    }
}

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.markup)
    }
}

impl From<Html> for String {
    fn from(html: Html) -> String {
        html.markup
    }
}
