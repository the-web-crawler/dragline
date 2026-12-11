//! Watches this desktop's own notifications so they can be shown on the phone.
//!
//! This is a D-Bus monitor: a second session-bus connection that is handed a copy of
//! every `Notify` call, the reply carrying its id, and every `NotificationClosed`
//! signal. A monitor connection can do nothing else, which is why it is separate.

use anyhow::Result;
use futures_util::StreamExt;
use std::collections::HashMap;
use tokio::sync::mpsc;
use zbus::message::Type;

#[derive(Debug)]
pub enum Seen {
    Posted { id: u32, app: String, title: String, body: String },
    Closed { id: u32 },
}

/// `skip` is the unique bus name of Dragline's own notifier: what it shows came from
/// the phone and must not be sent back there.
pub async fn start(skip: String, tx: mpsc::UnboundedSender<Seen>) -> Result<()> {
    let conn = zbus::Connection::session().await?;
    let rules = [
        "type='method_call',interface='org.freedesktop.Notifications',member='Notify'",
        "type='method_return'",
        "type='signal',interface='org.freedesktop.Notifications',member='NotificationClosed'",
    ];
    conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus.Monitoring"), "BecomeMonitor", &(&rules[..], 0u32)).await?;
    tokio::spawn(async move {
        let mut stream = zbus::MessageStream::from(&conn);
        // Notify calls waiting for the reply that carries their id: (caller, serial) → content.
        let mut pending: HashMap<(String, u32), (String, String, String)> = HashMap::new();
        while let Some(Ok(m)) = stream.next().await {
            let h = m.header();
            match h.message_type() {
                Type::MethodCall if h.member().map(|x| x.as_str()) == Some("Notify") => {
                    let from = h.sender().map(|s| s.to_string()).unwrap_or_default();
                    if from == skip {
                        continue;
                    }
                    type Args = (String, u32, String, String, String, Vec<String>, HashMap<String, zbus::zvariant::OwnedValue>, i32);
                    let Ok((app, _replaces, _icon, title, body, _actions, hints, _timeout)) = m.body().deserialize::<Args>() else { continue };
                    // Progress bars, volume pop-ups and the like say they are transient.
                    if hints.get("transient").and_then(|v| bool::try_from(v).ok()).unwrap_or(false) {
                        continue;
                    }
                    if pending.len() > 64 {
                        pending.clear();
                    }
                    pending.insert((from, h.primary().serial_num().get()), (app, title, strip_markup(&body)));
                }
                Type::MethodReturn => {
                    let (Some(to), Some(serial)) = (h.destination().map(|d| d.to_string()), h.reply_serial()) else { continue };
                    if let Some((app, title, body)) = pending.remove(&(to, serial.get())) {
                        if let Ok(id) = m.body().deserialize::<u32>() {
                            let _ = tx.send(Seen::Posted { id, app, title, body });
                        }
                    }
                }
                Type::Signal if h.member().map(|x| x.as_str()) == Some("NotificationClosed") => {
                    if let Ok((id, _reason)) = m.body().deserialize::<(u32, u32)>() {
                        let _ = tx.send(Seen::Closed { id });
                    }
                }
                _ => {}
            }
        }
    });
    Ok(())
}

/// Notification bodies may carry a little markup; the phone shows plain text.
fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    #[test]
    fn markup_is_removed() {
        assert_eq!(super::strip_markup("<b>Hi</b> a &lt; b &amp; c"), "Hi a < b & c");
    }
}
