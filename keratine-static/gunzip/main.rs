//! Writes the body that `StaticFiles` sends for `PATH` of the tests' files to a client that takes gzip, so that
//! `gunzip_test.sh` can check with `gunzip` that it is the file. It fails unless the body went as gzip.

use std::io::Write;

use keratine::{Method, Request};
use keratine_static::StaticFiles;

fn run(path: &str) -> Result<Vec<u8>, String> {
    let files = StaticFiles::new(keratine_static_testdata_gzip::files());
    let request = Request::new(Method::Get, "/").with_header("Accept-Encoding", "gzip");
    let response = files.serve_path(&request, path).map_err(|_| format!("no file {}", path))?;
    if response.header("Content-Encoding") != Some("gzip") {
        return Err(format!("{} didn't go as gzip", path));
    }
    let body = response.body().ok_or_else(|| format!("{} has no body in memory", path))?;
    Ok(body.to_vec())
}

fn main() {
    let path = std::env::args().nth(1).unwrap_or_default();
    let written = run(&path).and_then(|body| std::io::stdout().write_all(&body).map_err(|error| error.to_string()));
    if let Err(message) = written {
        let _ = writeln!(std::io::stderr(), "gunzip_body: {}", message);
        std::process::exit(1);
    }
}
