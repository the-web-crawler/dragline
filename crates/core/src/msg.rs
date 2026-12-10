//! Application messages: a small JSON head plus an optional binary blob.
//!
//! The head always has a string field `t` naming the message (`"clip.set"`,
//! `"sms.send"`...). Unknown `t` values are ignored by the receiver, which is what lets
//! old and new versions talk. Requests carry `id`; the reply echoes it in `re`.

use bytes::{BufMut, Bytes, BytesMut};
use serde_json::{json, Map, Value};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Msg {
    pub head: Value,
    pub blob: Bytes,
}

/// How a message travels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Queued, numbered, acknowledged, replayed after a reconnect. With a `ttl` the
    /// message is dropped if it could not start sending in time (a click that is ten
    /// seconds late is worse than no click).
    Reliable { ttl: Option<Duration> },
    /// Small and only worth sending right now (pointer motion). Dropped when no link is up.
    Fast,
    /// Video and audio frames. Dropped whole when the link is backed up.
    Media,
    /// File data. Waits for room on the link, yields to everything else, dropped if the
    /// link dies (the requester asks again).
    Bulk,
}

impl Class {
    pub const RELIABLE: Class = Class::Reliable { ttl: None };
    pub fn ttl(secs: u64) -> Class {
        Class::Reliable { ttl: Some(Duration::from_secs(secs)) }
    }
}

impl Msg {
    pub fn new(t: &str) -> Msg {
        Msg { head: json!({ "t": t }), blob: Bytes::new() }
    }

    pub fn from_head(head: Value) -> Msg {
        Msg { head, blob: Bytes::new() }
    }

    /// Builder: set a head field.
    pub fn with(mut self, key: &str, v: impl Into<Value>) -> Msg {
        if let Value::Object(m) = &mut self.head {
            m.insert(key.to_string(), v.into());
        }
        self
    }

    pub fn with_blob(mut self, blob: impl Into<Bytes>) -> Msg {
        self.blob = blob.into();
        self
    }

    pub fn t(&self) -> &str {
        self.head.get("t").and_then(Value::as_str).unwrap_or("")
    }
    pub fn str(&self, key: &str) -> Option<&str> {
        self.head.get(key).and_then(Value::as_str)
    }
    pub fn u64(&self, key: &str) -> Option<u64> {
        self.head.get(key).and_then(Value::as_u64)
    }
    pub fn i64(&self, key: &str) -> Option<i64> {
        self.head.get(key).and_then(Value::as_i64)
    }
    pub fn f64(&self, key: &str) -> Option<f64> {
        self.head.get(key).and_then(Value::as_f64)
    }
    pub fn bool(&self, key: &str) -> Option<bool> {
        self.head.get(key).and_then(Value::as_bool)
    }
    pub fn obj(&self) -> Option<&Map<String, Value>> {
        self.head.as_object()
    }

    /// A reply to this request: `t` is `<t>.ok`, `re` echoes the request's `id`.
    pub fn reply(&self) -> Msg {
        let mut m = Msg::new(&format!("{}.ok", self.t()));
        if let Some(id) = self.head.get("id") {
            m = m.with("re", id.clone());
        }
        m
    }

    /// An error reply; `err` is a short machine-readable word, `detail` is for people.
    pub fn reply_err(&self, err: &str, detail: impl std::fmt::Display) -> Msg {
        let mut m = Msg::new(&format!("{}.err", self.t()))
            .with("err", err)
            .with("detail", detail.to_string());
        if let Some(id) = self.head.get("id") {
            m = m.with("re", id.clone());
        }
        m
    }

    pub fn err(&self) -> Option<&str> {
        self.str("err")
    }

    /// `[u32 head_len][head json][blob]`
    pub fn encode(&self) -> Bytes {
        let head = serde_json::to_vec(&self.head).expect("json head");
        let mut b = BytesMut::with_capacity(4 + head.len() + self.blob.len());
        b.put_u32(head.len() as u32);
        b.put_slice(&head);
        b.put_slice(&self.blob);
        b.freeze()
    }

    pub fn decode(mut raw: Bytes) -> Option<Msg> {
        if raw.len() < 4 {
            return None;
        }
        let n = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
        if raw.len() < 4 + n {
            return None;
        }
        let head: Value = serde_json::from_slice(&raw[4..4 + n]).ok()?;
        if !head.is_object() {
            return None;
        }
        let blob = raw.split_off(4 + n);
        Some(Msg { head, blob })
    }
}
