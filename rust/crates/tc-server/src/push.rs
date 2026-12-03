//! Telling a browser that a tour changed, while nobody has it open.
//!
//! Two halves, and they are split where the dependencies force them to be.
//!
//! **Preparing the message** is pure Rust and always built: a VAPID signature proving the
//! notification comes from this server, and a body encrypted for that one subscription with
//! the keys it handed over (RFC 8291 - the push service forwards it and cannot read it).
//!
//! **Sending it** is an outbound HTTPS request, which means a TLS stack, which means C or
//! assembly in a build that has none. So it lives behind `--features push`. Without the
//! feature the message is still prepared and the fact that it would have gone is logged,
//! which is enough to see that the plumbing works and honest about what did not happen.

use crate::subscriptions::Subscription;

/// Anything that can tell subscribers about a change.
#[async_trait::async_trait]
pub trait Notifier: Send + Sync {
    /// The VAPID public key a browser needs in order to subscribe.
    fn public_key(&self) -> &str;
    /// Tells everybody subscribed to this tour.
    ///
    /// Answers with the subscriptions the push service says are finished with - a browser
    /// that withdrew permission, an installation that is gone. They are no longer a list in
    /// memory that a restart tidies up: they are rows, and rows that nobody removes are
    /// rows that are tried again on every save for ever.
    async fn notify(
        &self,
        subscribers: Vec<Subscription>,
        tour_id: &str,
        message: &str,
    ) -> Vec<Subscription>;

    /// What has come of the notifications sent since start, for `/api/Info/version`. Only a
    /// notifier that really sends keeps any.
    fn stats(&self) -> Option<&PushStats> {
        None
    }
}

/// What came of the notifications sent since start: whether they reached the push services,
/// and the last thing that went wrong. Counts and times only - `/api/Info/version`, where
/// they are shown, is open to anybody, so no tour, message or subscription is kept here.
///
/// For the question "I changed the tour and nothing came": a save that had subscribers
/// shows in `saves_told`, and each of its notifications in one of the outcomes. What the
/// phone then does with a delivered one is beyond the server's sight.
#[derive(Default)]
pub struct PushStats {
    /// Saves that had somebody to tell, and when the last one was.
    pub saves_told: std::sync::atomic::AtomicU64,
    pub last_told: std::sync::Mutex<String>,
    /// Accepted by the push service (a 2xx).
    pub delivered: std::sync::atomic::AtomicU64,
    /// Answered with anything else but "gone" - a refused key, a rate limit, an error.
    pub refused: std::sync::atomic::AtomicU64,
    /// No answer at all: the network, a timeout.
    pub unreachable: std::sync::atomic::AtomicU64,
    /// Never sent: the request could not be made - a subscription whose keys cannot be used.
    pub unprepared: std::sync::atomic::AtomicU64,
    /// "When, which push service, what it said" for the last refusal or silence.
    pub last_problem: std::sync::Mutex<String>,
}

impl PushStats {
    fn count(&self, counter: &std::sync::atomic::AtomicU64) {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg_attr(not(feature = "push-prepare"), allow(dead_code))]
    fn problem(&self, endpoint: &str, what: &str) {
        // The push service's host, not the endpoint: the rest of it is the subscription.
        let host = endpoint
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or("?");
        if let Ok(mut last) = self.last_problem.lock() {
            *last = format!("{} {host} {what}", crate::fields::now_stamp());
        }
    }

    pub fn told(&self, subscribers: usize) {
        self.count(&self.saves_told);
        if let Ok(mut last) = self.last_told.lock() {
            *last = format!("{} to {subscribers}", crate::fields::now_stamp());
        }
    }

    pub fn as_json(&self) -> serde_json::Value {
        use std::sync::atomic::Ordering::Relaxed;
        let text = |m: &std::sync::Mutex<String>| m.lock().map(|s| s.clone()).unwrap_or_default();
        serde_json::json!({
            "savesTold": self.saves_told.load(Relaxed),
            "lastTold": text(&self.last_told),
            "delivered": self.delivered.load(Relaxed),
            "refused": self.refused.load(Relaxed),
            "unreachable": self.unreachable.load(Relaxed),
            "unprepared": self.unprepared.load(Relaxed),
            "lastProblem": text(&self.last_problem),
        })
    }
}

/// What came of one delivery. Only two answers matter to the caller: the subscription is
/// still worth keeping, or the push service has said it is not.
#[cfg_attr(not(feature = "push-prepare"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Delivery {
    Sent,
    Gone,
}

/// A server with no push keys configured. Answers with an empty key, which is what the C#
/// does when the setting is missing, and tells nobody anything.
pub struct Silent;

#[async_trait::async_trait]
impl Notifier for Silent {
    fn public_key(&self) -> &str {
        ""
    }
    async fn notify(
        &self,
        _subscribers: Vec<Subscription>,
        _tour_id: &str,
        _message: &str,
    ) -> Vec<Subscription> {
        Vec::new()
    }
}

/// The real one.
pub struct WebPush {
    public_key: String,
    /// Both are read only when there is something to sign and send with them, which is
    /// behind `--features push`; without it the server still holds them, still answers with
    /// the public one, and simply has nothing to do with the rest.
    #[cfg_attr(not(feature = "push-prepare"), allow(dead_code))]
    private_key: String,
    /// Who to contact about this server, as the push services ask.
    #[cfg_attr(not(feature = "push-prepare"), allow(dead_code))]
    contact: String,
    stats: PushStats,
}

impl WebPush {
    /// Built only when both keys are configured; otherwise the server is [`Silent`].
    pub fn new(public_key: &str, private_key: &str, contact: &str) -> Option<WebPush> {
        if public_key.trim().is_empty() || private_key.trim().is_empty() {
            return None;
        }
        Some(WebPush {
            public_key: public_key.trim().to_owned(),
            private_key: private_key.trim().to_owned(),
            contact: if contact.trim().is_empty() {
                "mailto:nobody@example.org".to_owned()
            } else {
                contact.trim().to_owned()
            },
            stats: PushStats::default(),
        })
    }

    /// The payload the client's service worker expects: what changed, and where.
    pub fn payload(tour_id: &str, message: &str) -> String {
        serde_json::json!({ "message": message, "tourId": tour_id }).to_string()
    }
}

#[async_trait::async_trait]
impl Notifier for WebPush {
    fn public_key(&self) -> &str {
        &self.public_key
    }

    fn stats(&self) -> Option<&PushStats> {
        Some(&self.stats)
    }

    #[cfg(feature = "push")]
    async fn notify(
        &self,
        subscribers: Vec<Subscription>,
        tour_id: &str,
        message: &str,
    ) -> Vec<Subscription> {
        self.notify_with(subscribers, tour_id, message, send_with_reqwest).await
    }

    #[cfg(not(feature = "push"))]
    async fn notify(
        &self,
        subscribers: Vec<Subscription>,
        _tour_id: &str,
        _message: &str,
    ) -> Vec<Subscription> {
        for sub in &subscribers {
            tracing::info!(
                "would notify {} - built without --features push, so nothing was sent",
                sub.url
            );
        }
        Vec::new()
    }
}

/// A push service's answer to one notification: its HTTP status, or why there was none.
pub type Sent = Result<u16, String>;

/// Preparing and counting, apart from sending: `--features push-prepare` builds this without
/// an HTTP client - the Cloudflare Worker sends with `fetch` instead (`cloudflare/worker`).
#[cfg(feature = "push-prepare")]
impl WebPush {
    /// Tells everybody subscribed, sending each notification with `send` - reqwest on the
    /// server, `fetch` in the Worker - and answers the subscriptions the push services say
    /// are finished with. Best-effort on purpose: a push service that is down, or a
    /// subscription the browser has withdrawn, must not fail somebody's save.
    pub async fn notify_with<F, Fut>(
        &self,
        subscribers: Vec<Subscription>,
        tour_id: &str,
        message: &str,
        send: F,
    ) -> Vec<Subscription>
    where
        F: Fn(http::Request<Vec<u8>>) -> Fut + Sync,
        Fut: std::future::Future<Output = Sent> + Send,
    {
        use futures_util::StreamExt;
        if subscribers.is_empty() {
            return Vec::new();
        }
        let payload = WebPush::payload(tour_id, message);
        let send = &send;

        // Several at a time rather than one after another: a phone whose push service is
        // slow used to hold up everybody else's notification, and a busy tour would have a
        // second round of the same errand starting before the first had finished. Eight is
        // enough to make a group of twenty prompt and small enough not to look like a flood
        // to the services themselves.
        const AT_ONCE: usize = 8;
        futures_util::stream::iter(subscribers.into_iter().map(|sub| {
            let payload = payload.clone();
            async move {
                match self.prepare(&sub, &payload) {
                    Ok(request) => {
                        let answer = send(request).await;
                        (self.delivered(&sub, answer) == Delivery::Gone).then_some(sub)
                    }
                    Err(e) => {
                        tracing::warn!("could not prepare a notification for {}: {e}", sub.url);
                        self.stats.count(&self.stats.unprepared);
                        self.stats.problem(&sub.url, "could not prepare");
                        None
                    }
                }
            }
        }))
        .buffer_unordered(AT_ONCE)
        .filter_map(|finished| async move { finished })
        .collect()
        .await
    }

    /// The signed, encrypted request for one subscription. Needs no network.
    fn prepare(&self, sub: &Subscription, payload: &str) -> Result<http::Request<Vec<u8>>, String> {
        use base64::Engine;
        use web_push_native::jwt_simple::algorithms::ES256KeyPair;
        use web_push_native::{Auth, WebPushBuilder};

        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let key_bytes = b64
            .decode(self.private_key.trim_end_matches('='))
            .map_err(|e| format!("the VAPID private key is not base64url: {e}"))?;
        let key = ES256KeyPair::from_bytes(&key_bytes)
            .map_err(|e| format!("the VAPID private key is not a P-256 scalar: {e}"))?;

        let endpoint = sub
            .url
            .parse()
            .map_err(|e| format!("the endpoint is not a URL: {e}"))?;
        let p256dh = b64
            .decode(sub.p256dh.trim_end_matches('='))
            .map_err(|e| format!("p256dh is not base64url: {e}"))?;
        let auth = b64
            .decode(sub.auth.trim_end_matches('='))
            .map_err(|e| format!("auth is not base64url: {e}"))?;
        let auth = Auth::clone_from_slice(&auth);

        // The browser sends its public key in SEC1 form, which is what the push spec calls
        // for; the builder wants it as a key.
        let their_key = p256::PublicKey::from_sec1_bytes(&p256dh)
            .map_err(|e| format!("p256dh is not a public key: {e}"))?;

        let builder =
            WebPushBuilder::new(endpoint, their_key, auth).with_vapid(&key, &self.contact);

        builder
            .build(payload.as_bytes().to_vec())
            .map_err(|e| format!("could not encrypt: {e}"))
    }

    /// What the push service's answer means, counted.
    fn delivered(&self, sub: &Subscription, answer: Sent) -> Delivery {
        match answer {
            Ok(status) if (200..300).contains(&status) => {
                self.stats.count(&self.stats.delivered);
                Delivery::Sent
            }
            // What a push service says when the subscription is finished with: 404 the
            // endpoint never existed, 410 the browser withdrew it. Anything else - the
            // service being down, a rate limit - is temporary and keeps its row.
            Ok(status @ (404 | 410)) => {
                tracing::info!("{} is gone ({status}), forgetting it", sub.url);
                Delivery::Gone
            }
            Ok(status) => {
                tracing::warn!("{} answered {status}", sub.url);
                self.stats.count(&self.stats.refused);
                self.stats.problem(&sub.url, &status.to_string());
                Delivery::Sent
            }
            Err(e) => {
                tracing::warn!("could not reach {}: {e}", sub.url);
                self.stats.count(&self.stats.unreachable);
                self.stats.problem(&sub.url, "no answer");
                Delivery::Sent
            }
        }
    }
}

/// One notification over HTTPS. The timeout is what keeps "down" from meaning "this errand
/// never ends".
#[cfg(feature = "push")]
async fn send_with_reqwest(request: http::Request<Vec<u8>>) -> Sent {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default();
    let (parts, body) = request.into_parts();
    let mut send = client.post(parts.uri.to_string()).body(body);
    for (name, value) in parts.headers.iter() {
        send = send.header(name, value);
    }
    send.send()
        .await
        .map(|r| r.status().as_u16())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_without_keys_is_silent() {
        assert!(WebPush::new("", "key", "mailto:x").is_none());
        assert!(WebPush::new("key", "  ", "mailto:x").is_none());
        assert!(WebPush::new("pub", "priv", "").is_some());
    }

    #[test]
    fn the_payload_is_what_the_service_worker_reads() {
        let payload = WebPush::payload("abc", "Trip : P 'Вася' added");
        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(value["tourId"], "abc");
        assert_eq!(value["message"], "Trip : P 'Вася' added");
    }

    /// The message a real browser subscription would receive: signed, encrypted, addressed.
    #[cfg(feature = "push-prepare")]
    #[test]
    fn a_notification_is_prepared_for_a_real_subscription() {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;

        // The development keys from appsettings.json, and a subscription key pair generated
        // for this test - a browser's p256dh is the public half of one.
        let push = WebPush::new(
            "BIPKQK0SfrIR_RJduu4HuHrq4BdjUH2_qhtq5dKXyIvpuCjy9Q-85pgPJlAdpKzagaFLqEYxHAApCjaV-vwrWj8",
            "UBMrYX_hYpDz_1c-iGrSFS-v-3TtAX7fi68EooymclU",
            "mailto:tourcalc@example.org",
        )
        .expect("keys");

        let secret = p256::SecretKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
        let public = secret.public_key().to_sec1_bytes();

        let sub = Subscription {
            url: "https://push.example.org/send/abc".into(),
            p256dh: b64.encode(&public),
            auth: b64.encode([7u8; 16]),
        };

        let request = push
            .prepare(&sub, &WebPush::payload("t1", "something changed"))
            .expect("prepared");

        assert_eq!(request.uri().to_string(), sub.url);
        let headers = request.headers();
        assert_eq!(
            headers.get("content-encoding").map(|v| v.to_str().unwrap()),
            Some("aes128gcm"),
            "encrypted for the subscription, not for the push service"
        );
        let authorization = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            authorization.starts_with("vapid t=") && authorization.contains(", k="),
            "signed with VAPID: {authorization}"
        );
        // Not "does not start with `{`": an aes128gcm body starts with sixteen bytes of
        // random salt, so one run in 256 began with one and failed a test that had found
        // nothing wrong. Asking whether the body *is* the payload is the same question
        // without the dice.
        assert!(!request.body().is_empty(), "there is a body");
        assert!(
            serde_json::from_slice::<serde_json::Value>(request.body()).is_err(),
            "the body is ciphertext and not the payload in the clear"
        );
    }
}
