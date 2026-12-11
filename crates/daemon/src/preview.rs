//! Link previews for text messages: the title, description and picture a page
//! offers about itself.
//!
//! The link comes from whoever sent the text, so it is fetched with care: only
//! `http` and `https`, only to public addresses (never this machine, the local
//! network or the tailnet), with the address checked again on every redirect and
//! pinned for the connection, and with small limits on size and time. The page is
//! never run or shown; a few `<meta>` values are read out of it as text.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

const PAGE_MAX: usize = 768 * 1024;
const IMAGE_MAX: usize = 4 * 1024 * 1024;
const HOPS: usize = 5;
const KEEP: Duration = Duration::from_secs(6 * 3600);
const KEEP_FAILED: Duration = Duration::from_secs(600);
// Sites give their preview tags to link-preview fetchers; several only to names they know.
const AGENT: &str = "Mozilla/5.0 (compatible; Dragline link preview; like facebookexternalhit/1.1 Twitterbot/1.0)";

static CACHE: Mutex<Option<HashMap<String, (Instant, Value)>>> = Mutex::new(None);
static SLOTS: Semaphore = Semaphore::const_new(4);

/// Whether a link preview may connect to this address.
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_private() || a.is_loopback() || a.is_link_local() || a.is_broadcast() || a.is_unspecified() || a.is_documentation() || a.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64) // carrier NAT, and tailnets
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
                || o[0] >= 240)
        }
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return public(IpAddr::V4(v4));
            }
            let s = a.segments();
            !(a.is_loopback() || a.is_unspecified() || a.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link local
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || (s[0] == 0x0064 && s[1] == 0xff9b) // NAT64 could reach a private IPv4
                || s[0] == 0)
        }
    }
}

struct Got {
    url: reqwest::Url,
    mime: String,
    body: Vec<u8>,
    /// The body was cut at the limit.
    cut: bool,
}

async fn fetch(start: &str, max: usize, cut_ok: bool) -> Result<Got, String> {
    let mut url = reqwest::Url::parse(start).map_err(|_| "not a link")?;
    for _ in 0..HOPS {
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
            return Err("not a web link".into());
        }
        let host = url.host_str().ok_or("no host")?.to_string();
        let port = url.port_or_known_default().unwrap_or(443);
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.trim_matches(|c| c == '[' || c == ']'), port)).await.map_err(|_| "unknown host")?.collect();
        // Every address the name has must be public, so a name cannot answer with a
        // public address now and a private one for the real connection.
        if addrs.is_empty() || !addrs.iter().all(|a| public(a.ip())) {
            return Err("not a public address".into());
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve(&host, addrs[0])
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(9))
            .user_agent(AGENT)
            .build()
            .map_err(|e| e.to_string())?;
        let mut resp = client.get(url.clone()).header("accept", "text/html,application/xhtml+xml,image/*;q=0.9,*/*;q=0.5").header("accept-language", "en").send().await.map_err(|_| "no answer")?;
        if resp.status().is_redirection() {
            let to = resp.headers().get("location").and_then(|v| v.to_str().ok()).ok_or("bad redirect")?;
            url = url.join(to).map_err(|_| "bad redirect")?;
            continue;
        }
        if !resp.status().is_success() {
            return Err(format!("the site answered {}", resp.status().as_u16()));
        }
        let mime = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        let mut body = Vec::new();
        let mut cut = false;
        while let Some(chunk) = resp.chunk().await.map_err(|_| "the site stopped answering")? {
            if body.len() + chunk.len() > max {
                if !cut_ok {
                    return Err("too large".into());
                }
                body.extend_from_slice(&chunk[..max - body.len()]);
                cut = true;
                break;
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(Got { url, mime, body, cut });
    }
    Err("too many redirects".into())
}

/// The preview for a link: `{url, site, title, description, image}`, or `{none: true}`.
pub async fn preview(link: &str) -> Value {
    if let Some((at, v)) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(link) {
        if at.elapsed() < if v.get("none").is_some() { KEEP_FAILED } else { KEEP } {
            return v.clone();
        }
    }
    let v = {
        let _slot = SLOTS.acquire().await;
        match fetch(link, PAGE_MAX, true).await {
            Ok(got) => describe(&got).unwrap_or_else(|| json!({ "none": true })),
            Err(why) => json!({ "none": true, "why": why }),
        }
    };
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if cache.len() >= 600 {
        cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(1800));
        if cache.len() >= 600 {
            cache.clear();
        }
    }
    cache.insert(link.to_string(), (Instant::now(), v.clone()));
    v
}

/// A preview's picture, fetched under the same rules. Only ever an image.
pub async fn image(link: &str) -> Result<(String, Vec<u8>), String> {
    let _slot = SLOTS.acquire().await;
    let got = fetch(link, IMAGE_MAX, false).await?;
    let mime = got.mime.split(';').next().unwrap_or("").trim().to_string();
    if !mime.starts_with("image/") || mime == "image/svg+xml" {
        return Err("not a picture".into());
    }
    Ok((mime, got.body))
}

fn describe(got: &Got) -> Option<Value> {
    let site = got.url.host_str()?.trim_start_matches("www.").to_string();
    let mime = got.mime.split(';').next().unwrap_or("").trim();
    if mime.starts_with("image/") && mime != "image/svg+xml" && !got.cut {
        let name = got.url.path_segments().and_then(|mut s| s.next_back()).unwrap_or("").to_string();
        return Some(json!({ "url": got.url.as_str(), "site": site, "title": if name.is_empty() { site.clone() } else { name }, "description": "", "image": got.url.as_str() }));
    }
    if !(mime.is_empty() || mime == "text/html" || mime == "application/xhtml+xml") {
        return None;
    }
    let text = match std::str::from_utf8(&got.body) {
        Ok(t) => t.to_string(),
        // Cut mid-character, or an older single-byte page.
        Err(e) if got.cut && got.body.len() - e.valid_up_to() < 4 => String::from_utf8_lossy(&got.body[..e.valid_up_to()]).into_owned(),
        Err(_) if got.mime.contains("utf-8") => String::from_utf8_lossy(&got.body).into_owned(),
        Err(_) => got.body.iter().map(|&b| b as char).collect(),
    };
    let m = meta(&text);
    let pick = |keys: &[&str]| keys.iter().find_map(|k| m.get(*k).filter(|v| !v.is_empty()).cloned());
    let title = pick(&["og:title", "twitter:title", "<title>"])?;
    let description = pick(&["og:description", "twitter:description", "description"]).unwrap_or_default();
    let image = pick(&["og:image:secure_url", "og:image", "og:image:url", "twitter:image", "twitter:image:src"])
        .and_then(|i| got.url.join(&i).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.to_string());
    Some(json!({
        "url": got.url.as_str(), "site": pick(&["og:site_name"]).map(|s| clip(&s, 60)).unwrap_or(site),
        "title": clip(&title, 200), "description": clip(&description, 400), "image": image,
    }))
}

fn clip(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max {
        s
    } else {
        s.chars().take(max - 1).chain(['…']).collect()
    }
}

/// The page's `<meta>` values by name or property (first one wins), and its
/// title under `<title>`.
fn meta(html: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let lower = html.to_ascii_lowercase();
    let mut at = 0;
    while let Some(i) = lower[at..].find('<') {
        let start = at + i;
        let rest = &lower[start..];
        if rest.starts_with("<meta") && rest[5..].starts_with(|c: char| c.is_ascii_whitespace() || c == '/') {
            let end = tag_end(html, start);
            let a = attrs(&html[start + 5..end]);
            let key = a.get("property").or_else(|| a.get("name")).or_else(|| a.get("itemprop"));
            if let (Some(k), Some(v)) = (key, a.get("content")) {
                out.entry(k.to_ascii_lowercase()).or_insert_with(|| entities(v).trim().to_string());
            }
            at = end;
        } else if rest.starts_with("<title") && rest[6..].starts_with(|c: char| c.is_ascii_whitespace() || c == '>') {
            let open = tag_end(html, start);
            let close = lower[open..].find("</title").map_or(html.len(), |j| open + j);
            let from = (open + 1).min(close);
            out.entry("<title>".to_string()).or_insert_with(|| entities(&html[from..close]).trim().to_string());
            at = close;
        } else if rest.starts_with("<script") || rest.starts_with("<style") {
            // Their contents are not markup.
            let close = if rest.starts_with("<script") { "</script" } else { "</style" };
            at = lower[start + 1..].find(close).map_or(html.len(), |j| start + 1 + j);
        } else if rest.starts_with("<!--") {
            at = lower[start..].find("-->").map_or(html.len(), |j| start + j + 3);
        } else {
            at = start + 1;
        }
    }
    out
}

/// Index of the `>` that closes the tag starting at `start`, minding quoted values.
fn tag_end(html: &str, start: usize) -> usize {
    let mut quote = 0u8;
    for (i, &b) in html.as_bytes()[start..].iter().enumerate() {
        match b {
            b'"' | b'\'' if quote == 0 => quote = b,
            b if b == quote => quote = 0,
            b'>' if quote == 0 => return start + i,
            _ => {}
        }
    }
    html.len()
}

fn attrs(tag: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut chars = tag.char_indices().peekable();
    loop {
        while chars.next_if(|(_, c)| c.is_whitespace() || *c == '/').is_some() {}
        let Some(&(from, _)) = chars.peek() else { break };
        let mut to = from;
        while let Some((i, c)) = chars.next_if(|(_, c)| !c.is_whitespace() && *c != '=' && *c != '>') {
            to = i + c.len_utf8();
        }
        if to == from {
            chars.next();
            continue;
        }
        let name = tag[from..to].to_ascii_lowercase();
        while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
        let mut value = "";
        if chars.next_if(|(_, c)| *c == '=').is_some() {
            while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
            match chars.peek().copied() {
                Some((i, q)) if q == '"' || q == '\'' => {
                    chars.next();
                    let mut end = tag.len();
                    for (j, c) in chars.by_ref() {
                        if c == q {
                            end = j;
                            break;
                        }
                    }
                    value = &tag[i + 1..end];
                }
                Some((i, _)) => {
                    let mut end = i;
                    while let Some((j, c)) = chars.next_if(|(_, c)| !c.is_whitespace() && *c != '>') {
                        end = j + c.len_utf8();
                    }
                    value = &tag[i..end];
                }
                None => {}
            }
        }
        out.entry(name).or_insert_with(|| value.to_string());
    }
    out
}

fn entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[..rest.len().min(12)].find(';');
        let known = end.and_then(|e| {
            let name = &rest[1..e];
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                "ndash" => '–',
                "mdash" => '—',
                "hellip" => '…',
                "rsquo" => '’',
                "lsquo" => '‘',
                "rdquo" => '”',
                "ldquo" => '“',
                _ => {
                    let n = name.strip_prefix('#')?;
                    let code = match n.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => n.parse().ok()?,
                    };
                    char::from_u32(code).filter(|c| !c.is_control())?
                }
            };
            Some((c, e))
        });
        match known {
            Some((c, e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn private_addresses_are_refused() {
        for a in ["127.0.0.1", "10.1.2.3", "192.168.1.102", "172.20.0.1", "169.254.169.254", "100.113.183.33", "0.0.0.0", "::1", "fd7a:115c:a1e0::1", "fe80::1", "::ffff:192.168.1.1", "64:ff9b::a00:1"] {
            assert!(!public(a.parse().unwrap()), "{a}");
        }
        for a in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public(a.parse().unwrap()), "{a}");
        }
        assert!(!public(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1))));
    }

    #[test]
    fn reads_meta_tags() {
        let page = r#"<!doctype html><html><head><title>Plain &amp; simple</title>
            <script>var a = "<meta property='og:title' content='not this'>";</script>
            <!-- <meta property="og:title" content="nor this"> -->
            <meta content="Tom&#39;s &quot;Diner&quot; &#x2014; menu" property="og:title">
            <META NAME=description CONTENT='A > B, said   twice'>
            <meta property="og:image" content="/img/a.jpg?x=1&amp;y=2"/>
            </head><body>"#;
        let m = meta(page);
        assert_eq!(m["og:title"], "Tom's \"Diner\" — menu");
        assert_eq!(m["<title>"], "Plain & simple");
        assert_eq!(m["description"], "A > B, said   twice");
        assert_eq!(m["og:image"], "/img/a.jpg?x=1&y=2");
        let got = Got { url: reqwest::Url::parse("https://www.example.org/menu/today").unwrap(), mime: "text/html; charset=utf-8".into(), body: page.as_bytes().to_vec(), cut: false };
        let d = describe(&got).unwrap();
        assert_eq!(d["image"], "https://www.example.org/img/a.jpg?x=1&y=2");
        assert_eq!(d["site"], "example.org");
        assert_eq!(d["description"], "A > B, said twice");
    }
}
