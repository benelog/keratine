//! Shapes of an API for async handlers, tried outside the server (#193).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

pub struct Request {
    path: String,
}

pub type Answer = Result<String, String>;
pub type Pending<'a> = Pin<Box<dyn Future<Output = Answer> + Send + 'a>>;

// ---- 1: a function that boxes its future, which borrows the request

type Boxing = Arc<dyn for<'a> Fn(&'a Request) -> Pending<'a> + Send + Sync>;

/// Owns the request that the handler borrows.
fn begin(handler: Boxing, req: Request) -> Pin<Box<dyn Future<Output = (Request, Answer)> + Send>> {
    Box::pin(async move {
        let answer = handler(&req).await;
        (req, answer)
    })
}

fn register<F: for<'a> Fn(&'a Request) -> Pending<'a> + Send + Sync + 'static>(handler: F) -> Boxing {
    Arc::new(handler)
}

fn slow_boxed(req: &Request) -> Pending<'_> {
    Box::pin(slow(req))
}

// ---- 2: an `async fn` of a request that it shares

type Shared = Arc<dyn Fn(Arc<Request>) -> Pending<'static> + Send + Sync>;

fn register_shared<F, Made>(handler: F) -> Shared
where
    F: Fn(Arc<Request>) -> Made + Send + Sync + 'static,
    Made: Future<Output = Answer> + Send + 'static,
{
    Arc::new(move |req: Arc<Request>| {
        let made: Pending<'static> = Box::pin(handler(req));
        made
    })
}

async fn slow_shared(req: Arc<Request>) -> Answer {
    slow(&req).await
}

// ----

async fn pause() {
    let mut has_paused = false;
    std::future::poll_fn(move |_| {
        if has_paused {
            Poll::Ready(())
        } else {
            has_paused = true;
            Poll::Pending
        }
    })
    .await
}

async fn slow(req: &Request) -> Answer {
    pause().await;
    Ok(format!("slow {}", req.path))
}

fn run<T>(mut future: Pin<Box<dyn Future<Output = T> + Send>>) -> (u32, T) {
    let mut context = Context::from_waker(Waker::noop());
    let mut polls = 0;
    loop {
        polls += 1;
        if let Poll::Ready(done) = future.as_mut().poll(&mut context) {
            return (polls, done);
        }
    }
}

fn main() {
    let (polls, (req, answer)) = run(begin(register(slow_boxed), Request { path: String::from("/a") }));
    println!("{} polls, {} -> {:?}", polls, req.path, answer);
    let (polls, (req, answer)) = run(begin(register(|req: &Request| Box::pin(slow(req))), Request { path: String::from("/b") }));
    println!("{} polls, {} -> {:?}", polls, req.path, answer);
    let suffix = String::from("!");
    let shared = register_shared(move |req: Arc<Request>| {
        let suffix = suffix.clone();
        async move { Ok(slow(&req).await? + &suffix) }
    });
    println!("{:?}", run(shared(Arc::new(Request { path: String::from("/c") }))));
    println!("{:?}", run(register_shared(slow_shared)(Arc::new(Request { path: String::from("/d") }))));
}
