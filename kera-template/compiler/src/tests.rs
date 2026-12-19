use crate::generate::generate;
use crate::parse::{name_and_mode, parse, Mode, Node, Param, Template, TemplateError};

fn body(source: &str) -> Vec<Node> {
    parse("page", Mode::Html, source).unwrap().nodes
}

fn text(text: &str) -> Node {
    Node::Text(text.to_string())
}

fn failure(source: &str) -> TemplateError {
    parse("page", Mode::Html, source).unwrap_err()
}

#[test]
fn names_functions_after_files() {
    assert_eq!(name_and_mode("index.html"), Ok(("index".to_string(), Mode::Html)));
    assert_eq!(name_and_mode("welcome-mail.txt"), Ok(("welcome_mail".to_string(), Mode::Text)));
    assert!(name_and_mode("index.htm").is_err());
    assert!(name_and_mode("2fa.html").is_err());
    assert!(name_and_mode("for.html").is_err());
    assert!(name_and_mode("a b.html").is_err());
}

#[test]
fn reads_the_header() {
    let template = parse("page", Mode::Html, "\n@import crate::todo::Todo;\n@param todos: &[Todo]\n@param title :  &str\n\n<p>\n").unwrap();
    assert_eq!(template.imports, vec!["crate::todo::Todo".to_string()]);
    assert_eq!(
        template.params,
        vec![Param { name: "todos".to_string(), ty: "&[Todo]".to_string() }, Param { name: "title".to_string(), ty: "&str".to_string() }]
    );
    assert_eq!(template.nodes, vec![text("<p>\n")]);
}

#[test]
fn an_import_after_the_header_is_text() {
    assert_eq!(body("<style>\n@import url(a.css);\n</style>"), vec![text("<style>\n@import url(a.css);\n</style>")]);
}

#[test]
fn finds_values_with_brackets_and_strings_inside() {
    assert_eq!(
        body("<b>${user.name}</b> ${ format!(\"{}}\", '}') }$5 @ home"),
        vec![
            text("<b>"),
            Node::Value("user.name".to_string()),
            text("</b> "),
            Node::Value("format!(\"{}}\", '}')".to_string()),
            text("$5 @ home"),
        ]
    );
}

#[test]
fn reads_text_that_is_not_ascii() {
    assert_eq!(
        body("${n} × ${name} — ☕@if(a)é@endif\n"),
        vec![
            Node::Value("n".to_string()),
            text(" × "),
            Node::Value("name".to_string()),
            text(" — ☕"),
            Node::If("a".to_string()),
            text("é"),
            Node::EndIf,
            text("\n"),
        ]
    );
}

#[test]
fn a_directive_alone_on_its_line_leaves_no_line() {
    assert_eq!(
        body("<ul>\n  @for(item in items)\n  <li>${item}</li>\n  @endfor\n</ul>\n"),
        vec![
            text("<ul>\n"),
            Node::For("item in items".to_string()),
            text("  <li>"),
            Node::Value("item".to_string()),
            text("</li>\n"),
            Node::EndFor,
            text("</ul>\n"),
        ]
    );
}

#[test]
fn directives_inside_a_line_keep_the_text_around_them() {
    assert_eq!(
        body("<li@if(done) class=\"done\"@elseif(late) class=\"late\"@else class=\"open\"@endif>\n"),
        vec![
            text("<li"),
            Node::If("done".to_string()),
            text(" class=\"done\""),
            Node::ElseIf("late".to_string()),
            text(" class=\"late\""),
            Node::Else,
            text(" class=\"open\""),
            Node::EndIf,
            text(">\n"),
        ]
    );
}

#[test]
fn keeps_raw_lines_as_they_are() {
    assert_eq!(body("<script>\n@raw\nlet a = `${b}`; // @if(x)\n@endraw\n</script>\n"), vec![text("<script>\nlet a = `${b}`; // @if(x)\n</script>\n")]);
}

#[test]
fn leaves_unknown_at_signs_and_words_that_only_start_like_directives() {
    assert_eq!(body("mail@example.com @elsewhere @media @endifs\n"), vec![text("mail@example.com @elsewhere @media @endifs\n")]);
}

#[test]
fn reports_where_a_template_is_wrong() {
    assert_eq!(failure("a\n${name\n"), TemplateError { line: 2, message: "${ is not closed on its line".to_string() });
    assert_eq!(failure("${ }").message, "${} is empty");
    assert_eq!(failure("@if(a)\n@for(x in y)\n@endif\n"), TemplateError { line: 3, message: "@endif closes the @for of line 2".to_string() });
    assert_eq!(failure("x\n@if(a)\n").line, 2);
    assert_eq!(failure("@else\n").message, "@else has no @if to belong to");
    assert_eq!(failure("@if(a)\n@else\n@elseif(b)\n@endif\n").message, "@elseif comes after @else");
    assert_eq!(failure("@endfor\n").message, "@endfor has no @for to close");
    assert_eq!(failure("@for(items)\n@endfor\n").message, "@for is written `@for(item in items)`");
    assert_eq!(failure("@raw\nx\n").line, 1);
    assert_eq!(failure("a @raw\n").message, "@raw and @endraw each stand alone on their line");
    assert_eq!(failure("@param 1x: i64\n").message, "`1x` can't name a parameter");
    assert_eq!(failure("@param a: i64\n@param a: i64\n").line, 2);
}

#[test]
fn generates_a_function_per_template() {
    let page = parse("page", Mode::Html, "@import crate::User\n@param users: &[User]\n@for(user in users)\n<p@if(user.admin) class=\"admin\"@endif>${user.name}</p>\n@endfor\n").unwrap();
    let mail = Template {
        name: "mail".to_string(),
        mode: Mode::Text,
        imports: vec!["crate::User".to_string()],
        params: vec![Param { name: "name".to_string(), ty: "&str".to_string() }],
        nodes: vec![text("Hi \"\\"), Node::Value("name".to_string()), text("\n")],
    };
    let expected = r#"// Generated by kera-template from page.html, mail.txt. Edit the templates, not this file.

use crate::User;

pub fn page(users: &[User]) -> kera_template::Html {
    let mut __out = String::new();
    for user in users {
        __out.push_str("<p");
        if user.admin {
            __out.push_str(" class=\"admin\"");
        }
        __out.push_str(">");
        kera_template::Render::render_html(&(user.name), &mut __out);
        __out.push_str("</p>\n");
    }
    kera_template::Html::trusted(__out)
}

pub fn mail(name: &str) -> String {
    let mut __out = String::new();
    __out.push_str("Hi \"\\");
    kera_template::Render::render_text(&(name), &mut __out);
    __out.push_str("\n");
    __out
}
"#;
    assert_eq!(generate(&[page, mail], &["page.html".to_string(), "mail.txt".to_string()]), expected);
}
