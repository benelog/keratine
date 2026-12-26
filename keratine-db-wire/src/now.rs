//! Takes the result out of a future that has nothing to wait for.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use keratine_db::DbError;

/// What `future` gives at its first poll, for a future whose only waits are those of a `Wire` that blocks, which it does
/// inside the poll.
///
/// A future that waits for anything else is dropped, and this is an error of the kind `Connection`: that is a bug in the
/// driver, whose exchange may be half done.
pub fn now<T, F: Future<Output = Result<T, DbError>>>(future: F) -> Result<T, DbError> {
    let mut future = pin!(future);
    match future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => result,
        Poll::Pending => Err(DbError::connection("a call of a driver that blocks had to wait for something else than its socket")),
    }
}
