# Dragline

**[dragline.twc-pages.arachnida-apps.com](https://dragline.twc-pages.arachnida-apps.com)**: what it does, downloads and setup.

Your phone and your computer, held together by a line that does not let go.

Dragline links an Android phone to a Linux desktop: shared clipboard, text messages,
calls, notifications, a trackpad and keyboard for the computer, files in both
directions, and each device's screen on the other. It is written in Rust (the Android
app is a thin Kotlin shell around the same Rust core) and licensed under the GNU GPL v3.0.

It exists because KDE Connect drops out too often and Phone Link is Windows-only.
Reliability is the thing it optimises for; see [How it stays connected](#how-it-stays-connected).

## What it does

| | Phone → computer | Computer → phone |
|---|---|---|
| Clipboard | Copy on the phone, paste on the computer | Copy on the computer, paste on the phone |
| Text messages | | Read and send SMS, read MMS, from the web UI or `dragline sms`. Pictures show in the conversation, sound and video play there, other attachments download; links are clickable and show a preview |
| Contacts | | The phone's address book with photos: search, text or call anyone, add, edit and delete contacts |
| Calls | Incoming calls appear as a notification with Answer, Decline and Silence | Dial, answer and hang up; call log |
| Notifications | Mirrored as desktop notifications with their actions and inline reply; dismissing here dismisses there | The computer's notifications on the phone (off until you switch it on) |
| Pointer and keyboard | Trackpad with acceleration, tap, drag, two-finger scroll and right-click; full keyboard including Unicode | Tap, swipe, type and press Back/Home from the mirrored screen |
| Files | Browse the folders the computer shares | Browse the phone's storage; resumable transfers both ways |
| Terminal | A terminal on the computer, from the phone (off until you switch it on, on the computer) | |
| Screen | The computer's screen on the phone (H.264) | The phone's screen, with the sound of its apps, in Dragline's window |
| Also | Share links and files to the computer | Send links to the phone, ring a lost phone, battery level, a tray icon, a waybar module |

### Every direction has its own switch

Each item can run both ways, one way, or not at all. Both devices show the same list
with a switch per direction:

| Item | Phone → computer | Computer → phone |
|---|---|---|
| Clipboard | ✓ | ✓ |
| Notifications | ✓ | ✓ (off by default) |
| Files | the phone browses the computer | the computer browses the phone |
| Screen | the phone views the computer | the computer views the phone |
| Control | touchpad and keyboard | tap and type on the phone |
| Links | ✓ | ✓ |
| Terminal | ✓ (off by default) | |
| Text messages, calls, contacts, changing contacts, ring | | ✓ |

A direction works only when the sending device is set to send and the receiving
device is set to accept, and each device changes only its own half. So neither device
can switch on something the other has refused, and when a direction is off on the
other side the switch says so.

## Install

### Computer

On Debian 12+, Ubuntu 22.04+ and their relatives (x86-64), download the `.deb` from the
[releases page](../../releases), then:

```sh
sudo apt install ./dragline_*_amd64.deb
dragline service install               # start now and at every login
dragline open                          # opens Dragline's window
```

To build the package yourself, run `packaging/deb/build.sh --portable`, which needs only
podman or docker and writes to `target/deb/`.

Anywhere else, install from source:

```sh
cargo install --path crates/daemon     # installs the `dragline` binary
dragline service install               # start at login, add the tray icon and the app launcher entry
dragline open                          # opens Dragline's window
```

`dragline open` (or the launcher entry, or a click on the tray icon) opens Dragline in
its own window when Chrome, Chromium, Brave, Edge or Vivaldi is installed, and in a
browser tab otherwise. Set `window = false` in `config.toml` to always use a tab. The
tray icon needs a bar with a tray (waybar's `tray` module, for instance).

Building needs a C++ compiler (the H.264 encoder is built from source). Without the
service, run `dragline daemon` yourself.

### Phone

Download the APK from the [releases page](../../releases), or build it:

```sh
cd android && ./build-rust.sh && ./gradlew assembleRelease
```

Needs a full JDK 17 or newer (not just a JRE), the Android SDK and NDK, `cargo-ndk`, and
the Android Rust targets. For a signed build, put `storeFile`, `storePassword`,
`keyAlias` and `keyPassword` in `android/keystore.properties`.

#### If Android will not let you grant a permission

Android treats apps installed from an APK as restricted: the switches for notification
access and accessibility are greyed out, or a "Restricted setting" message appears.
To lift that for Dragline:

1. Try to turn the permission on once, so Android registers the attempt.
2. Open Settings → Apps → Dragline (the app has a button for this).
3. Tap ⋮ in the top right corner and choose **Allow restricted settings**.
4. Go back and turn the permission on.

### Pair

1. On the computer: `dragline pair` (or Devices → Show a pairing code).
2. On the phone: tap Pair, pick the computer, type the eight digits.

Pairing needs the two devices to reach each other directly once: the same network,
Tailscale, or a USB cable (`dragline usb`).

## How it stays connected

Dragline separates the *session* from the *links* that carry it.

- **The session survives everything.** Messages are numbered, acknowledged and kept
  until the other side confirms them. When a link dies, whatever was in flight is sent
  again on the next one, exactly once and in order. Wi-Fi to mobile data, a suspended
  laptop, an app killed and restarted: the conversation continues where it was.
- **Links form a ladder**, tried in order of quality and raced against each other:

  | Rung | Path |
  |---|---|
  | USB | `adb reverse`, for when there is no network at all |
  | Local network | Found by broadcast, or remembered addresses |
  | Tailscale | Used automatically when both devices are on a tailnet; not required |
  | Direct | Any address you add by hand (port forward, VPN, DNS name) |
  | Relay | A small server that splices two outbound connections; it sees only ciphertext |

  Both sides listen and both sides dial. A better rung replaces a worse one as soon as
  it works, and a spare link is kept warm so losing the best one costs nothing.
- **Dead paths are noticed quickly**: 6 s while in use, at once after the phone wakes
  or changes network. Idle links send nothing, so the phone's radio can sleep.
- **Android is told the truth.** The app runs a foreground service of the
  `connectedDevice` type, asks to be exempt from battery optimisation, restarts after
  boot and after updates, and reacts to connectivity changes instead of polling.

The reliability claims are tested: `cargo test -p dragline-core` runs the two ends
through a proxy that cuts, freezes and refuses connections, and checks that thousands
of messages and multi-megabyte files arrive exactly once.

### Relay

Nothing uses a relay unless you set one. To run your own:

```sh
cargo install --path crates/relay
dragline-relay --listen 0.0.0.0:47123 --token some-secret
```

Then add `relays = ["relay.example.org:47123#some-secret"]` to the computer's
`config.toml` and in the phone's settings.

## Security

- Every link is a Noise `XX` handshake (X25519, ChaCha20-Poly1305, BLAKE2s) between
  long-term device keys. Only paired keys are accepted; everything else is dropped
  before any application data is read.
- Pairing is a PAKE (SPAKE2) over the eight-digit code, bound to the handshake. A code
  works once; a wrong guess burns it. Someone watching the network learns nothing, and
  someone in the middle gets one guess in a hundred million.
- Relays and network broadcasts are untrusted. The relay cannot read or alter traffic.
- The computer's interface is served on `127.0.0.1` only, needs a token (handed over by `dragline open`),
  and checks `Host` and `Origin` so other web pages cannot talk to it.
- File access is limited to folders you list, with symlink escapes refused. By default
  the computer shares Downloads, Documents, Pictures, Music and Videos, not your home
  directory. Clipboard entries marked as secrets by password managers are not sent.
- The computer remembers the phone's conversation list, contacts and call log in memory
  only, to show them at once. What is written to the computer's disk: files you
  transfer, notification icons, and, in the Dragline window's own browser profile,
  contact photos and message attachments you have looked at (so they open at once
  the next time).
- Link previews are fetched by the computer, so the linked site sees the computer's
  address, as it would see the phone's. The fetch is refused for anything but public
  web addresses (never this machine, your network or your tailnet), reads only the
  page's title, description and picture, and can be switched off under Devices.
- The terminal is a shell as you: whoever holds the unlocked phone can do anything your
  account can. It is therefore off for every phone until you switch it on for that phone
  on the computer (Devices → Terminal); the phone cannot switch it on. Each terminal
  opened is announced by a notification on the computer, the Devices page shows how
  many are open, and switching it off closes them at once. A terminal nobody has used
  or kept on screen for 30 minutes is closed.
- Changing contacts has its own switch on both devices and its own Android permission,
  separate from reading them.
- Keys and the pairing list are stored with mode 0600 under `~/.config/dragline`.

Dragline has not had an independent security review.

## Command line

```
dragline status            who is connected, over what
dragline pair              show a pairing code
dragline open              open the web UI
dragline clip              send the clipboard now
dragline sms NUMBER TEXT   send a text message
dragline send FILE...      send files to the phone
dragline ls / get          list and fetch files from the phone
dragline link URL          open a web link on the phone
dragline ring [--stop]     make the phone ring
dragline usb               set up the USB rung (needs adb)
dragline waybar            JSON for a waybar custom module
```

Settings live in `~/.config/dragline/config.toml` and in the web UI.

## Limits, stated plainly

- **Desktop support is wlroots Wayland compositors** (sway, Hyprland, river, labwc …)
  for clipboard, input and screen capture, because those use the `wlr-data-control`,
  `wlr-virtual-pointer`, `virtual-keyboard` and `wlr-screencopy` protocols. On GNOME,
  KDE Plasma and X11 the rest (messages, calls, notifications, files, phone screen)
  works, those three do not yet. Windows and macOS are not supported.
- **Call audio stays on the phone.** Android does not let an app route a cellular
  call's audio over the network. Pair the phone as a Bluetooth headset source if you
  want the computer's microphone and speakers.
- **Sound from the phone** covers what apps play (media, games). Android excludes calls
  and apps that opt out, files this under the microphone permission (the microphone is
  never opened), and keeps playing on the phone's own speaker as well. The computer's
  sound is not sent to the phone.
- **A locked phone cannot be mirrored.** Android stops or blanks the capture; Dragline's
  window says so and offers to start again.
- **Sending MMS** (pictures, group replies) is not implemented; receiving is. Group
  chats (MMS and RCS) can be read; they are named after the people who have written in
  them recently, because Android does not give other apps a group's title or full
  member list.
- **RCS** messages show only as far as the phone's messaging app copies them into
  Android's shared message store. Google Messages does that on the phones tried, but
  the copy can lag behind the app.
- **One computer and one or more phones.** A phone can pair with several computers and
  a computer with several phones, each pair with its own switches, but the devices of
  a pair are always a computer and a phone: two computers or two phones cannot pair
  yet, and nothing is passed along from one paired device to another.
- Controlling the phone needs the accessibility permission, and screen sharing needs
  Android's consent prompt each time; both are Android rules.
- Developed and tested on Debian 13 with sway, a Pixel 10a and an Android 14 emulator. See
  [Testing status](#testing-status).

## Layout

```
crates/core      protocol, session, ladder, pairing, relay client, file service
crates/daemon    the `dragline` desktop daemon, CLI and web UI
crates/relay     the optional relay server
crates/android   JNI bridge used by the app
site/            the website (GitHub Pages)
packaging/deb    the Debian package
fastlane/        the app store listing
android/         the Android app (its terminal screen is xterm.js, MIT, in assets/term)
docs/PROTOCOL.md the messages the two sides exchange
```

## Testing status

In daily use between one Debian 13 (sway) computer and one Pixel 10a, over the local
network, Tailscale, USB tethering and the USB rung (`dragline usb`). What has been checked:

**Automated** (`cargo test`): pairing, wrong and reused codes, refusing unpaired keys,
6000 messages delivered exactly once and in order while links are cut every 350 ms, a
silently dead path noticed and replaced, relay fallback and climbing back to a direct
link, delivery to a peer that restarted, and 9.5 MB files surviving link loss both ways.

**By hand, Android 14 emulator against the daemon on sway**: pairing from the app;
SMS threads, call log and file listing requested from the computer; sending a file to
the phone; the phone's screen decoded in Chrome and tapped through; the computer's
screen decoded on the phone; typing on the computer from the phone's keyboard.

**By hand, emulator against a scripted desktop**: staying connected through Wi-Fi off,
all networks off, airplane mode and an app crash; clipboard both ways; notification
mirroring, dismissal and reply; receiving and sending SMS; answering and ending a call;
file download with checksum; share-sheet upload; ring.

**By hand, real phone**: MMS and RCS pictures (JPEG, PNG, and HEIC converted to JPEG)
fetched from the phone; group chats named from their members.

**By hand, emulator against the daemon**: the terminal: refused while switched off,
a login shell once switched on, Tab, arrows, Ctrl and Alt from the key row, a
full-screen program, 300 000 lines of output, and the shell ending the moment the
switch is turned off on the computer.

**Not yet exercised**: real hardware and its vendor battery managers, Doze without the
battery exemption, start at boot, the Quick Settings tile, Tailscale and relay paths
from the app, contact photos from a real phone (checked against a scripted
phone only), VP8 screen sharing, hardware keyboards and mice on the
phone, behaviour with permissions refused, password-manager clipboard hints, and
typing into the terminal through an on-screen keyboard's word suggestions. Expect rough edges there, and please report them.

## License

GNU General Public License v3.0. See [LICENSE](LICENSE).
