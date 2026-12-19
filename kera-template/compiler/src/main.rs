//! Compiles templates into one Rust module: `kera_template_compiler OUT.rs TEMPLATE...`.
//!
//! Each `NAME.html` or `NAME.txt` becomes `pub fn NAME(...)`, with the parameters its `@param` lines declare.
//! `templates.bzl` runs this at build time; nobody needs to run it by hand.

mod generate;
mod parse;

use std::fs;
use std::process;

use parse::{name_and_mode, parse, Template};

fn fail(message: &str) -> ! {
    eprintln!("{}", message);
    process::exit(1);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        fail("usage: kera_template_compiler OUT.rs TEMPLATE...");
    }
    let output = &args[1];
    let sources = &args[2..];

    let mut templates: Vec<Template> = Vec::new();
    let mut file_names = Vec::new();
    for path in sources {
        let file_name = match path.rsplit_once('/') {
            Some((_, file_name)) => file_name,
            None => path.as_str(),
        };
        let (name, mode) = match name_and_mode(file_name) {
            Ok(found) => found,
            Err(message) => fail(&format!("{}: {}", path, message)),
        };
        if templates.iter().any(|template| template.name == name) {
            fail(&format!("{}: another template is also called {}", path, name));
        }
        let source = match fs::read_to_string(path) {
            Ok(source) => source,
            Err(problem) => fail(&format!("{}: {}", path, problem)),
        };
        match parse(&name, mode, &source) {
            Ok(template) => templates.push(template),
            Err(problem) => fail(&format!("{}:{}: {}", path, problem.line, problem.message)),
        }
        file_names.push(file_name.to_string());
    }

    if let Err(problem) = fs::write(output, generate::generate(&templates, &file_names)) {
        fail(&format!("{}: {}", output, problem));
    }
}

#[cfg(test)]
mod tests;
