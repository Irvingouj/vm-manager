//! Driving a hyper client connection beside the answer that is read from it.

use std::future::Future;

/// Drives `connection` beside `answer` until `answer` is there, and returns
/// it. The connection is dropped with this future: nothing is spawned. The
/// connection ending first ends the answer too, with its own error; until
/// then both are driven here.
pub async fn until_answered<C, A>(connection: C, answer: A) -> A::Output
where
    C: Future,
    A: Future,
{
    tokio::pin!(connection);
    tokio::pin!(answer);
    let mut connection_over = false;
    loop {
        tokio::select! {
            answered = &mut answer => return answered,
            _ = &mut connection, if !connection_over => connection_over = true,
        }
    }
}
