use crate::escape::escape_html;
use crate::html::Html;

/// A value that a template can print with `${...}`.
///
/// `render_text` writes the value as text; `render_html` writes it as markup, which for anything but `Html` is
/// the text escaped.
/// A type of the application's own implements `render_text`, and gets `render_html` with it.
pub trait Render {
    fn render_text(&self, out: &mut String);

    fn render_html(&self, out: &mut String) {
        let mut text = String::new();
        self.render_text(&mut text);
        escape_html(&text, out);
    }
}

impl Render for Html {
    fn render_text(&self, out: &mut String) {
        out.push_str(self.as_str());
    }

    fn render_html(&self, out: &mut String) {
        out.push_str(self.as_str());
    }
}

impl Render for &str {
    fn render_text(&self, out: &mut String) {
        out.push_str(self);
    }

    fn render_html(&self, out: &mut String) {
        escape_html(self, out);
    }
}

impl Render for String {
    fn render_text(&self, out: &mut String) {
        out.push_str(self);
    }

    fn render_html(&self, out: &mut String) {
        escape_html(self, out);
    }
}

/// A reference prints what it points to, so `${name}` works whether `name` is a value or a reference.
impl<T: Render> Render for &T {
    fn render_text(&self, out: &mut String) {
        T::render_text(*self, out);
    }

    fn render_html(&self, out: &mut String) {
        T::render_html(*self, out);
    }
}

/// `None` prints nothing.
impl<T: Render> Render for Option<T> {
    fn render_text(&self, out: &mut String) {
        if let Some(value) = self {
            value.render_text(out);
        }
    }

    fn render_html(&self, out: &mut String) {
        if let Some(value) = self {
            value.render_html(out);
        }
    }
}

/// Numbers, `bool` and `char` print as `Display` does, and as HTML escaped like any text, which only a `char` can need.
macro_rules! render_display {
    ($($t:ty),*) => {
        $(
            impl Render for $t {
                fn render_text(&self, out: &mut String) {
                    out.push_str(&self.to_string());
                }
            }
        )*
    };
}

render_display!(i8, i16, i32, i64, u8, u16, u32, u64, usize, isize, f32, f64, bool, char);
