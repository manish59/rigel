//! Connect timing of one backend call, noted where a connection is opened or reused and
//! handed to the step timeline through [`rigel_script::call_info`].

use std::cell::Cell;
use std::future::Future;
use std::time::Duration;

use rigel_script::call_info::ConnectNote;

tokio::task_local! {
    static NOTE: Cell<Option<ConnectNote>>;
}

/// Run `f` and return what it noted about its connections.
pub(crate) async fn scoped<F: Future>(f: F) -> (F::Output, Option<ConnectNote>) {
    NOTE.scope(Cell::new(None), async {
        let out = f.await;
        (out, NOTE.with(Cell::take))
    })
    .await
}

/// Note that the running call opened a connection in `took`, or reused one.
pub(crate) fn note(took: Duration, reused: bool) {
    let _ = NOTE.try_with(|c| {
        let next = match c.take() {
            // Several connections in one call: the time adds up, "reused" needs all of them.
            Some(prev) => ConnectNote {
                took: prev.took + took,
                reused: prev.reused && reused,
            },
            None => ConnectNote { took, reused },
        };
        c.set(Some(next));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn notes_are_per_call_and_combine() {
        let ((), n) = scoped(async {
            note(Duration::from_millis(30), false);
            note(Duration::ZERO, true);
        })
        .await;
        let n = n.unwrap();
        assert_eq!(n.took, Duration::from_millis(30));
        assert!(!n.reused);
        // Outside a call nothing is recorded and nothing panics.
        note(Duration::from_millis(1), false);
        let ((), none) = scoped(async {}).await;
        assert!(none.is_none());
    }
}
