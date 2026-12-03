//! Small helpers shared across `net-core` (SPEC §10.5).

use std::any::Any;
use std::future::Future;
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard};
use std::task::{Context, Poll};

/// Fill `bytes` from the OS CSPRNG via `/dev/urandom`.
///
/// This stays dependency-free because it is the only random source in
/// `net-core`. Failure handling deliberately differs per caller: join nonces
/// must fail closed (a reservation nonce is security-relevant), while the
/// engine instance id has a defensive mixed fallback so a broken `/dev/urandom`
/// does not prevent startup.
pub(crate) fn fill_os_random(bytes: &mut [u8]) -> std::io::Result<()> {
    std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(bytes))
}

/// Lock a mutex, recovering the value if a previous holder panicked.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Future wrapper that catches a panic raised while it is polled.
struct CatchUnwind<F: Future>(Pin<Box<F>>);

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, String>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = &mut self.get_mut().0;
        match catch_unwind(AssertUnwindSafe(|| inner.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Err(payload) => Poll::Ready(Err(panic_message(payload))),
        }
    }
}

/// Drive `future` to completion, converting a panic into `Err(message)`.
///
/// SPEC §10.5: a panicking task must be best-effort contained so the engine can
/// stop cleanly and the CLI can exit with code 7.
pub(crate) async fn catch_panic<F: Future>(future: F) -> Result<F::Output, String> {
    let result = CatchUnwind(Box::pin(future)).await;
    if let Err(message) = &result {
        tracing::error!(
            event = "panic",
            category = "internal",
            panic = %message,
            "worker task panicked"
        );
    }
    result
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catch_panic_returns_the_value_on_success() {
        assert_eq!(catch_panic(async { 7 }).await, Ok(7));
    }

    #[tokio::test]
    async fn catch_panic_turns_a_panic_into_an_error() {
        let result = catch_panic(async {
            panic!("synthetic task panic");
        })
        .await;
        assert_eq!(result, Err("synthetic task panic".to_string()));
    }

    #[test]
    fn fill_os_random_draws_fresh_bytes() {
        let mut first = [0u8; 16];
        let mut second = [0u8; 16];
        fill_os_random(&mut first).expect("OS randomness");
        fill_os_random(&mut second).expect("OS randomness");
        assert_ne!(first, second, "two OS draws must not repeat");
    }

    #[test]
    fn lock_recovers_from_poisoning() {
        let mutex = Mutex::new(1);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = mutex.lock().unwrap();
            panic!("poison");
        }));
        assert_eq!(*lock(&mutex), 1);
    }
}
