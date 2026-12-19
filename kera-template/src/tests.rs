use crate::*;

fn html_of<T: Render>(value: T) -> String {
    let mut out = String::new();
    value.render_html(&mut out);
    out
}

fn text_of<T: Render>(value: T) -> String {
    let mut out = String::new();
    value.render_text(&mut out);
    out
}

#[test]
fn escapes_the_five_characters() {
    assert_eq!(Html::escape(r#"<a href="x" title='y'>Tom & Jerry</a>"#).as_str(), "&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;Tom &amp; Jerry&lt;/a&gt;");
    assert_eq!(Html::escape("plain, café ☕").as_str(), "plain, café ☕");
    assert_eq!(Html::escape("").as_str(), "");
}

#[test]
fn renders_text_escaped_and_html_as_it_is() {
    assert_eq!(html_of("<b>"), "&lt;b&gt;");
    assert_eq!(html_of("<b>".to_string()), "&lt;b&gt;");
    assert_eq!(html_of(&"<b>".to_string()), "&lt;b&gt;");
    assert_eq!(html_of(Html::trusted("<b>".to_string())), "<b>");
    assert_eq!(html_of(&Html::trusted("<b>".to_string())), "<b>");
    assert_eq!(html_of('<'), "&lt;");
}

#[test]
fn renders_text_as_it_is() {
    assert_eq!(text_of("<b>"), "<b>");
    assert_eq!(text_of(Html::escape("<b>")), "&lt;b&gt;");
}

#[test]
fn renders_numbers_booleans_and_options() {
    assert_eq!(html_of(-42i64), "-42");
    assert_eq!(html_of(7usize), "7");
    assert_eq!(html_of(1.5f64), "1.5");
    assert_eq!(html_of(true), "true");
    assert_eq!(html_of(Some("<i>")), "&lt;i&gt;");
    assert_eq!(html_of(None::<i64>), "");
}
