# Dragline protocol

Two layers. The **link/session layer** (framing, encryption, acknowledgement, resumption,
the ladder) lives entirely in `crates/core` and is described in the module docs there. This
file is the **application layer**: the messages the desktop and the phone exchange once a
session is up.

A message is a JSON object (the *head*) plus an optional binary *blob*. The head always has
`t`, the message type. A request carries `id`; its reply has `t` = `<t>.ok` or `<t>.err`,
echoes the id in `re`, and an error reply has `err` (a short word: `denied`, `unsupported`,
`permission`, `fs`, `failed`) and `detail` (a sentence for people). Receivers ignore types and
fields they do not know.

Each message travels in one of four classes:

| Class | Meaning |
|---|---|
| reliable | queued, acknowledged, replayed after reconnect. May carry a TTL after which an unsent message is dropped. |
| fast | small, sent only if a link is up right now (pointer motion). |
| media | video frames; dropped whole if the link is backed up. |
| bulk | file data; waits for room, lowest priority, dropped if the link dies (the requester retries). |

"D→P" means desktop to phone. Times are Unix milliseconds unless said otherwise.

## Both directions

| `t` | Class | Fields | Notes |
|---|---|---|---|
| `info` | reliable | `name`, `kind`, `version`, `os`, `features: [string]`, phone adds `battery`, `charging`, `sims: [{id, name}]`, `perms: {feature: "ok"\|"off"\|"needs-permission"}` | Sent by each side whenever a session comes up, and again when any of it changes. |
| `clip.set` | reliable, TTL 60 s | `text` | The sender's clipboard changed. Receiver sets its clipboard and must not echo it back. |
| `fs.list` | request | `path` | Reply: `path`, `writable`, `entries: [{name, dir, size, mtime}]`. `/` lists the shared roots. |
| `fs.stat` | request | `path` | Reply: `dir`, `size`, `mtime`. |
| `fs.read` | request | `path`, `off`, `len` (≤ 1 MiB) | Reply (bulk): `off`, `size`, `mtime`, `eof`; blob = the bytes. |
| `fs.write` | request (bulk) | `path`, `off`, `last`, `mtime`; blob | Written to a `.dragline-part` file, renamed into place on `last`. Reply: `off` (next offset). |
| `fs.mkdir` `fs.remove` `fs.rename` | request | `path` (+ `to`) | |

## Phone → desktop

| `t` | Class | Fields |
|---|---|---|
| `battery` | reliable, TTL 60 s | `level` (0–100), `charging` |
| `notif.sync` | reliable | `keys: [string]`: every notification currently showing. The desktop drops any it has that are not listed. Sent when a session comes up, followed by a `notif.post` for each. |
| `notif.post` | reliable | `key`, `pkg`, `app`, `title`, `text`, `time`, `silent`, `ongoing`, `actions: [{title, reply}]`; blob = optional PNG (the large icon: a contact photo, album art) |
| `notif.remove` | reliable | `key` |
| `sms.event` | reliable | `message` (same shape as in `sms.messages`): a message arrived or one of ours changed state |
| `sms.status` | reliable | `cid`, `status` (`sent`\|`failed`\|`delivered`), `error` |
| `call.state` | reliable | `state` (`idle`\|`ringing`\|`active`), `number`, `name` |
| `share` | reliable | `url` or `text`: the user shared something to the desktop |
| `in.move` | fast | `dx`, `dy` (desktop pixels, float) |
| `in.abs` | fast | `x`, `y` (0–1 within the output being cast) |
| `in.scroll` | fast | `dx`, `dy` (wheel notches, float; `dy` > 0 scrolls down) |
| `in.btn` | reliable, TTL 3 s | `b` (0 left, 1 right, 2 middle), `down` |
| `in.key` | reliable, TTL 3 s | `code` (Linux evdev key code), `down` |
| `in.text` | reliable, TTL 5 s | `text`: typed as Unicode regardless of layout |
| `term.open` | request | `cols`, `rows`. Starts a login shell on a pseudo-terminal. Reply: `term` (its number). `err: "denied"` unless the computer's `allow.terminal` is on for this phone. |
| `term.in` | reliable | `term`; blob = bytes typed |
| `term.size` | reliable | `term`, `cols`, `rows` |
| `term.ack` | reliable, TTL 60 s | `term`, `n`: output up to byte `n` has been drawn. The computer stops reading the shell while more than 1 MiB is unacknowledged. |
| `term.keep` | reliable, TTL 60 s | `terms: [number]`: still wanted. Sent every 30 s while a terminal is on screen; one not used or kept for 30 minutes is closed. |
| `term.close` | reliable | `term`: end the shell |

The computer answers with `term.out` (reliable; `term`, `n` = bytes sent so far
including this blob; blob = output) and, once, `term.end` (`term`, and `code` when the
shell exited by itself or `why` when the computer ended it). A message about a terminal
the computer does not have gets a `term.end` back.

Requests the phone makes: `screen.start`, `screen.stop`, `screen.key` (below), with the
desktop as the source.

## Desktop → phone

| `t` | Class | Fields |
|---|---|---|
| `notif.dismiss` | reliable | `key` |
| `notif.action` | reliable, TTL 60 s | `key`, `index`, `text` (for reply actions) |
| `notif.icon` | request | `pkg`. Reply blob = the app's icon, PNG. |
| `sms.threads` | request | `limit`. Reply: `threads: [{id, addrs: [string], names: [string], snippet, date, read, count}]` newest first. A group chat whose only address is its own identifier (`…@rcs.google.com`) also has `group: true`, `members: [string]` (numbers of those who wrote in it recently) and `memberNames`. |
| `sms.messages` | request | `thread`, `before` (date, optional), `limit`. Reply: `messages: [{id, kind: "sms"\|"mms", thread, from, out, body, date, read, status, parts: [{id, mime, name}]}]` oldest first |
| `sms.send` | request, TTL 120 s | `to: [string]`, `body`, `cid` (client id; the phone ignores a `cid` it has already handled), `sim` (optional). Reply means "handed to the radio"; the result follows as `sms.status`. |
| `sms.part` | request | `part` (a part's `id` from `sms.messages`). Reply (bulk) blob = the MMS attachment; `mime`. HEIC and HEIF pictures are converted to JPEG. |
| `contacts.list` | request | Reply: `contacts: [{id, name, starred, photo, numbers: [string], phones: [{number, type, custom, label}], emails: [{address, type, custom, label}]}]` and `editable` (changes would be accepted). `photo` is empty, or a token that changes when the photo does. `type` is Android's number for the kind (mobile, home, work…), `custom` its text when the kind is a custom one, `label` either of them in words. |
| `contacts.photo` | request | `contact`, `big` (optional: full size instead of thumbnail). Reply (bulk) blob = the photo; `mime`. |
| `contacts.save` | request | `contact` (omit to create), `name`, `phones: [{number, type, custom}]`, `emails: [{address, type, custom}]`. Numbers and addresses replace the contact's existing ones. Reply: `contact`. |
| `contacts.delete` | request | `contact` |

A request's own fields must not be called `id`: that name carries the request number.
| `call.log` | request | `limit`. Reply: `calls: [{number, name, type: "in"\|"out"\|"missed"\|"rejected", date, duration}]` |
| `call.dial` | request | `number` |
| `call.answer` `call.end` `call.silence` | request | |
| `ring` | reliable, TTL 30 s | `on` |
| `pin.tap` | reliable, TTL 3 s | `x`, `y` (0–1) |
| `pin.swipe` | reliable, TTL 3 s | `pts: [[x, y, ms], …]`: a path with times from its start; a long press is a path that stays put |
| `pin.key` | reliable, TTL 3 s | `k`: `back`, `home`, `recents`, `notifications`, `quick`, `lock`, `enter`, `backspace`, `power` |
| `pin.text` | reliable, TTL 5 s | `text` |

## Screen casting (either direction)

The viewer sends requests to the source.

| `t` | Class | Fields |
|---|---|---|
| `screen.start` | request (60 s) | `max` (longest side, px), `fps`, `codecs: ["avc", "vp8"]` in order of preference, `output` (desktop source only). Reply: `w`, `h`, `codec`, `outputs: [string]`. A phone answers only after the user has approved the capture on the phone. |
| `screen.key` | fast | Ask for a keyframe (the viewer lost frames). |
| `screen.stop` | reliable | |
| `v` | media | source → viewer. `k` (keyframe), `ts` (µs); blob = one access unit (H.264 Annex B, or a VP8 frame). The first frame and every keyframe carry the parameter sets in-band. |
| `screen.info` | reliable | source → viewer: `w`, `h` changed (rotation), or `stopped: true`. |

## What each side lets the other do

Every feature is checked on the device that performs it, against that device's own switch for
that peer, and on Android against the system permission as well. A refused request gets
`err: "denied"` (switched off in Dragline) or `err: "permission"` (Android has not granted it).

Desktop switches: `clipboard`, `notifications`, `files`, `input`, `screen`, `open`, `terminal` (default **off**).
Phone switches: `clipboard`, `notifications`, `sms`, `calls`, `contacts`, `contactedit`, `files`, `screen`, `control`, `ring`.

## Errors without a request

| `t` | Direction | Fields | Meaning |
|---|---|---|---|
| `error` | desktop → phone | `about` (feature, e.g. `input`), `detail` | Something the phone asked for with a one-way message could not be done, for instance pointer control on a desktop without the needed Wayland protocols. Shown to the user; no reply. |

## Directions

Every item has up to two directions, and each direction has two halves: the sender's
`send` switch and the receiver's `allow` switch, both stored per peer on the device
they belong to. Something flows A → B only when A's `send[item]` and B's `allow[item]`
are both on. A device only ever changes its own halves. A missing key means the default.

Each side reports its halves in `info`, as `allow` and `send` objects of booleans, and
sends `info` again whenever one changes, so both UIs can say "off on the other device".

| Item | Phone → computer | Computer → phone |
|---|---|---|
| Clipboard | phone `send.clipboard`, computer `allow.clipboard` | computer `send.clipboard`, phone `allow.clipboard` |
| Notifications | phone `send.notifications`, computer `allow.notifications` | computer `send.notifications` (default **off**), phone `allow.notifications` |
| Files | phone `send.files` (browse the computer), computer `allow.files` | computer `send.files` (browse the phone), phone `allow.files` |
| Screen | phone `send.screen` (view the computer), computer `allow.screen` | computer `send.screen` (view the phone), phone `allow.screen` |
| Control | phone `send.input` (touchpad, keyboard), computer `allow.input` | computer `send.control` (tap, type), phone `allow.control` |
| Links and shared files | phone `send.open`, computer `allow.open` | computer `send.open`, phone `allow.open` |
| Terminal | phone `send.terminal`, computer `allow.terminal` (default **off**) | |
| Text messages | | computer `send.sms`, phone `allow.sms` |
| Calls | | computer `send.calls`, phone `allow.calls` |
| Contacts | | computer `send.contacts`, phone `allow.contacts` |
| Changing contacts | | computer `send.contactedit`, phone `allow.contactedit` |
| Ring | | computer `send.ring`, phone `allow.ring` |

A sender whose `send` half is off does not send, and hides or disables that part of
its UI. A receiver whose `allow` half is off ignores one-way messages and answers
requests with `denied`.

### Computer → phone notifications

Same messages as the other direction, with the roles swapped: the computer sends
`notif.post` `{key, app, title, text, time}` and `notif.remove` `{key}`; the phone shows
them and sends `notif.dismiss` `{key}` when the user swipes one away, which closes it
on the computer. Notifications that Dragline itself put up are never sent back.

### Computer → phone links

`share` `{url}` or `{text}` from the computer: the phone opens the link (or copies the
text and shows it) when `allow.open` is on.

### Sound with the phone's screen

`screen.start` may carry `audio: true`. The reply's `audio` is `"on"`, or the reason
there is none: `"off"`, `"needs-permission"`, `"unsupported"`. Sound arrives as `a`
media messages `{ts}` whose blob is one Opus packet (48 kHz stereo, 20 ms); none are
sent while nothing is playing.

`screen.info {off: true|false}` says the phone's screen went off or came back, and
`screen.info {stopped: true}` also answers a `screen.key` when nothing is being shared.
