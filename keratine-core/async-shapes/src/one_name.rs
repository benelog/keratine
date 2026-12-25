//! One name, `get`, for a plain handler and an async one (#193).

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

pub struct Request {
    path: String,
}

pub type Answer = Result<String, String>;
pub type Pending<'a> = Pin<Box<dyn Future<Output = Answer> + Send + 'a>>;

pub enum Handler {
    Whole(Box<dyn Fn(&Request) -> Answer + Send + Sync>),
    Later(Box<dyn for<'a> Fn(&'a Request) -> Pending<'a> + Send + Sync>),
}

pub struct Plain;
pub struct Async;

/// `Kind` tells the two impls apart, and is inferred.
pub trait IntoHandler<Kind> {
    fn into_handler(self) -> Handler;
}

impl<F: Fn(&Request) -> Answer + Send + Sync + 'static> IntoHandler<Plain> for F {
    fn into_handler(self) -> Handler {
        Handler::Whole(Box::new(self))
    }
}

impl<F: for<'a> Fn(&'a Request) -> Pending<'a> + Send + Sync + 'static> IntoHandler<Async> for F {
    fn into_handler(self) -> Handler {
        Handler::Later(Box::new(self))
    }
}

fn get<Kind, H: IntoHandler<Kind>>(handler: H) -> Handler {
    handler.into_handler()
}

fn plain(req: &Request) -> Answer {
    Ok(format!("plain {}", req.path))
}

async fn slow(req: &Request) -> Answer {
    Ok(format!("slow {}", req.path))
}

fn boxed(req: &Request) -> Pending<'_> {
    Box::pin(slow(req))
}

fn show(handler: Handler) {
    let req = Request { path: String::from("/a") };
    match handler {
        Handler::Whole(handler) => println!("{:?}", handler(&req)),
        Handler::Later(handler) => match handler(&req).as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(answer) => println!("{:?}", answer),
            Poll::Pending => println!("pending"),
        },
    }
}

fn main() {
    show(get(plain));
    show(get(boxed));
    show(get(|req: &Request| Ok(format!("closure {}", req.path))));
}
