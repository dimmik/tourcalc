//! Push notifications from the Worker: made by the server's own code (`WebPush` - VAPID,
//! RFC 8291 encryption) and sent with `fetch`, the one HTTP client a Worker has (reqwest
//! does not build for wasm). Counted the same way, so `/api/Info/version` shows the same.

use tc_server::push::{Notifier, PushStats, Sent, WebPush};
use tc_server::subscriptions::Subscription;
use worker::{Fetch, Headers, Method, Request, RequestInit};

pub struct FetchPush(pub WebPush);

#[async_trait::async_trait]
impl Notifier for FetchPush {
    fn public_key(&self) -> &str {
        self.0.public_key()
    }

    fn stats(&self) -> Option<&PushStats> {
        self.0.stats()
    }

    async fn notify(&self, subscribers: Vec<Subscription>, tour_id: &str, message: &str) -> Vec<Subscription> {
        // A JS promise is not `Send`; a Worker has one thread, so wrapping it is sound.
        self.0.notify_with(subscribers, tour_id, message, |r| worker::send::SendFuture::new(send(r))).await
    }
}

/// One notification, as the push service expects it: a POST with the headers `WebPush`
/// made (encryption, VAPID, TTL) and the encrypted body.
async fn send(request: http::Request<Vec<u8>>) -> Sent {
    let (parts, body) = request.into_parts();
    let headers = Headers::new();
    for (name, value) in parts.headers.iter() {
        if let Ok(v) = value.to_str() {
            headers.set(name.as_str(), v).map_err(|e| e.to_string())?;
        }
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(worker::js_sys::Uint8Array::from(body.as_slice()).into()));
    let request = Request::new_with_init(&parts.uri.to_string(), &init).map_err(|e| e.to_string())?;
    Fetch::Request(request).send().await.map(|r| r.status_code()).map_err(|e| e.to_string())
}
