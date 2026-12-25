//! A minimal `PostHog` capture client.
//!
//! Only the detached flusher (see [`crate::queue`]) sends events, up to
//! [`MAX_BATCH`] in one blocking request to `PostHog`'s capture endpoint
//! (`/i/v1/analytics/events`). The request has the format of the official
//! SDK: a `batch` of events, authenticated with the project key as a bearer
//! token, answered with a result per event UUID.
//!
//! Privacy: every event carries `$geoip_disable: true`, so `PostHog` does not
//! derive a location from the connection, and nothing beyond the queued
//! properties is added except the library name and version.

use std::collections::HashMap;
use std::time::Duration;

use reqwest::StatusCode;
use serde::Deserialize;

use crate::queue::QueuedEvent;

/// Path of `PostHog`'s capture endpoint, relative to the ingest host.
const CAPTURE_PATH: &str = "/i/v1/analytics/events";

/// The most events in one request.
pub const MAX_BATCH: usize = 100;

/// Identifies this client to `PostHog` (`$lib`, `user-agent`).
const LIB_NAME: &str = "zoi.telemetry";

/// What happened to one delivered event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Stored by `PostHog` (`ok`, or `warning` for a stored event with a
    /// note).
    Stored,
    /// Refused for good (`drop`); sending it again would not help.
    Dropped,
    /// Not stored this time (`retry`, an unknown result, or an error status
    /// from the server); keep it and try again later.
    Retry
}

/// A blocking client for one `PostHog` project.
pub struct Client {
    /// Project API key (`phc_...`).
    api_key: String,
    /// Full capture URL.
    url: String,
    /// HTTP client with the request timeout applied.
    http: reqwest::blocking::Client
}

/// The per-event results of a capture request.
#[derive(Debug, Deserialize)]
struct CaptureResponse {
    /// Result per event UUID.
    #[serde(default)]
    results: HashMap<String, EventResult>
}

/// The result `PostHog` reports for one event.
#[derive(Debug, Deserialize)]
struct EventResult {
    /// `ok`, `warning`, `drop` or `retry`.
    result: String
}

impl Client {
    /// Builds a client for `host` (such as `https://eu.i.posthog.com`).
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be built.
    pub fn new(
        api_key: &str,
        host: &str,
        timeout: Duration
    ) -> Result<Self, reqwest::Error> {
        let http = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .use_rustls_tls()
            .build()?;
        Ok(Self {
            api_key: api_key.to_string(),
            url: format!("{}{CAPTURE_PATH}", host.trim_end_matches('/')),
            http
        })
    }

    /// Sends `events` in one request and reports what `PostHog` did with
    /// each, in their order.
    ///
    /// # Errors
    ///
    /// Returns an error when the request could not be made or answered at
    /// all (no network, DNS, refused connection, timeout). The caller should
    /// stop sending then, since every other event would fail the same way.
    pub fn capture(
        &self,
        events: &[QueuedEvent]
    ) -> Result<Vec<Delivery>, reqwest::Error> {
        let now = jiff::Timestamp::now().to_string();
        let body = build_request(events, &now);
        let user_agent = format!("{LIB_NAME}/{}", env!("CARGO_PKG_VERSION"));
        let response = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", self.api_key))
            .header("user-agent", &user_agent)
            .header("posthog-sdk-info", &user_agent)
            .header("posthog-attempt", "1")
            .header("posthog-request-id", crate::new_uuid())
            .header("posthog-request-timestamp", &now)
            .body(body.to_string())
            .send()?;
        let status = response.status();
        if is_about_an_event(status) && events.len() > 1 {
            // One that is refused must not hold up the others.
            let mut deliveries = Vec::with_capacity(events.len());
            for event in events {
                deliveries.extend(self.capture(std::slice::from_ref(event))?);
            }
            return Ok(deliveries);
        }
        if !status.is_success() {
            return Ok(vec![Delivery::Retry; events.len()]);
        }
        let text = response.text()?;
        Ok(deliveries_from_response(&text, events))
    }
}

/// Whether a request refused with `status` may be refused because of what is
/// in it.
fn is_about_an_event(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNPROCESSABLE_ENTITY
    )
}

/// `event` as it is sent. It keeps the time it happened, and its UUID on
/// every attempt, by which `PostHog` knows one it has already.
#[must_use]
pub fn event_body(event: &QueuedEvent) -> serde_json::Value {
    let mut properties = event.props.clone();
    properties.insert("$geoip_disable".into(), true.into());
    properties.entry("$lib").or_insert_with(|| LIB_NAME.into());
    properties
        .entry("$lib_version")
        .or_insert_with(|| env!("CARGO_PKG_VERSION").into());
    serde_json::json!({
        "event": event.event,
        "uuid": event.uuid,
        "distinct_id": event.distinct_id,
        "timestamp": event.timestamp,
        "options": {},
        "properties": properties,
    })
}

/// Builds the JSON body of a capture request for `events`, sent at
/// `sent_at`.
#[must_use]
pub fn build_request(
    events: &[QueuedEvent],
    sent_at: &str
) -> serde_json::Value {
    serde_json::json!({
        "created_at": sent_at,
        "batch": events.iter().map(event_body).collect::<Vec<_>>(),
    })
}

/// Reads what happened to each of `events` from a capture response body.
#[must_use]
pub fn deliveries_from_response(
    body: &str,
    events: &[QueuedEvent]
) -> Vec<Delivery> {
    let results = serde_json::from_str::<CaptureResponse>(body)
        .map(|response| response.results)
        .unwrap_or_default();
    events
        .iter()
        .map(|event| {
            match results.get(&event.uuid).map(|r| r.result.as_str()) {
                Some("ok" | "warning") => Delivery::Stored,
                Some("drop") => Delivery::Dropped,
                _ => Delivery::Retry
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Delivery, build_request, deliveries_from_response};
    use crate::queue::QueuedEvent;

    /// An event with this UUID.
    fn event(uuid: &str) -> QueuedEvent {
        QueuedEvent {
            version: crate::queue::QUEUE_FORMAT_VERSION,
            event: "install".into(),
            distinct_id: "client-1".into(),
            uuid: uuid.into(),
            timestamp: "2026-11-28T00:00:00Z".into(),
            props: serde_json::Map::new()
        }
    }

    #[test]
    fn request_carries_the_event_and_disables_geoip() {
        let mut first = event("0190-uuid");
        first.props.insert("command".into(), "install".into());
        let body =
            build_request(&[first, event("0191")], "2026-12-01T00:00:00Z");
        assert_eq!(
            body.get("created_at"),
            Some(&"2026-12-01T00:00:00Z".into())
        );
        let event = body
            .get("batch")
            .and_then(|b| b.get(0))
            .expect("an event in the batch");
        assert_eq!(body.pointer("/batch/1/uuid"), Some(&"0191".into()));
        assert_eq!(event.get("event"), Some(&"install".into()));
        assert_eq!(event.get("uuid"), Some(&"0190-uuid".into()));
        assert_eq!(event.get("distinct_id"), Some(&"client-1".into()));
        assert_eq!(
            event.get("timestamp"),
            Some(&"2026-11-28T00:00:00Z".into()),
            "it counts on the day it happened"
        );
        let props = event.get("properties").expect("properties");
        assert_eq!(props.get("command"), Some(&"install".into()));
        assert_eq!(props.get("$geoip_disable"), Some(&true.into()));
        assert_eq!(props.get("$lib"), Some(&"zoi.telemetry".into()));
    }

    #[test]
    fn results_map_to_deliveries() {
        let results = concat!(
            r#"{"results":{"u1":{"result":"ok"},"u2":{"result":"warning"},"#,
            r#""u3":{"result":"drop"},"u4":{"result":"retry"}}}"#
        );
        // In the order of the events; the last is missing from the results,
        // so it was not stored.
        let events = ["u3", "u1", "u2", "u4", "other"].map(event);
        assert_eq!(
            deliveries_from_response(results, &events),
            [
                Delivery::Dropped,
                Delivery::Stored,
                Delivery::Stored,
                Delivery::Retry,
                Delivery::Retry
            ]
        );
        assert_eq!(
            deliveries_from_response("not json", &events),
            [Delivery::Retry; 5]
        );
    }
}
