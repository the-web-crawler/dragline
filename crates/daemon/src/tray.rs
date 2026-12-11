//! The tray icon (StatusNotifierItem): at a glance whether the phone is connected,
//! one click to open Dragline, and the few things worth doing without opening it.

use crate::app::{App, UiEvent};
use dragline_core::{Class, Msg};
use ksni::TrayMethods;
use std::sync::Arc;
use std::time::Duration;

struct Phone {
    id: String,
    name: String,
    up: bool,
    line: String,
}

struct Tray {
    app: Arc<App>,
    phones: Vec<Phone>,
}

impl Tray {
    fn refresh(&mut self) {
        let snap = self.app.snapshot();
        self.phones = snap["peers"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|p| {
                        let up = p["up"].as_bool().unwrap_or(false);
                        let via = match p["link"]["rung"].as_str() {
                            Some("usb") => "USB",
                            Some("lan") => "local network",
                            Some("tailscale") => "Tailscale",
                            Some("public") => "direct",
                            Some("relay") => "relay",
                            _ => "",
                        };
                        let mut line = if up { format!("connected over {via}") } else { "not connected".to_string() };
                        if let Some(b) = p["battery"].as_i64() {
                            line.push_str(&format!(", battery {b}%"));
                        }
                        Phone { id: p["id"].as_str().unwrap_or("").into(), name: p["name"].as_str().unwrap_or("").into(), up, line }
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    fn any_up(&self) -> bool {
        self.phones.iter().any(|p| p.up)
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "dragline".into()
    }
    fn title(&self) -> String {
        "Dragline".into()
    }
    fn category(&self) -> ksni::Category {
        ksni::Category::Communications
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![draw(22, self.any_up()), draw(48, self.any_up())]
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        let description = if self.phones.is_empty() { "No phone is paired yet".to_string() } else { self.phones.iter().map(|p| format!("{}: {}", p.name, p.line)).collect::<Vec<_>>().join("\n") };
        ksni::ToolTip { title: "Dragline".into(), description, ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        crate::open_ui(&self.app, "");
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        let mut items: Vec<ksni::MenuItem<Self>> = vec![StandardItem { label: "Open Dragline".into(), activate: Box::new(|t: &mut Self| crate::open_ui(&t.app, "")), ..Default::default() }.into(), MenuItem::Separator];
        if self.phones.is_empty() {
            items.push(StandardItem { label: "No phone is paired yet".into(), enabled: false, ..Default::default() }.into());
        }
        for p in &self.phones {
            items.push(StandardItem { label: format!("{}: {}", p.name, p.line), enabled: false, ..Default::default() }.into());
            let id = p.id.clone();
            items.push(
                StandardItem {
                    label: "Send clipboard".into(),
                    enabled: p.up,
                    activate: Box::new(move |t: &mut Self| {
                        let _ = t.app.push_clipboard(&id);
                    }),
                    ..Default::default()
                }
                .into(),
            );
            let id = p.id.clone();
            items.push(
                StandardItem {
                    label: "Ring phone".into(),
                    enabled: p.up,
                    activate: Box::new(move |t: &mut Self| {
                        if t.app.gate(&id, "ring").is_ok() {
                            if let Some(peer) = t.app.node.peer(&id) {
                                let _ = peer.send(&Msg::new("ring").with("on", true), Class::ttl(30));
                            }
                        }
                    }),
                    ..Default::default()
                }
                .into(),
            );
            for (label, view) in [("Messages", "messages"), ("Phone screen", "screen"), ("Files", "files")] {
                items.push(StandardItem { label: label.into(), activate: Box::new(move |t: &mut Self| crate::open_ui(&t.app, view)), ..Default::default() }.into());
            }
            items.push(MenuItem::Separator);
        }
        items.push(StandardItem { label: "Pair a phone".into(), activate: Box::new(|t: &mut Self| crate::open_ui(&t.app, "devices")), ..Default::default() }.into());
        items.push(StandardItem { label: "Quit Dragline".into(), activate: Box::new(|_: &mut Self| std::process::exit(0)), ..Default::default() }.into());
        items
    }
}

/// Two posts and the line between them: taut and bright when a phone is connected,
/// slack and dim when none is. Drawn here so no icon theme has to carry it.
fn draw(size: i32, up: bool) -> ksni::Icon {
    let s = size as f32;
    let (ax, bx, y) = (0.19 * s, 0.81 * s, 0.38 * s);
    let sag = if up { 0.06 * s } else { 0.40 * s };
    let post = 0.18 * s;
    let thread = (0.075 * s).max(0.9);
    let (ink, silk) = if up { ([255u8, 255, 255, 255], [255u8, 79, 195, 206]) } else { ([150u8, 190, 190, 190], [150u8, 190, 190, 190]) };
    // Sample the curve densely once; coverage is distance to the nearest sample.
    let pts: Vec<(f32, f32)> = (0..=64)
        .map(|i| {
            let t = i as f32 / 64.0;
            let cx = (ax + bx) / 2.0;
            let cy = y + 2.0 * sag;
            ((1.0 - t) * (1.0 - t) * ax + 2.0 * (1.0 - t) * t * cx + t * t * bx, (1.0 - t) * (1.0 - t) * y + 2.0 * (1.0 - t) * t * cy + t * t * y)
        })
        .collect();
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (x, yy) = (px as f32 + 0.5, py as f32 + 0.5);
            let d_post = ((x - ax).hypot(yy - y)).min((x - bx).hypot(yy - y)) - post;
            let d_line = pts.iter().map(|(cx, cy)| (x - cx).hypot(yy - cy)).fold(f32::MAX, f32::min) - thread;
            let (cover, color) = if d_post < d_line { (0.5 - d_post, ink) } else { (0.5 - d_line, silk) };
            let a = cover.clamp(0.0, 1.0);
            data.extend_from_slice(&[(color[0] as f32 * a) as u8, color[1], color[2], color[3]]);
        }
    }
    ksni::Icon { width: size, height: size, data }
}

pub async fn start(app: Arc<App>) {
    let mut tray = Tray { app: app.clone(), phones: Vec::new() };
    tray.refresh();
    // A bar with a tray may start after us; keep offering until one takes the icon.
    let handle = match tray.assume_sni_available(true).spawn().await {
        Ok(h) => h,
        Err(e) => {
            tracing::info!("no tray icon: {e}");
            return;
        }
    };
    let mut events = app.ui.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(UiEvent::Json(j)) if j.starts_with("{\"ev\":\"state\"") || j.starts_with("{\"ev\":\"battery\"") => {}
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            }
            // Several changes often arrive together; draw once.
            tokio::time::sleep(Duration::from_millis(200)).await;
            while events.try_recv().is_ok() {}
            if handle.update(|t| t.refresh()).await.is_none() {
                break;
            }
        }
    });
}
