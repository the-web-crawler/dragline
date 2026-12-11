//! Showing the phone's notifications on this desktop, through the standard
//! `org.freedesktop.Notifications` service (mako, dunst, GNOME Shell, Plasma...).

use anyhow::Result;
use futures_util::StreamExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use zbus::zvariant::Value;

#[zbus::proxy(interface = "org.freedesktop.Notifications", default_service = "org.freedesktop.Notifications", default_path = "/org/freedesktop/Notifications")]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(&self, app_name: &str, replaces_id: u32, app_icon: &str, summary: &str, body: &str, actions: &[&str], hints: HashMap<&str, Value<'_>>, expire_timeout: i32) -> zbus::Result<u32>;
    fn close_notification(&self, id: u32) -> zbus::Result<()>;
    fn get_capabilities(&self) -> zbus::Result<Vec<String>>;
    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;
    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
    /// KDE's inline reply.
    #[zbus(signal)]
    fn notification_replied(&self, id: u32, text: String) -> zbus::Result<()>;
}

/// What the user did to a notification we showed.
#[derive(Debug)]
pub enum Reaction {
    Action { tag: String, action: String },
    Reply { tag: String, text: String },
    /// Dismissed by the user (not expired, not closed by us).
    Dismissed { tag: String },
}

#[derive(Default)]
pub struct Toast<'a> {
    /// Our own name for this notification; showing the same tag again replaces it.
    pub tag: &'a str,
    pub app: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    /// Path of an image file, or an icon name.
    pub icon: &'a str,
    /// `(key, label)` pairs.
    pub actions: Vec<(String, String)>,
    pub urgent: bool,
    pub silent: bool,
    /// Stays until dismissed.
    pub sticky: bool,
    pub inline_reply: bool,
}

struct Inner {
    proxy: NotificationsProxy<'static>,
    markup: bool,
    kde_reply: bool,
    ids: Mutex<(HashMap<String, u32>, HashMap<u32, String>)>,
}

#[derive(Clone)]
pub struct Notifier {
    inner: Arc<Inner>,
}

impl Notifier {
    pub async fn connect(reactions: mpsc::UnboundedSender<Reaction>) -> Result<Notifier> {
        let conn = zbus::Connection::session().await?;
        let proxy = NotificationsProxy::new(&conn).await?;
        let caps = proxy.get_capabilities().await.unwrap_or_default();
        let inner = Arc::new(Inner { markup: caps.iter().any(|c| c == "body-markup"), kde_reply: caps.iter().any(|c| c == "inline-reply"), proxy, ids: Mutex::default() });

        let i = inner.clone();
        let tx = reactions.clone();
        tokio::spawn(async move {
            let Ok(mut s) = i.proxy.receive_action_invoked().await else { return };
            while let Some(sig) = s.next().await {
                let Ok(a) = sig.args() else { continue };
                let tag = i.ids.lock().unwrap().1.get(&a.id).cloned();
                if let Some(tag) = tag {
                    let _ = tx.send(Reaction::Action { tag, action: a.action_key.clone() });
                }
            }
        });
        let i = inner.clone();
        let tx = reactions.clone();
        tokio::spawn(async move {
            let Ok(mut s) = i.proxy.receive_notification_replied().await else { return };
            while let Some(sig) = s.next().await {
                let Ok(a) = sig.args() else { continue };
                let tag = i.ids.lock().unwrap().1.get(&a.id).cloned();
                if let Some(tag) = tag {
                    let _ = tx.send(Reaction::Reply { tag, text: a.text.clone() });
                }
            }
        });
        let i = inner.clone();
        tokio::spawn(async move {
            let Ok(mut s) = i.proxy.receive_notification_closed().await else { return };
            while let Some(sig) = s.next().await {
                let Ok(a) = sig.args() else { continue };
                let tag = {
                    let mut g = i.ids.lock().unwrap();
                    let tag = g.1.remove(&a.id);
                    if let Some(t) = &tag {
                        if g.0.get(t) == Some(&a.id) {
                            g.0.remove(t);
                        }
                    }
                    tag
                };
                // Reason 2 is "dismissed by the user"; expiry and our own close are not.
                if let (Some(tag), 2) = (tag, a.reason) {
                    let _ = reactions.send(Reaction::Dismissed { tag });
                }
            }
        });
        Ok(Notifier { inner })
    }

    /// This connection's name on the bus, to tell our own notifications from others'.
    pub fn bus_name(&self) -> String {
        self.inner.proxy.inner().connection().unique_name().map(|n| n.to_string()).unwrap_or_default()
    }

    /// Closes any notification on this desktop, not only ours.
    pub async fn close_id(&self, id: u32) {
        let _ = self.inner.proxy.close_notification(id).await;
    }

    pub fn has_inline_reply(&self) -> bool {
        self.inner.kde_reply
    }

    pub async fn show(&self, t: Toast<'_>) {
        let replaces = self.inner.ids.lock().unwrap().0.get(t.tag).copied().unwrap_or(0);
        let body = if self.inner.markup { escape(t.body) } else { t.body.to_string() };
        let mut actions: Vec<&str> = Vec::new();
        for (k, label) in &t.actions {
            actions.push(k);
            actions.push(label);
        }
        if t.inline_reply && self.inner.kde_reply {
            actions.push("inline-reply");
            actions.push("Reply");
        }
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("desktop-entry", Value::from("dragline"));
        hints.insert("urgency", Value::from(if t.urgent { 2u8 } else if t.silent { 0u8 } else { 1u8 }));
        if t.silent {
            hints.insert("suppress-sound", Value::from(true));
        }
        if t.sticky {
            hints.insert("resident", Value::from(true));
        }
        if t.icon.starts_with('/') {
            hints.insert("image-path", Value::from(t.icon));
        }
        let timeout = if t.sticky || t.urgent { 0 } else { -1 };
        match self.inner.proxy.notify(t.app, replaces, t.icon, t.title, &body, &actions, hints, timeout).await {
            Ok(id) => {
                let mut g = self.inner.ids.lock().unwrap();
                if replaces != 0 && replaces != id {
                    g.1.remove(&replaces);
                }
                g.0.insert(t.tag.to_string(), id);
                g.1.insert(id, t.tag.to_string());
            }
            Err(e) => tracing::debug!("showing a notification: {e}"),
        }
    }

    /// Takes down a notification we showed. Does not count as the user dismissing it.
    pub async fn close(&self, tag: &str) {
        let id = {
            let mut g = self.inner.ids.lock().unwrap();
            let id = g.0.remove(tag);
            if let Some(id) = id {
                g.1.remove(&id);
            }
            id
        };
        if let Some(id) = id {
            let _ = self.inner.proxy.close_notification(id).await;
        }
    }

    /// Takes down every notification whose tag starts with `prefix`.
    pub async fn close_prefix(&self, prefix: &str) {
        let tags: Vec<String> = self.inner.ids.lock().unwrap().0.keys().filter(|t| t.starts_with(prefix)).cloned().collect();
        for t in tags {
            self.close(&t).await;
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
