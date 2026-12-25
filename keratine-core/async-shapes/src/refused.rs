//! What the compiler refuses of a handler for `App::get_async` (#193): each has its error above it. The first two hide the last two, so comment
//! them out to see those.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use keratine::{Answering, App, HandlerResult, Request, Response, Timer};

async fn quote(req: &Request) -> HandlerResult {
    Ok(Response::text(req.path()))
}

async fn guards(count: Arc<Mutex<u32>>, timer: Timer) -> HandlerResult {
    let mut held = count.lock().unwrap();
    timer.sleep(Duration::from_millis(1)).await;
    *held += 1;
    Ok(Response::text("counted"))
}

fn main() {
    let mut app = App::new();
    // An `async fn` as it is, with no box: "`fn(&Request) -> future` doesn't implement `Fn<(&Request,), Output = PinBox<..>>`".
    app.get_async("/quote", quote);
    // An `async` closure: "expected `PinBox<..>`, found `{async block}`".
    app.get_async("/closure", async |req: &Request| quote(req).await);
    // A state that the closure keeps, lent to the future: "a lifetime may not live long enough". `with_async` clones it.
    let word = String::from("word");
    app.get_async("/word", move |_: &Request| Box::pin(async { Ok(Response::text(word.as_str())) }));
    // A lock held over a wait: "this holds a value from `guards`, but `MutexGuard<u32>` doesn't implement `Send`".
    let count = Arc::new(Mutex::new(0));
    let timer = Timer::start().unwrap();
    app.get_async("/count", move |_: &Request| -> Answering<'_> { Box::pin(guards(count.clone(), timer.clone())) });
}
