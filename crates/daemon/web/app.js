// Dragline web UI. No framework, no build step. Everything from the phone is put on
// the page as text, never as markup.
"use strict";

// ---------- small helpers ----------
const $ = (sel, root = document) => root.querySelector(sel);
function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k === "class") el.className = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "value") el.value = v;
    else if (k === "checked") el.checked = !!v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const kid of kids.flat()) if (kid != null && kid !== false) el.append(kid.nodeType ? kid : document.createTextNode(String(kid)));
  return el;
}
const svg = (tag, attrs, ...kids) => {
  const el = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [k, v] of Object.entries(attrs || {})) el.setAttribute(k, v);
  for (const kid of kids) el.append(kid.nodeType ? kid : document.createTextNode(kid));
  return el;
};
function toast(text, ms = 4000) {
  const t = h("div", { class: "toast" }, text);
  $("#toasts").append(t);
  setTimeout(() => t.remove(), ms);
}
const fmtSize = (n) => { const u = ["B", "KB", "MB", "GB"]; let i = 0; while (n >= 1024 && i < 3) { n /= 1024; i++; } return i ? `${n.toFixed(1)} ${u[i]}` : `${n} B`; };
function fmtTime(ms) {
  const d = new Date(ms), now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  if (sameDay) return d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  if (now - d < 6 * 864e5) return d.toLocaleDateString([], { weekday: "short" });
  return d.toLocaleDateString([], { month: "short", day: "numeric", year: d.getFullYear() === now.getFullYear() ? undefined : "numeric" });
}
const fmtDay = (ms) => new Date(ms).toLocaleDateString([], { weekday: "long", month: "long", day: "numeric" });
const initials = (s) => (s || "?").replace(/[^\p{L}\p{N} ]/gu, "").split(" ").filter(Boolean).slice(0, 2).map((w) => w[0].toUpperCase()).join("") || "#";
async function api(path, body) {
  const r = await fetch(path, body === undefined ? {} : { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  const v = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(v.err || `Request failed (${r.status})`);
  return v;
}

// ---------- connection to the daemon ----------
let ws, wsOpen = false, nextReq = 1;
const waiting = new Map();
const freshers = new Map(); // request number → what to do when a newer answer replaces a remembered one
const S = { state: null, peer: localStorage.peer || null, view: location.hash.slice(1) || "messages" };
const listeners = new Set(); // (event) => void, for the current view
let onVideo = null;

function connect() {
  ws = new WebSocket(`ws://${location.host}/ws`);
  ws.binaryType = "arraybuffer";
  ws.onopen = () => { wsOpen = true; tellVisible(); };
  ws.onclose = () => {
    wsOpen = false;
    for (const [, w] of waiting) w.reject(new Error("The Dragline daemon stopped answering."));
    waiting.clear();
    drawLine();
    setTimeout(connect, 1500);
  };
  ws.onmessage = (e) => {
    if (typeof e.data !== "string") { if (onVideo) onVideo(e.data); return; }
    const m = JSON.parse(e.data);
    if (m.ev === "fresh") { const f = freshers.get(m.n); freshers.delete(m.n); if (f) f(m.msg); return; }
    if (m.ev === "reply") {
      const w = waiting.get(m.n);
      if (!w) return;
      waiting.delete(m.n);
      if (!m.cached) freshers.delete(m.n);
      if (m.err) w.reject(new Error(m.err));
      else if (m.msg.err) w.reject(Object.assign(new Error(m.msg.detail || m.msg.err), { code: m.msg.err }));
      else w.resolve(m.msg);
      return;
    }
    if (m.ev === "state") {
      const first = !S.state;
      const wasUp = peer()?.up;
      S.state = m.state;
      if (!peer()) { S.peer = (m.state.peers.find((p) => p.up) || m.state.peers[0] || {}).id || null; }
      drawLine(); drawNav();
      if (first || wasUp !== peer()?.up || ["devices"].includes(S.view)) show(S.view, true);
    }
    if (m.ev === "battery") { const p = S.state?.peers.find((p) => p.id === m.peer); if (p) { p.battery = m.level; p.charging = m.charging; drawLine(); } }
    if (m.ev === "call") { const p = S.state?.peers.find((p) => p.id === m.peer); if (p) { p.call = m.call; drawCall(); } }
    if (m.ev === "notif.post") { const p = S.state?.peers.find((p) => p.id === m.peer); if (p) { const i = p.notifs.findIndex((n) => n.key === m.notif.key); if (i >= 0) p.notifs[i] = m.notif; else p.notifs.push(m.notif); drawNav(); } }
    if (m.ev === "notif.remove") { const p = S.state?.peers.find((p) => p.id === m.peer); if (p) { p.notifs = p.notifs.filter((n) => n.key !== m.key); drawNav(); } }
    if (m.ev === "focus") { S.peer = m.peer; S.focusNotif = m.notif; if (S.state) show("notifications"); else S.view = "notifications"; window.focus(); }
    for (const l of listeners) l(m);
  };
}
// The daemon opens a new window for a clicked notification only when none is on screen.
function tellVisible() { if (wsOpen) ws.send(JSON.stringify({ op: "vis", visible: document.visibilityState === "visible" })); }
document.addEventListener("visibilitychange", tellVisible);
const peer = () => S.state?.peers.find((p) => p.id === S.peer) || null;
function send(msg, opts = {}) { if (wsOpen && S.peer) ws.send(JSON.stringify({ op: "send", peer: S.peer, msg, ...opts })); }
// `onFresh`: the daemon may answer at once from memory and then again with the
// phone's current answer; that second answer goes to onFresh.
function req(msg, timeout = 15000, onFresh) {
  return new Promise((resolve, reject) => {
    if (!wsOpen) return reject(new Error("The Dragline daemon is not running."));
    if (!peer()) return reject(new Error("No phone is paired."));
    const n = nextReq++;
    waiting.set(n, { resolve, reject });
    if (onFresh) { freshers.set(n, onFresh); if (freshers.size > 200) freshers.delete(freshers.keys().next().value); }
    ws.send(JSON.stringify({ op: "req", n, peer: S.peer, msg, timeout }));
  });
}
const why = (e) => e.message === "not connected" ? "The phone is not connected right now." : e.message === "no answer in time" ? "The phone did not answer in time." : e.message;

// ---------- the line ----------
const RUNGS = [["usb", "USB"], ["lan", "Local network"], ["tailscale", "Tailscale"], ["public", "Direct"], ["relay", "Relay"]];
function drawLine() {
  const el = $("#line"), st = S.state, p = peer();
  const up = !!(wsOpen && p && p.up);
  el.className = up ? "up" : "down";
  const W = 1000, Y = 16;
  const idx = up ? Math.max(0, RUNGS.findIndex((r) => r[0] === p.link?.rung)) : -1;
  const kx = 140 + idx * 180;
  // Taut when connected; sagging when not.
  const d = up ? `M 8 ${Y} Q ${W / 2} ${Y + 5} ${W - 8} ${Y}` : `M 8 ${Y} Q ${W / 2} ${Y + 62} ${W - 8} ${Y}`;
  const g = svg("svg", { viewBox: `0 0 ${W} 58`, preserveAspectRatio: "none", role: "img", "aria-label": up ? `Connected over ${RUNGS[idx][1]}` : "Not connected" });
  g.append(svg("path", { class: "thread", d }));
  RUNGS.forEach(([key, label], i) => {
    const x = 140 + i * 180;
    g.append(svg("line", { class: "tick", x1: x, x2: x, y1: Y + 8, y2: Y + 14, "vector-effect": "non-scaling-stroke" }));
    const t = svg("text", { class: "rung" + (i === idx ? " on" : ""), x, y: Y + 32 }, label + (i === idx && p.link?.rtt_ms != null ? `, ${p.link.rtt_ms} ms` : ""));
    g.append(t);
  });
  if (up) g.append(svg("circle", { class: "knot", cx: kx, cy: Y + 2.5, r: 6 }));
  g.append(svg("circle", { class: "post", cx: 8, cy: Y, r: 5 }), svg("circle", { class: "post", cx: W - 8, cy: Y, r: 5 }));
  // Text inside a stretched SVG would stretch too: un-stretch it.
  requestAnimationFrame(() => { const k = g.clientWidth / W; if (k > 0) for (const t of g.querySelectorAll("text, circle")) { const x = +(t.getAttribute("x") ?? t.getAttribute("cx")); t.setAttribute("transform", `translate(${x} 0) scale(${1 / k} 1) translate(${-x} 0)`); } });

  let right;
  if (!st) right = h("div", { class: "end right" }, h("span", { class: "name soft" }, "Starting…"));
  else if (!st.peers.length) right = h("div", { class: "end right" }, h("span", { class: "name soft" }, "No phone yet"), h("span", { class: "small soft" }, "Pair one under Devices"));
  else {
    const name = st.peers.length > 1
      ? h("select", { class: "name", "aria-label": "Device", onchange: (e) => { S.peer = e.target.value; localStorage.peer = S.peer; M.threads = M.contacts = M.byTail = M.open = null; P.open = null; drawLine(); drawNav(); show(S.view, true); } }, st.peers.map((q) => h("option", { value: q.id, selected: q.id === S.peer }, q.name)))
      : h("span", { class: "name" }, p?.name || "");
    const bits = [];
    if (p?.battery != null) bits.push(`${p.battery}%${p.charging ? " charging" : ""}`);
    if (!up) bits.push(wsOpen ? "not connected" : "daemon stopped");
    else if (p.link?.queued) bits.push(`${p.link.queued} waiting`);
    right = h("div", { class: "end right" }, name, h("span", { class: "small soft" }, bits.join(", ")));
  }
  el.replaceChildren(h("div", { class: "end" }, h("span", { class: "name" }, st?.me.name || "This computer"), h("span", { class: "small soft" }, "this computer")), g, right);
}
window.addEventListener("resize", drawLine);

// ---------- navigation ----------
const VIEWS = [["messages", "Messages"], ["calls", "Calls"], ["contacts", "Contacts"], ["notifications", "Notifications"], ["files", "Files"], ["screen", "Phone screen"], ["devices", "Devices"]];
function drawNav() {
  const p = peer();
  const count = p ? p.notifs.filter((n) => !n.ongoing).length : 0;
  const NEEDS = { messages: "sms", calls: "calls", contacts: "contacts", files: "files", screen: "screen" };
  const shown = VIEWS.filter(([key]) => !p || !NEEDS[key] || p.send?.[NEEDS[key]] !== false);
  $("#nav").replaceChildren(...shown.flatMap(([key, label]) => [
    key === "devices" ? h("div", { class: "gap" }) : null,
    h("button", { "aria-current": S.view === key ? "page" : null, onclick: () => show(key) }, label, key === "notifications" && count ? h("span", { class: "count" }, count) : null),
  ]).filter(Boolean));
}
let teardown = null;
function show(view, keep) {
  if (!VIEWS.some((v) => v[0] === view)) view = "messages";
  if (keep && view === "screen" && S.view === "screen" && mirror.active) return; // do not restart a running mirror
  if (teardown) { teardown(); teardown = null; }
  listeners.clear();
  S.view = view; history.replaceState(null, "", "#" + view);
  drawNav();
  const root = $("#view");
  root.replaceChildren();
  drawCall();
  const NEEDS = { messages: ["sms", "Text messages are"], calls: ["calls", "Calls are"], contacts: ["contacts", "The phone's contacts are"], files: ["files", "Browsing the phone's files is"], screen: ["screen", "Viewing the phone's screen is"] };
  if (NEEDS[view] && peer() && peer().send?.[NEEDS[view][0]] === false) return root.append(emptyState("Switched off", `${NEEDS[view][1]} switched off for this phone on this computer.`, ["Open settings", () => show("devices")]));
  const need = view !== "devices";
  if (need && !S.state?.peers.length) return root.append(emptyState("No phone is paired yet", "Open Devices and settings to show a pairing code, then enter it in the Dragline app on the phone.", ["Pair a phone", () => show("devices")]));
  ({ messages: viewMessages, calls: viewCalls, contacts: viewContacts, notifications: viewNotifications, files: viewFiles, screen: viewScreen, devices: viewDevices })[view](root);
}
function emptyState(title, text, action) {
  return h("div", { class: "empty" }, h("h2", {}, title), h("p", {}, text), action ? h("button", { class: "btn main", onclick: action[1] }, action[0]) : null);
}
function failBox(e, retry) {
  const perm = e.code === "permission" ? " Open Dragline on the phone and allow it there." : e.code === "denied" ? " It is switched off for this computer in the phone's Dragline settings." : "";
  return h("div", { class: "empty" }, h("h2", {}, "That did not work"), h("p", {}, why(e) + perm), retry ? h("button", { class: "btn", onclick: retry }, "Try again") : null);
}

// ---------- calls banner (any view) ----------
function drawCall() {
  $(".callbar")?.remove();
  const c = peer()?.call;
  if (!c || !c.state || c.state === "idle") return;
  const who = c.name || c.number || "Unknown caller";
  const bar = h("div", { class: "callbar" },
    h("strong", {}, c.state === "ringing" ? `Incoming call from ${who}` : `On a call with ${who}`), h("span", { style: "flex:1" }),
    c.state === "ringing" ? h("button", { class: "btn", onclick: () => req({ t: "call.answer" }).catch((e) => toast(why(e))) }, "Answer") : null,
    c.state === "ringing" ? h("button", { class: "btn", onclick: () => req({ t: "call.silence" }).catch((e) => toast(why(e))) }, "Silence") : null,
    h("button", { class: "btn", onclick: () => req({ t: "call.end" }).catch((e) => toast(why(e))) }, c.state === "ringing" ? "Decline" : "Hang up"));
  $("#view").prepend(bar);
}

// ---------- messages ----------
const M = { threads: null, contacts: null, byTail: null, editable: false, open: null, sending: new Map() };
const P = { open: null, fresh: null }; // the contact shown in Contacts; a number waiting to become a new contact
const tail9 = (n) => (n || "").replace(/\D/g, "").slice(-9);
function setContacts(r) {
  M.contacts = r.contacts || []; M.editable = !!r.editable; M.byTail = new Map();
  // A phone with an older Dragline sends names and numbers only.
  M.contacts.forEach((c, i) => { c.numbers ||= []; c.phones ||= c.numbers.map((n) => ({ number: n, type: 2, custom: "", label: "" })); c.emails ||= []; if (c.id == null) { c.id = `old-${i}`; c.old = true; } });
  for (const c of M.contacts) for (const n of c.numbers || []) { const t = tail9(n); if (t.length >= 5 && !M.byTail.has(t)) M.byTail.set(t, c); }
}
// The remembered list arrives at once and the phone's current one after it; `then` runs for each.
function loadContacts(then) { const got = (r) => { setContacts(r); if (then) then(); }; return req({ t: "contacts.list" }, 30000, got).then(got); }
function contactFor(number) { const t = tail9(number); return (M.byTail && t.length >= 5 && M.byTail.get(t)) || null; }
const contactName = (number) => contactFor(number)?.name || null;
const blobUrl = (msg) => `/api/blob?peer=${encodeURIComponent(S.peer)}&msg=${encodeURIComponent(JSON.stringify(msg))}`;
function avatar(name, c, big) {
  const el = h("div", { class: "avatar" + (big ? " big" : "") }, initials(name));
  if (c?.photo) el.append(h("img", { src: blobUrl({ t: "contacts.photo", contact: c.id, big: !!big, v: c.photo }), alt: "", loading: "lazy", onerror: (e) => e.target.remove() }));
  return el;
}
const can = (key) => peer()?.send?.[key] !== false;
function textTo(number, name) {
  const t = (M.threads || []).find((t) => t.addrs.length === 1 && tail9(t.addrs[0]) === tail9(number));
  M.open = t || { id: null, addrs: [number.replace(/\s/g, "")], names: [name || null], read: true };
  show("messages");
}
async function callTo(number, name) { try { await req({ t: "call.dial", number }); toast(`Calling ${name || number} on the phone`); } catch (e) { toast(why(e)); } }
const openLink = (url) => api("/api/open", { url }).catch((e) => toast(e.message));

// Text with its web links made clickable. Links open in the usual browser.
function linkify(text) {
  const out = [], re = /\b(?:https?:\/\/|www\.)[^\s<>"']+/gi;
  let at = 0, m;
  while ((m = re.exec(text))) {
    let shown = m[0];
    // Punctuation that ends the sentence is not part of the link.
    while (/[.,;:!?'’”]$/.test(shown) || (shown.endsWith(")") && !shown.includes("("))) shown = shown.slice(0, -1);
    const url = /^www\./i.test(shown) ? "https://" + shown : shown;
    try { new URL(url); } catch { continue; }
    if (m.index > at) out.push(text.slice(at, m.index));
    out.push(h("a", { href: url, onclick: (e) => { e.preventDefault(); openLink(url); } }, shown));
    at = m.index + shown.length;
    re.lastIndex = at;
  }
  if (at < text.length) out.push(text.slice(at));
  return { nodes: out, first: out.find((n) => n.nodeType)?.getAttribute("href") || null };
}
const previews = new Map(); // link → what the daemon found out about it (a promise, then the value)
function previewCard(url, grown) {
  const slot = h("div", { class: "pvslot" });
  const fill = (v) => {
    if (!v) return;
    const img = v.image ? h("img", { src: `/api/preview/img?url=${encodeURIComponent(v.image)}`, alt: "", loading: "lazy", onload: grown, onerror: (e) => e.target.remove() }) : null;
    slot.append(h("a", { class: "pv", href: url, title: url, onclick: (e) => { e.preventDefault(); openLink(url); } }, img,
      h("div", { class: "pvt" }, h("div", { class: "pvh" }, v.title), v.description ? h("div", { class: "pvd" }, v.description) : null, h("div", { class: "pvs" }, v.site || ""))));
    grown();
  };
  const known = previews.get(url);
  if (known && !known.then) fill(known.v);
  else {
    const p = known || fetch(`/api/preview?url=${encodeURIComponent(url)}`).then((r) => r.json()).then((v) => (v.none ? null : v)).catch(() => null);
    if (!known) { previews.set(url, p); if (previews.size > 500) previews.delete(previews.keys().next().value); }
    p.then((v) => { previews.set(url, { v }); fill(v); });
  }
  return slot;
}
const EXT = { "image/jpeg": "jpg", "image/png": "png", "image/gif": "gif", "image/webp": "webp", "image/heic": "heic", "video/mp4": "mp4", "video/3gpp": "3gp", "audio/mpeg": "mp3", "audio/amr": "amr", "audio/mp4": "m4a", "audio/ogg": "ogg", "application/pdf": "pdf", "text/x-vcard": "vcf", "text/vcard": "vcf", "text/calendar": "ics" };
const KIND = { "application/pdf": "PDF", "text/x-vcard": "Contact card", "text/vcard": "Contact card", "text/calendar": "Calendar event" };
// One attachment of a message: shown if it is a picture, played if it is sound or video, offered as a download otherwise.
function partNode(part, grown) {
  const mime = (part.mime || "").toLowerCase(), src = blobUrl({ t: "sms.part", part: part.id });
  const name = part.name && !/^(smil|text)[_.]/i.test(part.name) ? part.name : `attachment.${EXT[mime] || "bin"}`;
  if (mime.startsWith("image/")) return h("button", { class: "pic", "aria-label": `Open picture ${name}`, onclick: () => lightbox(src, name) }, h("img", { src, alt: name, loading: "lazy", onload: grown, onerror: (e) => e.target.closest(".pic").replaceWith(fileChip(src, name, "Picture that cannot be shown here")) }));
  if (mime.startsWith("video/")) return h("div", { class: "media" }, h("video", { src, controls: true, preload: "none" }), h("a", { class: "small", href: src, download: name }, `Download ${name}`));
  if (mime.startsWith("audio/")) return h("div", { class: "media" }, h("audio", { src, controls: true, preload: "none" }), h("a", { class: "small", href: src, download: name }, `Download ${name}`));
  return fileChip(src, name, KIND[mime] || mime || "File");
}
const fileChip = (src, name, kind) => h("a", { class: "file", href: src, download: name }, h("span", { class: "fn" }, name), h("span", { class: "fk" }, `${kind}, download`));
function lightbox(src, name) {
  const close = () => { box.remove(); document.removeEventListener("keydown", key); };
  const key = (e) => { if (e.key === "Escape") close(); };
  const box = h("div", { class: "lightbox", role: "dialog", "aria-label": name, onclick: (e) => { if (e.target === box) close(); } },
    h("div", { class: "row" }, h("span", { class: "grow" }, name), h("a", { class: "btn", href: src, download: name }, "Download"), h("button", { class: "btn", onclick: close }, "Close")),
    h("img", { src, alt: name }));
  document.body.append(box);
  document.addEventListener("keydown", key);
  box.querySelector("button").focus();
}
// A group chat's own address is an identifier that names nobody; the phone lists who has written in it.
const isGroupId = (a) => /@rcs\./i.test(a || "");
const isGroup = (t) => !!t.group || t.addrs.length > 1 || t.addrs.some(isGroupId);
const groupPeople = (t) => (t.members || []).map((a, i) => (t.memberNames && t.memberNames[i]) || contactName(a) || a);
function threadTitle(t) {
  if (t.group || t.addrs.every(isGroupId)) {
    const who = groupPeople(t);
    if (!who.length) return "Group chat";
    return who.slice(0, 4).join(", ") + (who.length > 4 ? ` +${who.length - 4}` : "");
  }
  return t.addrs.map((a, i) => (t.names && t.names[i]) || contactName(a) || a).join(", ") || "Unknown";
}
const threadSub = (t) => (t.group || t.addrs.every(isGroupId)) ? (groupPeople(t).length ? `Group chat · ${groupPeople(t).join(", ")}` : "Group chat") : t.addrs.join(", ");

function viewMessages(root) {
  const side = h("div", { class: "side" }), body = h("div", { class: "body" });
  const wrap = h("div", { class: "split" + (M.open ? " open" : "") }, side, body);
  root.append(wrap);
  const search = h("input", { type: "search", placeholder: "Search or type a number", "aria-label": "Search conversations", oninput: drawThreads });
  const list = h("ul", { class: "list pick" });
  side.append(h("div", { class: "row" }, search), list);

  function drawThreads() {
    const q = search.value.trim().toLowerCase();
    list.replaceChildren();
    if (!M.threads) return list.append(h("li", { class: "soft" }, "Loading…"));
    const hits = M.threads.filter((t) => !q || threadTitle(t).toLowerCase().includes(q) || t.addrs.some((a) => a.includes(q)) || (t.snippet || "").toLowerCase().includes(q));
    for (const t of hits) {
      list.append(h("li", { class: t.read ? "" : "unread", "aria-selected": M.open?.id === t.id ? "true" : null, tabindex: 0, onclick: () => openThread(t), onkeydown: (e) => e.key === "Enter" && openThread(t) },
        avatar(threadTitle(t), t.addrs.length === 1 ? contactFor(t.addrs[0]) : null),
        h("div", { class: "main" }, h("div", { class: "t" }, threadTitle(t)), h("div", { class: "s" }, t.snippet || "")),
        h("div", { class: "meta" }, fmtTime(t.date))));
    }
    // Starting a new conversation: a typed number, or a contact that has no thread yet.
    if (q) {
      const digits = q.replace(/[^\d+]/g, "");
      const fresh = [];
      if (digits.length >= 3 && !hits.some((t) => t.addrs.includes(digits))) fresh.push({ name: null, number: digits });
      for (const c of M.contacts || []) if (c.name.toLowerCase().includes(q)) for (const n of c.numbers) if (!hits.some((t) => t.addrs.some((a) => tail9(a) === tail9(n)))) fresh.push({ name: c.name, number: n });
      for (const f of fresh.slice(0, 8)) list.append(h("li", { tabindex: 0, onclick: () => openThread({ id: null, addrs: [f.number], names: [f.name], read: true }), onkeydown: (e) => e.key === "Enter" && e.target.click() },
        h("div", { class: "avatar" }, "+"), h("div", { class: "main" }, h("div", { class: "t" }, `New message to ${f.name || f.number}`), f.name ? h("div", { class: "s" }, f.number) : null)));
    }
    if (!list.children.length) list.append(h("li", { class: "soft" }, q ? "Nothing matches." : "No conversations on the phone."));
  }

  async function loadThreads() {
    try {
      const r = await req({ t: "sms.threads", limit: 200 }, 20000, (f) => { M.threads = f.threads || []; drawThreads(); });
      M.threads = r.threads || [];
      drawThreads();
    } catch (e) { if (!M.threads) { side.replaceChildren(); body.replaceChildren(failBox(e, () => show("messages"))); } }
  }
  if (!M.contacts && can("contacts")) loadContacts(() => { drawThreads(); if (M.open) drawHead(); }).catch(() => {});

  let msgs = [], headEl, bubblesEl, pinned = true;
  // Pictures and link previews arrive after the text and make the list taller; stay at the newest message unless the user has scrolled away.
  const grown = () => { if (pinned && bubblesEl) bubblesEl.scrollTop = bubblesEl.scrollHeight; };
  function drawHead() {
    if (!headEl || !M.open) return;
    const t = M.open, one = t.addrs.length === 1 ? t.addrs[0] : null, c = one ? contactFor(one) : null;
    const dialable = one && /^[\d+*#() .-]{3,}$/.test(one);
    headEl.replaceChildren(...[h("button", { class: "btn bare", "aria-label": "Back to conversations", onclick: () => { M.open = null; show("messages"); } }, "‹"),
      avatar(threadTitle(t), c), h("div", { class: "grow" }, h("h2", {}, threadTitle(t)), h("div", { class: "soft small" }, threadSub(t))),
      dialable && can("calls") ? h("button", { class: "btn", onclick: () => callTo(one, c?.name) }, "Call") : null,
      c && can("contacts") ? h("button", { class: "btn", onclick: () => { P.open = c.id; show("contacts"); } }, "Contact") : null,
      !c && dialable && M.editable && can("contactedit") ? h("button", { class: "btn", onclick: () => { P.fresh = one; show("contacts"); } }, "Save contact") : null].filter(Boolean));
  }
  function drawBubbles(stick) {
    if (!bubblesEl) return;
    if (stick) pinned = true;
    const atEnd = pinned;
    const showPreviews = S.state?.config.messages?.previews !== false;
    bubblesEl.replaceChildren();
    let lastDay = "";
    const group = isGroup(M.open);
    for (const m of msgs) {
      const day = new Date(m.date).toDateString();
      if (day !== lastDay) { bubblesEl.append(h("div", { class: "stamp" }, fmtDay(m.date))); lastDay = day; }
      const b = h("div", { class: "bubble" + (m.out ? " out" : ""), title: new Date(m.date).toLocaleString() });
      if (group && !m.out) b.append(h("div", { class: "who" }, m.name || contactName(m.from) || m.from));
      for (const part of m.parts || []) b.append(partNode(part, grown));
      const text = m.body ? linkify(m.body) : null;
      if (text) b.append(h("div", { class: "words" }, text.nodes));
      bubblesEl.append(b);
      if (text?.first && showPreviews) { const card = previewCard(text.first, grown); if (m.out) card.classList.add("out"); bubblesEl.append(card); }
      const st = m.status === "failed" ? "Not sent" : m.status === "sending" ? "Sending…" : null;
      if (m.out && st) bubblesEl.append(h("div", { class: "state" + (m.status === "failed" ? " bad" : "") }, st, m.status === "failed" && m.cid ? h("button", { class: "btn bare", onclick: () => submit(m.body, m) }, "Try again") : null));
    }
    if (atEnd) bubblesEl.scrollTop = bubblesEl.scrollHeight;
  }
  async function openThread(t) {
    M.open = t; wrap.classList.add("open"); drawThreads();
    msgs = [];
    headEl = h("div", { class: "convhead row" });
    bubblesEl = h("div", { class: "bubbles" }, h("div", { class: "soft" }, t.id == null ? "" : "Loading…"));
    pinned = true;
    const box = bubblesEl;
    box.addEventListener("scroll", () => { pinned = box.scrollHeight - box.scrollTop - box.clientHeight < 80; });
    const input = h("textarea", { rows: 1, placeholder: "Text message", "aria-label": "Message", oninput: (e) => { e.target.style.height = "auto"; e.target.style.height = e.target.scrollHeight + 2 + "px"; }, onkeydown: (e) => { if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); go(); } } });
    const go = () => { const text = input.value.trim(); if (!text) return; input.value = ""; input.style.height = "auto"; submit(text); };
    const multi = isGroup(t);
    body.replaceChildren(headEl, bubblesEl, multi ? h("div", { class: "composer soft" }, "Group conversations can be read here. Replying to a group needs the phone.") : h("div", { class: "composer" }, input, h("button", { class: "btn main", onclick: go }, "Send")));
    drawHead();
    if (!multi) input.focus();
    if (t.id == null) return;
    try {
      const r = await req({ t: "sms.messages", thread: t.id, limit: 80 }, 20000, (f) => { if (M.open === t) { const pending = msgs.filter((x) => x.cid && x.status !== "sent"); msgs = (f.messages || []).concat(pending); drawBubbles(); } });
      if (M.open !== t) return;
      msgs = r.messages || [];
      drawBubbles(true);
      bubblesEl.onwheel = bubblesEl.onscroll = async () => {
        if (bubblesEl.scrollTop > 40 || !msgs.length || bubblesEl.dataset.busy || bubblesEl.dataset.done) return;
        bubblesEl.dataset.busy = 1;
        try {
          const more = await req({ t: "sms.messages", thread: t.id, before: msgs[0].date, limit: 80 }, 20000);
          const old = bubblesEl.scrollHeight;
          if (!more.messages?.length) bubblesEl.dataset.done = 1;
          else { msgs = more.messages.concat(msgs); drawBubbles(); bubblesEl.scrollTop = bubblesEl.scrollHeight - old; }
        } catch {}
        delete bubblesEl.dataset.busy;
      };
    } catch (e) { bubblesEl.replaceChildren(failBox(e, () => openThread(t))); }
  }
  async function submit(text, retry) {
    const t = M.open;
    const cid = retry?.cid || `web-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
    let m = retry;
    if (m) m.status = "sending"; else { m = { id: cid, cid, out: true, body: text, date: Date.now(), status: "sending" }; msgs.push(m); }
    M.sending.set(cid, m);
    drawBubbles(true);
    try { await req({ t: "sms.send", to: t.addrs, body: text, cid }, 120000); }
    catch (e) { m.status = "failed"; drawBubbles(); toast(`Not sent: ${why(e)}`); }
  }
  listeners.add((ev) => {
    if (ev.ev !== "msg" || ev.peer !== S.peer) return;
    if (ev.msg.t === "sms.status") {
      const m = M.sending.get(ev.msg.cid);
      if (m) { m.status = ev.msg.status === "failed" ? "failed" : "sent"; if (ev.msg.status === "failed") toast(`Not sent${ev.msg.error ? ": " + ev.msg.error : ""}`); drawBubbles(); }
    }
    if (ev.msg.t === "sms.event" && ev.msg.message) {
      const m = ev.msg.message;
      if (M.open && (M.open.id === m.thread || (M.open.id == null && M.open.addrs.some((a) => tail9(a) === tail9(m.from || m.to))))) {
        if (M.open.id == null) M.open.id = m.thread;
        // Our own optimistic copy is replaced by the phone's record of it.
        const mine = m.out ? msgs.findIndex((x) => x.cid && x.body === m.body && x.status !== "failed") : -1;
        const same = msgs.findIndex((x) => x.id === m.id && x.kind === m.kind);
        if (same >= 0) msgs[same] = m; else if (mine >= 0) msgs[mine] = m; else msgs.push(m);
        drawBubbles();
      }
      loadThreads();
    }
  });
  drawThreads(); loadThreads();
  if (M.open) openThread(M.open); else body.append(emptyState("Text from your keyboard", "Choose a conversation, or type a name or number in the search box to start one. Messages are sent by the phone, from its number."));
}

// ---------- calls ----------
function viewCalls(root) {
  const pad = h("div", { class: "pad" });
  root.append(pad);
  const num = h("input", { type: "tel", placeholder: "Name or number", "aria-label": "Number to call", oninput: () => drawLog(), onkeydown: (e) => e.key === "Enter" && dial(num.value) });
  const log = h("ul", { class: "list" });
  let calls = null;
  pad.append(h("div", { class: "head" }, h("h1", {}, "Calls")),
    h("p", { class: "soft" }, "Calls are placed and answered on the phone; the sound stays there. Answering here picks up on the phone."),
    h("div", { class: "row", style: "max-width:520px;margin:14px 0 20px" }, h("div", { class: "grow" }, num), h("button", { class: "btn main", onclick: () => dial(num.value) }, "Call")), log);
  async function dial(text) {
    let number = text.trim();
    const c = (M.contacts || []).find((c) => c.name.toLowerCase() === number.toLowerCase());
    if (c) number = c.numbers[0];
    if (!/^[\d+*#() .-]{3,}$/.test(number)) return toast("Enter a phone number, or the exact name of a contact.");
    callTo(number, c?.name);
  }
  const LABEL = { in: "Incoming", out: "Outgoing", missed: "Missed", rejected: "Declined" };
  function drawLog() {
    log.replaceChildren();
    if (!calls) return;
    const q = num.value.trim().toLowerCase();
    const rows = calls.filter((c) => !q || (c.name || "").toLowerCase().includes(q) || (c.number || "").includes(q));
    for (const c of rows.slice(0, 200)) {
      const who = c.name || contactName(c.number) || c.number || "Private number";
      const mins = c.duration ? `, ${Math.floor(c.duration / 60)}:${String(c.duration % 60).padStart(2, "0")}` : "";
      log.append(h("li", {}, avatar(who, contactFor(c.number)),
        h("div", { class: "main" }, h("div", { class: "t" }, who), h("div", { class: "s" + (c.type === "missed" ? " bad" : "") }, `${LABEL[c.type] || c.type}${mins}`)),
        h("div", { class: "meta" }, fmtTime(c.date)),
        c.number && can("sms") ? h("button", { class: "btn", onclick: () => textTo(c.number, c.name || contactName(c.number)) }, "Text") : null,
        c.number ? h("button", { class: "btn", onclick: () => dial(c.number) }, "Call") : null));
    }
    if (!rows.length) log.append(h("li", { class: "soft" }, q ? "No calls match." : "The call log is empty."));
  }
  const gotCalls = (r) => { calls = r.calls || []; drawLog(); };
  const load = () => req({ t: "call.log", limit: 200 }, 20000, gotCalls).then(gotCalls).catch((e) => log.replaceChildren(failBox(e, load)));
  load();
  if (!M.contacts && can("contacts")) loadContacts(drawLog).catch(() => {});
  listeners.add((ev) => { if (ev.ev === "call" && ev.call.state === "idle") setTimeout(load, 1500); });
}

// ---------- contacts ----------
function viewContacts(root) {
  const side = h("div", { class: "side" }), body = h("div", { class: "body" });
  const wrap = h("div", { class: "split" + (P.open != null || P.fresh ? " open" : "") }, side, body);
  root.append(wrap);
  const search = h("input", { type: "search", placeholder: "Search names and numbers", "aria-label": "Search contacts", oninput: () => drawList() });
  const add = h("button", { class: "btn", onclick: () => edit(null) }, "New");
  const list = h("ul", { class: "list pick" });
  side.append(h("div", { class: "row" }, h("div", { class: "grow" }, search), add), list);
  const editable = () => M.editable && can("contactedit");
  const label = (c) => c.name || c.numbers[0] || c.emails?.[0]?.address || "No name";
  let editing = false;

  function drawList() {
    add.hidden = !editable();
    const q = search.value.trim().toLowerCase(), qd = q.replace(/\D/g, "");
    list.replaceChildren();
    if (!M.contacts) return list.append(h("li", { class: "soft" }, "Loading…"));
    const hits = M.contacts.filter((c) => !q || c.name.toLowerCase().includes(q) || (qd.length >= 2 && c.numbers.some((n) => n.replace(/\D/g, "").includes(qd))) || (c.emails || []).some((e) => e.address.toLowerCase().includes(q)));
    const row = (c) => h("li", { "aria-selected": P.open === c.id ? "true" : null, tabindex: 0, onclick: () => open(c.id), onkeydown: (e) => e.key === "Enter" && open(c.id) },
      avatar(label(c), c), h("div", { class: "main" }, h("div", { class: "t" }, label(c)), h("div", { class: "s" }, c.numbers[0] || c.emails?.[0]?.address || "")));
    const fav = q ? [] : hits.filter((c) => c.starred);
    if (fav.length) list.append(h("li", { class: "letter" }, "Favourites"), ...fav.map(row));
    let letter = "";
    for (const c of hits) {
      const first = (label(c).match(/\p{L}/u)?.[0] || "#").toLocaleUpperCase();
      if (!q && first !== letter) { letter = first; list.append(h("li", { class: "letter" }, letter)); }
      list.append(row(c));
    }
    if (!hits.length) list.append(h("li", { class: "soft" }, q ? "Nobody matches." : "The phone has no contacts."));
  }

  function open(id) { P.open = id; editing = false; wrap.classList.add("open"); drawList(); drawOne(); }
  const back = () => h("button", { class: "btn bare back", "aria-label": "Back to contacts", onclick: () => { P.open = null; editing = false; wrap.classList.remove("open"); drawList(); drawOne(); } }, "‹");

  function drawOne() {
    if (editing) return;
    const c = M.contacts?.find((c) => c.id === P.open);
    if (!c) return body.replaceChildren(emptyState("Everyone on the phone", "Choose someone to text or call them from here." + (editable() ? " New contacts are saved on the phone." : ""), editable() ? ["New contact", () => edit(null)] : null));
    const lines = h("ul", { class: "list lines" });
    for (const p of c.phones || []) lines.append(h("li", {}, h("div", { class: "main" }, h("div", { class: "t" }, p.number), h("div", { class: "s" }, p.label || "Phone")),
      can("sms") ? h("button", { class: "btn", onclick: () => textTo(p.number, c.name) }, "Text") : null,
      can("calls") ? h("button", { class: "btn main", onclick: () => callTo(p.number, c.name) }, "Call") : null));
    for (const e of c.emails || []) lines.append(h("li", {}, h("div", { class: "main" }, h("div", { class: "t" }, e.address), h("div", { class: "s" }, `${e.label || "Email"} email`)),
      h("button", { class: "btn", onclick: () => openLink("mailto:" + e.address) }, "Write")));
    if (!lines.children.length) lines.append(h("li", { class: "soft" }, "No number or email address."));
    body.replaceChildren(h("div", { class: "person" },
      h("div", { class: "who" }, back(), avatar(label(c), c, true), h("div", {}, h("h1", {}, label(c)), c.starred ? h("div", { class: "soft small" }, "Favourite") : null)),
      lines,
      editable()
        ? h("div", { class: "row", style: "margin-top:18px" }, h("button", { class: "btn", onclick: () => edit(c) }, "Edit"), h("button", { class: "btn danger", onclick: () => remove(c) }, "Delete"))
        : h("p", { class: "soft small", style: "margin-top:18px" }, c.old ? "Update Dragline on the phone to see photos and email addresses, and to change contacts from here." : can("contactedit") ? "To change contacts from here, open Dragline on the phone and allow Change contacts." : "Changing contacts is switched off for this phone under Devices.")));
  }

  async function remove(c) {
    if (!confirm(`Delete ${label(c)} from the phone's contacts?`)) return;
    try {
      await req({ t: "contacts.delete", contact: c.id }, 20000);
      P.open = null; wrap.classList.remove("open");
      M.contacts = M.contacts.filter((x) => x.id !== c.id); setContacts({ contacts: M.contacts, editable: M.editable });
      drawList(); drawOne(); toast(`${label(c)} deleted on the phone`);
    } catch (e) { toast(why(e)); }
  }

  const PHONE_TYPES = [[2, "Mobile"], [1, "Home"], [3, "Work"], [7, "Other"]], EMAIL_TYPES = [[1, "Home"], [2, "Work"], [3, "Other"]];
  function edit(c, number) {
    editing = true; wrap.classList.add("open");
    if (!c) { P.open = null; drawList(); }
    const d = { name: c?.name || "", phones: (c?.phones || []).map((p) => ({ ...p })), emails: (c?.emails || []).map((e) => ({ ...e })) };
    if (number) d.phones.push({ number, type: 2, custom: "" });
    if (!d.phones.length) d.phones.push({ number: "", type: 2, custom: "" });
    const name = h("input", { type: "text", value: d.name, placeholder: "Name", "aria-label": "Name", oninput: (e) => { d.name = e.target.value; } });
    const group = (items, field, types, kind, what) => {
      const box = h("div", { class: "fields" });
      const draw = () => {
        box.replaceChildren(...items.map((it, i) => {
          const known = types.some(([t]) => t === it.type);
          return h("div", { class: "row" },
            h("div", { class: "grow" }, h("input", { type: kind, value: it[field], placeholder: what, "aria-label": what, oninput: (e) => { it[field] = e.target.value; } })),
            h("select", { class: "field kind", "aria-label": `Kind of ${what.toLowerCase()}`, onchange: (e) => { it.type = +e.target.value; it.custom = ""; } },
              (known ? types : types.concat([[it.type, it.label || "Other"]])).map(([t, text]) => h("option", { value: t, selected: t === it.type }, text))),
            h("button", { class: "btn bare", "aria-label": `Remove this ${what.toLowerCase()}`, onclick: () => { items.splice(i, 1); draw(); } }, "Remove"));
        }), h("button", { class: "btn bare", onclick: () => { items.push({ [field]: "", type: types[0][0], custom: "" }); draw(); box.querySelectorAll("input")[items.length - 1]?.focus(); } }, `Add ${what.toLowerCase()}`));
      };
      draw();
      return box;
    };
    const cancel = () => { editing = false; drawOne(); };
    const save = h("button", { class: "btn main", onclick: async () => {
      const msg = { t: "contacts.save", name: d.name.trim(), phones: d.phones.filter((p) => p.number.trim()).map((p) => ({ number: p.number.trim(), type: p.type, custom: p.custom || "" })), emails: d.emails.filter((e) => e.address.trim()).map((e) => ({ address: e.address.trim(), type: e.type, custom: e.custom || "" })) };
      if (c) msg.contact = c.id;
      if (!msg.name && !msg.phones.length && !msg.emails.length) return toast("Give the contact a name, a number or an email address.");
      save.disabled = true;
      try {
        const r = await req(msg, 20000);
        await loadContacts();
        editing = false; P.open = r.contact ?? c?.id ?? null;
        drawList(); drawOne(); toast("Saved on the phone");
        list.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" });
      } catch (e) { save.disabled = false; toast(why(e)); }
    } }, "Save on the phone");
    body.replaceChildren(h("form", { class: "person", onsubmit: (e) => e.preventDefault() },
      h("div", { class: "who" }, h("h1", {}, c ? `Edit ${label(c)}` : "New contact")),
      h("h3", {}, "Name"), name, h("h3", {}, "Phone numbers"), group(d.phones, "number", PHONE_TYPES, "tel", "Number"),
      h("h3", {}, "Email addresses"), group(d.emails, "address", EMAIL_TYPES, "email", "Email address"),
      h("div", { class: "row", style: "margin-top:18px" }, save, h("button", { class: "btn", type: "button", onclick: cancel }, "Cancel"))));
    name.focus();
  }

  const start = () => { drawList(); if (P.fresh) { const n = P.fresh; P.fresh = null; if (editable()) return edit(null, n); } drawOne(); };
  start();
  loadContacts(() => { drawList(); drawOne(); }).catch((e) => { if (!M.contacts) { side.replaceChildren(); body.replaceChildren(failBox(e, () => show("contacts"))); } });
}

// ---------- notifications ----------
function viewNotifications(root) {
  const pad = h("div", { class: "pad" });
  root.append(pad);
  const list = h("ul", { class: "list" });
  const muted = () => S.state.config.notifications.muted;
  pad.append(h("div", { class: "head" }, h("h1", {}, "Notifications"), h("span", { class: "grow" }),
    h("button", { class: "btn", onclick: () => { for (const n of peer().notifs.filter((n) => !n.ongoing)) send({ t: "notif.dismiss", key: n.key }); } }, "Clear all on the phone")), list);
  function draw() {
    const p = peer();
    list.replaceChildren();
    const items = (p?.notifs || []).slice().sort((a, b) => (b.time || 0) - (a.time || 0));
    for (const n of items) {
      const icon = n.large ? `/api/nicon?peer=${encodeURIComponent(S.peer)}&key=${encodeURIComponent(n.key)}` : `/api/appicon?pkg=${encodeURIComponent(n.pkg || "")}`;
      const img = h("img", { src: icon, alt: "" });
      img.onerror = () => img.replaceWith(initials(n.app));
      const acts = h("div", { class: "acts" }), li_reply = h("div", { class: "reply" });
      (n.actions || []).forEach((a, i) => {
        if (a.reply) {
          const box = h("input", { type: "text", placeholder: a.title || "Reply", "aria-label": `Reply to ${n.title || n.app}` });
          box.onkeydown = (e) => { if (e.key === "Enter" && box.value.trim()) { send({ t: "notif.action", key: n.key, index: i, text: box.value.trim() }, { ttl: 60 }); box.value = ""; toast("Reply sent to the phone"); } };
          li_reply.append(box);
          if (S.focusNotif === n.key) setTimeout(() => { box.focus(); S.focusNotif = null; });
        } else acts.append(h("button", { class: "btn", onclick: () => send({ t: "notif.action", key: n.key, index: i }, { ttl: 60 }) }, a.title));
      });
      const isMuted = muted().includes(n.pkg);
      const hit = S.focusNotif === n.key;
      const li = h("li", { class: "note" + (hit ? " hit" : "") },
        h("div", { class: "avatar sq" }, img),
        h("div", { class: "main" },
          h("div", { class: "s" }, `${n.app || n.pkg}${n.time ? ", " + fmtTime(n.time) : ""}${n.ongoing ? ", ongoing" : ""}`),
          h("div", { class: "t" }, h("strong", {}, n.title || "")), h("div", { class: "s", style: "white-space:pre-wrap" }, n.text || ""),
          li_reply.children.length ? li_reply : null, acts.children.length ? acts : null),
        h("div", { class: "rowacts" },
          h("button", { class: "btn bare", title: isMuted ? "Show this app's notifications on the computer again" : "Stop showing this app's notifications on the computer", onclick: async () => { const m = muted().filter((x) => x !== n.pkg); if (!isMuted) m.push(n.pkg); await api("/api/config", { notifications: { muted: m } }).catch((e) => toast(e.message)); } }, isMuted ? "Unmute app" : "Mute app"),
          n.ongoing ? null : h("button", { class: "btn bare", onclick: () => send({ t: "notif.dismiss", key: n.key }) }, "Dismiss")));
      list.append(li);
      // Arrived here from a click on this notification: bring it into view and mark it.
      if (hit) setTimeout(() => { li.scrollIntoView({ block: "center" }); if (!li.querySelector(".reply input")) S.focusNotif = null; setTimeout(() => li.classList.remove("hit"), 2500); });
    }
    if (!items.length) list.append(emptyState("Nothing waiting", peer()?.up ? "Notifications from the phone show up here and as desktop notifications." : "The phone is not connected. Its notifications appear when it is back."));
  }
  listeners.add((ev) => { if (ev.ev === "notif.post" || ev.ev === "notif.remove" || ev.ev === "state") draw(); });
  draw();
}

// ---------- files ----------
const F = { path: "/" };
function viewFiles(root) {
  const pad = h("div", { class: "pad", style: "flex:1" });
  root.append(pad);
  const crumbs = h("div", { class: "crumbs grow" }), list = h("ul", { class: "list" }), jobs = h("div", {});
  const picker = h("input", { type: "file", multiple: true, hidden: true, onchange: () => { uploadAll([...picker.files]); picker.value = ""; } });
  let writable = false;
  const upBtn = h("button", { class: "btn main", onclick: () => picker.click() }, "Send files to phone");
  const dirBtn = h("button", { class: "btn", onclick: async () => { const name = prompt("Name of the new folder"); if (name && !/[\/\0]/.test(name)) { try { await req({ t: "fs.mkdir", path: join(F.path, name) }); load(); } catch (e) { toast(why(e)); } } } }, "New folder");
  pad.append(h("div", { class: "head" }, h("h1", {}, "Files on the phone")), h("div", { class: "row", style: "margin-bottom:10px" }, crumbs, dirBtn, upBtn, picker), jobs, list);
  const join = (a, b) => (a.endsWith("/") ? a : a + "/") + b;
  const fileUrl = (p, inline) => `/api/file?peer=${encodeURIComponent(S.peer)}&path=${encodeURIComponent(p)}${inline ? "&inline=true" : ""}`;
  async function load() {
    const parts = F.path.split("/").filter(Boolean);
    crumbs.replaceChildren(h("button", { onclick: () => { F.path = "/"; load(); } }, "Phone"), ...parts.flatMap((p, i) => ["/", h("button", { onclick: () => { F.path = "/" + parts.slice(0, i + 1).join("/"); load(); } }, p)]));
    list.replaceChildren(h("li", { class: "soft" }, "Loading…"));
    try {
      const r = await req({ t: "fs.list", path: F.path }, 20000);
      writable = !!r.writable;
      upBtn.disabled = dirBtn.disabled = !writable;
      const es = (r.entries || []).sort((a, b) => (b.dir - a.dir) || a.name.localeCompare(b.name, undefined, { numeric: true }));
      list.replaceChildren();
      for (const e of es) {
        const full = join(F.path, e.name);
        const isImg = /\.(jpe?g|png|gif|webp)$/i.test(e.name);
        const open = () => { if (e.dir) { F.path = full; load(); } else window.open(fileUrl(full, true), "_blank", "noopener"); };
        list.append(h("li", { tabindex: 0, ondblclick: open, onkeydown: (ev) => ev.key === "Enter" && ev.target.tagName === "LI" && open() },
          h("div", { class: "avatar sq" }, e.dir ? "▸" : isImg && e.size < 12e6 ? h("img", { src: fileUrl(full, true), alt: "", loading: "lazy" }) : (e.name.split(".").pop() || "").slice(0, 4).toLowerCase()),
          h("div", { class: "main", onclick: e.dir ? open : null, style: e.dir ? "cursor:pointer" : null }, h("div", { class: "t" }, e.name), h("div", { class: "s" }, e.dir ? "Folder" : `${fmtSize(e.size)}${e.mtime ? ", " + fmtTime(e.mtime * 1000) : ""}`)),
          h("div", { class: "rowacts" },
            e.dir ? null : h("a", { class: "btn bare", href: fileUrl(full), download: e.name }, "Download"),
            writable && !e.root ? h("button", { class: "btn bare", onclick: async () => { const name = prompt("New name", e.name); if (name && name !== e.name && !/[\/\0]/.test(name)) { try { await req({ t: "fs.rename", path: full, to: join(F.path, name) }); load(); } catch (er) { toast(why(er)); } } } }, "Rename") : null,
            writable && !e.root ? h("button", { class: "btn bare danger", onclick: async () => { if (confirm(`Delete ${e.name} from the phone? This cannot be undone.`)) { try { await req({ t: "fs.remove", path: full }, 60000); load(); } catch (er) { toast(why(er)); } } } }, "Delete") : null)));
      }
      if (!es.length) list.append(h("li", { class: "soft" }, F.path === "/" ? "The phone is not sharing any folders. Open Dragline on the phone and allow file access." : "This folder is empty."));
    } catch (e) { list.replaceChildren(failBox(e, load)); }
  }
  function uploadAll(files) {
    if (!writable) return toast("Open a folder on the phone first.");
    for (const f of files) {
      const bar = h("i", {}), row = h("div", { class: "small", style: "margin-bottom:8px;max-width:520px" }, `Sending ${f.name} (${fmtSize(f.size)})`, h("div", { class: "bar" }, bar));
      jobs.append(row);
      const x = new XMLHttpRequest();
      x.open("POST", `/api/upload?peer=${encodeURIComponent(S.peer)}&path=${encodeURIComponent(join(F.path, f.name))}`);
      x.upload.onprogress = (e) => { if (e.lengthComputable) bar.style.width = `${(e.loaded / e.total) * 100}%`; };
      x.onload = () => { row.remove(); if (x.status === 200) { toast(`${f.name} is on the phone`); load(); } else { let d = ""; try { d = JSON.parse(x.responseText).err; } catch {} toast(`${f.name} was not sent: ${d || "error"}`); } };
      x.onerror = () => { row.remove(); toast(`${f.name} was not sent: the daemon stopped answering`); };
      x.send(f);
    }
  }
  pad.ondragover = (e) => { e.preventDefault(); pad.classList.add("drop"); };
  pad.ondragleave = () => pad.classList.remove("drop");
  pad.ondrop = (e) => { e.preventDefault(); pad.classList.remove("drop"); uploadAll([...e.dataTransfer.files]); };
  load();
}

// ---------- phone screen ----------
const mirror = { active: false };
function viewScreen(root) {
  const canvas = h("canvas", { tabindex: 0, "aria-label": "Phone screen. Click to tap, drag to swipe, type to enter text." });
  const stage = h("div", { class: "stage" });
  const status = h("span", { class: "soft small" });
  const startBtn = h("button", { class: "btn main", onclick: start }, "Show phone screen");
  const key = (k, label) => h("button", { class: "btn", onclick: () => send({ t: "pin.key", k }, { ttl: 3 }) }, label);
  const soundBox = h("input", { type: "checkbox", id: "snd", checked: localStorage.sound !== "0", onchange: (e) => { localStorage.sound = e.target.checked ? "1" : "0"; if (gain) gain.gain.value = e.target.checked ? 1 : 0; } });
  const sound = h("label", { class: "row small", for: "snd", title: "Play what the phone's apps are playing. Calls are not included, and the phone keeps playing too." }, soundBox, "Sound");
  let actx = null, gain = null, adec = null, nextAt = 0;
  function startSound() {
    if (!("AudioDecoder" in window)) return false;
    actx = new AudioContext({ sampleRate: 48000, latencyHint: "interactive" });
    gain = actx.createGain(); gain.gain.value = soundBox.checked ? 1 : 0; gain.connect(actx.destination);
    adec = new AudioDecoder({
      output: (d) => {
        const buf = actx.createBuffer(d.numberOfChannels, d.numberOfFrames, d.sampleRate);
        for (let c = 0; c < d.numberOfChannels; c++) d.copyTo(buf.getChannelData(c), { planeIndex: c, format: "f32-planar" });
        d.close();
        mirror.heard = (mirror.heard || 0) + 1;
        const now = actx.currentTime;
        // Keep a small cushion; if we have fallen far behind or ahead, start over at now.
        if (nextAt < now + 0.02 || nextAt > now + 0.5) nextAt = now + 0.08;
        const src = actx.createBufferSource(); src.buffer = buf; src.connect(gain); src.start(nextAt);
        nextAt += buf.duration;
      },
      error: () => {},
    });
    adec.configure({ codec: "opus", sampleRate: 48000, numberOfChannels: 2 });
    return true;
  }
  function stopSound() { try { adec?.close(); } catch {} try { actx?.close(); } catch {} adec = actx = gain = null; }
  const bar = h("div", { class: "stagebar" }, startBtn, key("back", "Back"), key("home", "Home"), key("recents", "Recent apps"), key("notifications", "Notifications"), key("lock", "Lock"), sound, h("span", { style: "flex:1" }), status);
  root.append(bar, stage);
  const idle = (title, text) => stage.replaceChildren(emptyState(title, text, ["Show phone screen", start]));
  idle(S.screenEnded || "See and use the phone from here", "The phone asks for permission each time its screen is shared; approve it there. To click and type from here, Dragline also needs the accessibility permission on the phone.");
  S.screenEnded = null;
  let decoder = null, gotKey = false, ctx = canvas.getContext("2d"), dims = null, frames = 0, lastFrame = 0;

  async function start() {
    if (!("VideoDecoder" in window)) return toast("This browser cannot decode video here. Use a current Chrome, Edge or Firefox.");
    if (startBtn.disabled || mirror.active) return;
    startBtn.disabled = true; status.textContent = "Waiting for approval on the phone…";
    const codecs = [];
    for (const [name, cfg] of [["avc", "avc1.42E01F"], ["vp8", "vp8"]]) { try { if ((await VideoDecoder.isConfigSupported({ codec: cfg })).supported) codecs.push(name); } catch {} }
    if (!codecs.length) { startBtn.disabled = false; status.textContent = ""; return toast("This browser has no H.264 or VP8 decoder available."); }
    try {
      const canSound = startSound();
      const r = await req({ t: "screen.start", max: 1600, fps: 30, codecs, audio: canSound }, 70000);
      if (r.audio && r.audio !== "on") {
        stopSound();
        sound.title = r.audio === "needs-permission" ? "No sound: the phone has not allowed Dragline to record audio. Allow it in the phone's Settings → Apps → Dragline → Permissions." : "No sound: this phone cannot share what apps are playing.";
        soundBox.disabled = true; soundBox.checked = false;
        if (r.audio === "needs-permission") toast("Sharing without sound: allow audio recording for Dragline on the phone to hear it.", 6000);
      }
      dims = { w: r.w, h: r.h };
      canvas.width = r.w; canvas.height = r.h;
      fit();
      decoder = new VideoDecoder({ output: (f) => { if (canvas.width !== f.displayWidth || canvas.height !== f.displayHeight) { canvas.width = f.displayWidth; canvas.height = f.displayHeight; fit(); } ctx.drawImage(f, 0, 0); f.close(); frames++; }, error: () => { gotKey = false; send({ t: "screen.key" }, { class: "fast" }); reconfigure(r.codec); } });
      const reconfigure = (codec) => { try { if (decoder.state !== "closed") decoder.reset(); decoder.configure({ codec: codec === "vp8" ? "vp8" : "avc1.42E01F", optimizeForLatency: true }); } catch {} };
      reconfigure(r.codec);
      gotKey = false;
      onVideo = (buf) => {
        const v = new DataView(buf);
        const isKey = v.getUint8(0) & 1, ts = Number(v.getBigUint64(1));
        if (v.getUint8(0) & 2) {
          if (adec && adec.state === "configured" && adec.decodeQueueSize < 20) try { adec.decode(new EncodedAudioChunk({ type: "key", timestamp: ts, data: new Uint8Array(buf, 9) })); } catch {}
          return;
        }
        lastFrame = performance.now();
        if (!gotKey && !isKey) { send({ t: "screen.key" }, { class: "fast" }); return; }
        gotKey = true;
        // Behind by more than a few frames: drop to the next keyframe instead of lagging.
        if (decoder.decodeQueueSize > 6 && !isKey) { gotKey = false; send({ t: "screen.key" }, { class: "fast" }); return; }
        try { decoder.decode(new EncodedVideoChunk({ type: isKey ? "key" : "delta", timestamp: ts, data: new Uint8Array(buf, 9) })); } catch { gotKey = false; }
      };
      mirror.active = true;
      stage.replaceChildren(canvas); canvas.focus();
      startBtn.textContent = "Stop"; startBtn.disabled = false; startBtn.onclick = () => stop();
      lastFrame = performance.now(); unanswered = 0;
      status.textContent = `${r.w}×${r.h}`;
    } catch (e) {
      stopSound();
      startBtn.disabled = false; status.textContent = "";
      toast(e.code === "denied" ? "Screen sharing was not approved on the phone." : why(e), 6000);
    }
  }
  function stop(why) {
    S.screenEnded = why || null;
    stopSound();
    if (mirror.active) send({ t: "screen.stop" });
    mirror.active = false; onVideo = null;
    try { decoder?.close(); } catch {}
    decoder = null;
    if (S.view === "screen") show("screen");
  }
  function fit() { if (!dims) return; const k = Math.min(stage.clientWidth / canvas.width, (stage.clientHeight - 24) / canvas.height, 1); canvas.style.width = canvas.width * k + "px"; canvas.style.height = canvas.height * k + "px"; }
  const onResize = () => fit();
  window.addEventListener("resize", onResize);

  // Pointer: a short press without movement is a tap; anything else is sent as the path it traced.
  let path = null;
  const pos = (e) => { const r = canvas.getBoundingClientRect(); return [Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)), Math.min(1, Math.max(0, (e.clientY - r.top) / r.height))]; };
  canvas.onpointerdown = (e) => { canvas.setPointerCapture(e.pointerId); canvas.focus(); const [x, y] = pos(e); path = { t0: performance.now(), pts: [[x, y, 0]] }; e.preventDefault(); };
  canvas.onpointermove = (e) => { if (!path) return; const [x, y] = pos(e); const last = path.pts[path.pts.length - 1]; const t = Math.round(performance.now() - path.t0); if (t - last[2] >= 12 && path.pts.length < 400) path.pts.push([x, y, t]); };
  canvas.onpointerup = (e) => {
    if (!path) return;
    const [x, y] = pos(e), t = Math.round(performance.now() - path.t0), [x0, y0] = path.pts[0];
    const moved = Math.hypot((x - x0) * canvas.width, (y - y0) * canvas.height);
    if (moved < 12 && t < 350) send({ t: "pin.tap", x: x0, y: y0 }, { ttl: 3 });
    else { path.pts.push([x, y, Math.max(t, path.pts[path.pts.length - 1][2] + 1)]); send({ t: "pin.swipe", pts: path.pts.map(([a, b, c]) => [+a.toFixed(4), +b.toFixed(4), c]) }, { ttl: 3 }); }
    path = null;
  };
  canvas.onpointercancel = () => { path = null; };
  canvas.oncontextmenu = (e) => { e.preventDefault(); send({ t: "pin.key", k: "back" }, { ttl: 3 }); };
  let wheelAcc = 0, wheelTimer = null, wheelAt = null;
  canvas.onwheel = (e) => {
    e.preventDefault();
    wheelAcc += e.deltaY; wheelAt = pos(e);
    clearTimeout(wheelTimer);
    wheelTimer = setTimeout(() => {
      const [x, y] = wheelAt, dy = Math.max(-0.4, Math.min(0.4, -wheelAcc / 900));
      wheelAcc = 0;
      const y1 = Math.min(0.98, Math.max(0.02, y + dy));
      send({ t: "pin.swipe", pts: [[x, y, 0], [x, (y + y1) / 2, 60], [x, y1, 120]] }, { ttl: 3 });
    }, 50);
  };
  const KEYS = { Enter: "enter", Backspace: "backspace", Escape: "back" };
  canvas.onkeydown = (e) => {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    if (KEYS[e.key]) { send({ t: "pin.key", k: KEYS[e.key] }, { ttl: 3 }); e.preventDefault(); }
    else if (e.key.length === 1 || [...e.key].length === 1) { send({ t: "pin.text", text: e.key }, { ttl: 5 }); e.preventDefault(); }
  };
  canvas.onpaste = (e) => { const t = e.clipboardData?.getData("text"); if (t) { send({ t: "pin.text", text: t }, { ttl: 5 }); e.preventDefault(); } };

  // A still screen sends nothing, so silence alone means little; but a phone that is
  // sharing answers a request for a full picture. Unanswered requests mean it stopped.
  let unanswered = 0, downSince = 0, screenOff = false;
  const watchdog = setInterval(() => {
    if (!mirror.active) return;
    if (!peer()?.up) {
      downSince = downSince || performance.now();
      status.textContent = "Phone disconnected, waiting for it…";
      // The phone gives up a share it cannot deliver after half a minute; so do we.
      if (performance.now() - downSince > 40000) stop("The phone stayed disconnected, so screen sharing ended");
      return;
    }
    downSince = 0;
    if (screenOff) { status.textContent = "The phone's screen is off"; unanswered = 0; return; }
    if (performance.now() - lastFrame > 4000) {
      if (++unanswered > 4) return stop("The phone stopped sharing its screen");
      status.textContent = "No picture arriving, asking again…";
      send({ t: "screen.key" }, { class: "fast" });
    } else { unanswered = 0; if (dims) status.textContent = `${canvas.width}×${canvas.height}`; }
  }, 2000);
  listeners.add((ev) => {
    if (ev.ev === "msg" && ev.peer === S.peer && ev.msg.t === "screen.info") { if (ev.msg.stopped && mirror.active) stop("Screen sharing ended on the phone"); else if ("off" in ev.msg) { screenOff = !!ev.msg.off; lastFrame = performance.now(); } }
  });
  teardown = () => { clearInterval(watchdog); window.removeEventListener("resize", onResize); if (mirror.active) { send({ t: "screen.stop" }); mirror.active = false; } stopSound(); onVideo = null; try { decoder?.close(); } catch {} };
}

// ---------- devices and settings ----------
function viewDevices(root) {
  const pad = h("div", { class: "pad" });
  root.append(pad);
  const st = S.state;
  if (!st) return;
  pad.append(h("div", { class: "head" }, h("h1", {}, "Devices and settings")));

  // Pairing
  const pairCard = h("div", { class: "card" });
  if (st.pairing) {
    pairCard.append(h("h2", {}, "Enter this code on the phone"), h("div", { class: "code" }, st.pairing.code),
      h("p", { class: "soft" }, `In the Dragline app, tap Pair, choose ${st.me.name}, and type the code. It works once and expires in ${Math.ceil(st.pairing.secs / 60)} min.`),
      h("button", { class: "btn", onclick: () => api("/api/pair/cancel", {}) }, "Cancel"));
  } else {
    pairCard.append(h("h2", {}, st.peers.length ? "Pair another phone" : "Pair your phone"),
      h("p", { class: "soft" }, "Install the Dragline app on the phone, then show a code here and enter it there. Both devices need to reach each other once for this: the same Wi-Fi, or Tailscale."),
      h("button", { class: "btn main", onclick: () => api("/api/pair", { ttl: 180 }).catch((e) => toast(e.message)) }, "Show a pairing code"));
  }
  pad.append(pairCard);

  // Each item, with the switch that governs each direction on this computer and
  // the phone's matching switch (as it last reported), so a direction that is off on
  // the other side says so. [label, phone → computer, computer → phone]
  const ITEMS = [
    ["Clipboard", ["clipboard", "Copy on the phone, paste here"], ["clipboard", "Copy here, paste on the phone"]],
    ["Notifications", ["notifications", "The phone's notifications appear here"], ["notifications", "This computer's notifications appear on the phone"]],
    ["Files", ["files", "The phone can browse the folders shared below"], ["files", "Browse the phone's storage from here"]],
    ["Screen", ["screen", "The phone can see this screen"], ["screen", "See the phone's screen here"]],
    ["Control", ["input", "The phone works as touchpad and keyboard"], ["control", "Tap and type on the phone from here"]],
    ["Links", ["open", "Links shared from the phone open here"], ["open", "Send links to the phone"]],
    ["Terminal", ["terminal", "The phone can open a terminal here and run any command as you. Off unless you turn it on."], null],
    ["Text messages", null, ["sms", "Read and send texts from here"]],
    ["Calls", null, ["calls", "See, place and answer calls from here"]],
    ["Contacts", null, ["contacts", "See the phone's contacts, with names and photos for numbers"]],
    ["Changing contacts", null, ["contactedit", "Add, change and delete contacts from here"]],
    ["Ring", null, ["ring", "Make the phone ring to find it"]],
  ];
  const PERM = { ok: "", off: "switched off on the phone", "needs-permission": "needs permission on the phone" };
  for (const p of st.peers) {
    const card = h("div", { class: "card" });
    const rung = p.up ? `Connected over ${(RUNGS.find((r) => r[0] === p.link?.rung) || [0, "?"])[1].toLowerCase()} (${p.link?.label || ""})` : "Not connected";
    card.append(h("div", { class: "row" }, h("h2", { class: "grow" }, p.name), h("button", { class: "btn", disabled: !p.up, onclick: () => { api("/api/send", { peer: p.id, msg: { t: "ring", on: true }, ttl: 30 }).then(() => toast(`${p.name} is ringing. Stop it from the phone.`)).catch((e) => toast(e.message)); } }, "Ring it"),
      h("button", { class: "btn", disabled: !p.up, onclick: () => api("/api/clip", { peer: p.id }).then(() => toast("Clipboard sent")).catch((e) => toast(e.message)) }, "Send clipboard"),
      h("button", { class: "btn", disabled: !p.up, onclick: () => { const url = prompt("Link to open on the phone"); if (url && /^https?:\/\//i.test(url.trim())) api("/api/send", { peer: p.id, msg: { t: "share", url: url.trim() }, ttl: 300 }).then(() => toast("Link sent to the phone")).catch((e) => toast(e.message)); else if (url) toast("That is not a web link."); } }, "Send a link")),
      h("p", { class: "soft small" }, `${rung}. Key fingerprint ${p.fingerprint}.`));
    const theirs = p.info || {};
    const cell = (dir, spec) => {
      if (!spec) return h("div", {});
      const [key, desc] = spec;
      // Phone → computer: our allow, their send. Computer → phone: our send, their allow.
      const mine = dir === "in" ? p.allow[key] : p.send[key];
      const other = dir === "in" ? theirs.send?.[key] : theirs.allow?.[key];
      const id = `d-${p.id}-${dir}-${key}`;
      return h("div", { class: "dir" },
        h("input", { type: "checkbox", class: "switch", id, checked: mine, onchange: (e) => api("/api/allow", { peer: p.id, feature: key, value: e.target.checked, dir: dir === "in" ? "allow" : "send" }).catch((er) => toast(er.message)) }),
        h("label", { for: id }, h("div", { class: "small" }, desc), mine && other === false ? h("div", { class: "small warn" }, "Off on the phone") : null));
    };
    const grid = h("div", { class: "dirs" }, h("div", {}), h("div", { class: "soft small" }, "Phone → computer"), h("div", { class: "soft small" }, "Computer → phone"));
    for (const [label, inbound, outbound] of ITEMS) grid.append(h("div", { class: "item" }, label), cell("in", inbound), cell("out", outbound));
    card.append(h("h3", { style: "margin:14px 0 8px" }, "What goes which way"), grid);
    if (p.terminals) card.append(h("p", { class: "small warn" }, `${p.terminals === 1 ? "A terminal is" : p.terminals + " terminals are"} open from this phone right now. Switching Terminal off closes ${p.terminals === 1 ? "it" : "them"}.`));
    const perms = p.info?.perms || {};
    const lacking = Object.entries(perms).filter(([, v]) => v !== "ok");
    if (lacking.length) card.append(h("h3", { style: "margin:16px 0 6px" }, "On the phone"), h("ul", { class: "soft small", style: "margin:0;padding-left:18px" }, lacking.map(([k, v]) => h("li", {}, `${k}: ${PERM[v] || v}`))));
    const hosts = h("input", { type: "text", value: (p.manual || []).join(", "), placeholder: "phone.tailnet.ts.net, 203.0.113.7:47120", "aria-label": "Extra addresses" });
    card.append(h("h3", { style: "margin:16px 0 6px" }, "Extra addresses to try"), h("p", { class: "soft small" }, "Usually empty: the devices tell each other their addresses. Add a name or address here only if the phone is reachable somewhere they would not find on their own."),
      h("div", { class: "row" }, h("div", { class: "grow" }, hosts), h("button", { class: "btn", onclick: () => api("/api/manual", { peer: p.id, hosts: hosts.value.split(",") }).then(() => toast("Saved")).catch((e) => toast(e.message)) }, "Save")),
      h("div", { style: "margin-top:16px" }, h("button", { class: "btn danger", onclick: () => { if (confirm(`Forget ${p.name}? It will have to be paired again to reconnect.`)) api("/api/unpair", { peer: p.id }).catch((e) => toast(e.message)); } }, "Forget this phone")));
    pad.append(card);
  }

  // Shared folders
  const cfg = st.config;
  const shares = h("div", { class: "card" }, h("h2", {}, "Folders the phone can open"));
  const rows = h("div", { style: "display:grid;grid-template-columns:1fr 2fr auto auto;gap:8px;align-items:center" });
  const draft = cfg.share.map((s) => ({ ...s }));
  const drawShares = () => {
    rows.replaceChildren();
    draft.forEach((s, i) => rows.append(
      h("input", { type: "text", value: s.name, "aria-label": "Name", oninput: (e) => { s.name = e.target.value; } }),
      h("input", { type: "text", value: s.path, "aria-label": "Folder", oninput: (e) => { s.path = e.target.value; } }),
      h("label", { class: "small row" }, h("input", { type: "checkbox", checked: s.writable, onchange: (e) => { s.writable = e.target.checked; } }), "can change"),
      h("button", { class: "btn bare", onclick: () => { draft.splice(i, 1); drawShares(); } }, "Remove")));
  };
  drawShares();
  shares.append(rows, h("div", { class: "row", style: "margin-top:10px" },
    h("button", { class: "btn", onclick: () => { draft.push({ name: "", path: "~/", writable: false }); drawShares(); } }, "Add a folder"),
    h("button", { class: "btn main", onclick: () => api("/api/config", { share: draft.filter((s) => s.name.trim() && s.path.trim()).map((s) => ({ ...s, name: s.name.trim(), path: s.path.trim() })) }).then(() => toast("Saved")).catch((e) => toast(e.message)) }, "Save folders")));
  pad.append(shares);

  const toggles = h("div", { class: "card" }, h("h2", {}, "This computer"));
  const g2 = h("div", { class: "switches" });
  g2.append(h("label", { for: "c-notif" }, h("div", {}, "Desktop notifications"), h("div", { class: "soft small" }, "Pop up the phone's notifications on this desktop. They are always listed under Notifications.")),
    h("input", { type: "checkbox", class: "switch", id: "c-notif", checked: cfg.notifications.show, onchange: (e) => api("/api/config", { notifications: { show: e.target.checked } }).catch((er) => toast(er.message)) }));
  g2.append(h("label", { for: "c-prev" }, h("div", {}, "Link previews"), h("div", { class: "soft small" }, "Show the title and picture of links in text messages. This computer fetches them, so the linked site sees its address, as it would see the phone's.")),
    h("input", { type: "checkbox", class: "switch", id: "c-prev", checked: cfg.messages?.previews !== false, onchange: (e) => api("/api/config", { messages: { previews: e.target.checked } }).catch((er) => toast(er.message)) }));
  toggles.append(g2);
  if (cfg.notifications.muted.length) toggles.append(h("p", { class: "soft small", style: "margin-top:12px" }, "Muted apps: ", cfg.notifications.muted.map((pkg) => h("button", { class: "btn bare", title: "Unmute", onclick: () => api("/api/config", { notifications: { muted: cfg.notifications.muted.filter((x) => x !== pkg) } }) }, `${pkg} ×`))));
  if (!st.caps.clipboard) toggles.append(h("p", { class: "warn small" }, "Clipboard sync is unavailable: this desktop does not offer the wlr-data-control protocol."));
  if (st.caps.input_error) toggles.append(h("p", { class: "warn small" }, `The phone cannot control this computer: ${st.caps.input_error}`));
  toggles.append(h("p", { class: "soft small", style: "margin-top:12px" }, `Dragline ${st.me.version}. This computer's key fingerprint is ${st.me.fingerprint}; it listens on port ${st.me.port}.`));
  pad.append(toggles);
}

// Pairing countdown and discovered devices change without an event; refresh gently.
setInterval(() => { if (S.view === "devices" && S.state?.pairing && wsOpen) api("/api/state").then((s) => { const had = S.state.pairing; S.state = s; if (!s.pairing || s.pairing.code !== had.code || s.peers.length !== $("#view").querySelectorAll(".card .switches").length) show("devices"); }).catch(() => {}); }, 3000);
window.addEventListener("hashchange", () => show(location.hash.slice(1)));
drawLine(); drawNav(); connect();
