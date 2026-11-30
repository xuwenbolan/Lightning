//! A layer on every HTTP client's connector (see [`NetEnv::http_client`]): before a new
//! connection it waits briefly for the PAC answer of its destination, and afterwards it
//! tells the environment how the connection went, which is what settles a choice between
//! a proxy and direct (crate::select) and makes the next connection fall back when the
//! chosen route failed.
//!
//! reqwest hands a layer the destination in a sealed type that only implements `Debug`
//! (`Unnameable(<uri>)`, `reqwest-0.13.5/src/connect.rs:60`); the URL is read from that.
//! A test below fails if the format ever changes; without a URL the layer does nothing but
//! pass the connection on.

use crate::handle::NetEnv;
use crate::plan::Purpose;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;
use tower::{Layer, Service};
use url::Url;

#[derive(Clone)]
pub(crate) struct ObserveLayer {
    pub(crate) env: NetEnv,
    pub(crate) purpose: Purpose,
}

impl<S> Layer<S> for ObserveLayer {
    type Service = Observe<S>;

    fn layer(&self, inner: S) -> Observe<S> {
        Observe {
            inner,
            env: self.env.clone(),
            purpose: self.purpose,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Observe<S> {
    inner: S,
    env: NetEnv,
    purpose: Purpose,
}

/// The destination in reqwest's `Unnameable(<uri>)`.
pub(crate) fn destination_of(request: &impl std::fmt::Debug) -> Option<Url> {
    let text = format!("{request:?}");
    let uri = text.strip_prefix("Unnameable(")?.strip_suffix(')')?;
    Url::parse(uri).ok()
}

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

impl<S, R> Service<R> for Observe<S>
where
    S: Service<R> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
    S::Error: Send + 'static,
    R: std::fmt::Debug + Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = BoxFuture<Result<S::Response, S::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: R) -> Self::Future {
        // The instance that was polled ready is the one that is called.
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let env = self.env.clone();
        let purpose = self.purpose;
        let url = destination_of(&request);
        Box::pin(async move {
            let Some(url) = url else {
                return inner.call(request).await;
            };
            env.prepare_pac(purpose, &url).await;
            let decided = env.decide(purpose, &url);
            let started = Instant::now();
            let result = inner.call(request).await;
            env.observe_connection(&decided, result.is_ok(), started.elapsed());
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What reqwest's `#[derive(Debug)] struct Unnameable(Uri)` prints (`Uri`'s `Debug` is
    /// its `Display`). The client tests in `tests.rs` check the real one end to end.
    struct Unnameable(&'static str);

    impl std::fmt::Debug for Unnameable {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "Unnameable({})", self.0)
        }
    }

    #[test]
    fn the_destination_is_read_from_the_debug_form() {
        let request = Unnameable("https://dav.example.com:8443/");
        assert_eq!(
            destination_of(&request).unwrap().as_str(),
            "https://dav.example.com:8443/"
        );
        assert_eq!(destination_of(&"something else"), None);
    }
}
