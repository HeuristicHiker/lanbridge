# Security

lanbridge exists to let one machine type and move the mouse on another. This
page says what protects that, what does not, and what you are trusting when
you run it.

## TL;DR

- ⚠️ **Testing is still in progress. Use at your own risk.**
- **Status.** Preview. Keyboard, mouse and clipboard sharing (text and
  images) work.
  Nothing here has had an outside security audit.
- **Treat pairing like handing over your keyboard.** A paired device that
  is set as the controller can do anything you can do at this machine's
  keyboard. Pair only your own machines.
- **What you copy is shared.** While two machines are connected, text and
  images you copy on one are sent to the other's clipboard, passwords and
  screenshots included.
- **Local network only.** No account, no relay server, no telemetry. The
  app ignores anything that does not come from a local-network address.
- **The one exception is the updater,** which contacts github.com only when
  you press a button or have switched on checking at launch (off by
  default). Checking never installs anything. **Update and restart**
  replaces the app with the build in this repository's release and reopens
  it, on your click only.
- **Pairing** needs a six digit code read off the other screen. An attacker
  on your network gets one guess per attempt, each wrong guess changes the
  code, and five wrong guesses close pairing.
- **Everything between paired machines is encrypted** and both ends prove who
  they are on every connection. A device that is not paired is disconnected
  before anything it sends is processed.
- **Nothing runs when it is closed.** No service, driver, login item or
  scheduled task. Quitting ends every thread and closes every port.
- **The device key is a file in your user profile, not encrypted.** Any
  program running as you can read it. lanbridge does not defend against
  malware already on your machine.
- **Dependencies.** The core uses third-party code for cryptography only.
  The window is still drawn by Tauri (about 210 more crates on Windows),
  which is planned to be replaced. Every version is pinned with a checksum;
  none of it has been audited line by line.
- **Builds carry no Apple or Microsoft signature** and are made by GitHub
  Actions from this repository. If you do not want to trust that, build
  from source.
- **Use it only on networks you trust,** and allow it through the Windows
  firewall on *private* networks only.

The rest of this page is the detail behind each point.

## Contents

1. [What the app can do](#1-what-the-app-can-do)
2. [Who it defends against](#2-who-it-defends-against)
3. [Network exposure](#3-network-exposure)
4. [Pairing](#4-pairing)
5. [Sessions](#5-sessions)
6. [Discovery](#6-discovery)
7. [What is stored on disk](#7-what-is-stored-on-disk)
8. [Process and privileges](#8-process-and-privileges)
9. [The window](#9-the-window)
10. [Dependencies and supply chain](#10-dependencies-and-supply-chain)
11. [Builds and distribution](#11-builds-and-distribution)
12. [Updates](#12-updates)
13. [Known limits](#13-known-limits)
14. [Reporting a problem](#14-reporting-a-problem)

## 1. What the app can do

| | This build | Planned |
|---|---|---|
| Find other lanbridge devices on the LAN | Yes | |
| Pair, and hold an encrypted connection | Yes | |
| Read keyboard and mouse input on the controlling machine | Yes | |
| Inject keyboard and mouse input on the controlled machine | Yes | |
| Read and set the clipboard: text and images | Yes | |
| Copied files, file transfer, shared folders | No | Later milestones |

Each row that says "planned" widens what a paired device can do to the other
machine. This page will be updated as each one lands.

**Input.** One machine at a time is the *controller*: the one whose physical
keyboard and mouse are in use. You choose which in the window, on either
machine.

- The controlled machine accepts input from the controller only, only while
  the two are connected, and only between the controller's pointer crossing
  onto its screen and leaving again. It installs no hooks.
- The controller reads its own keyboard only while its pointer is on the
  other machine's screen. On Windows the keyboard is not hooked at all
  outside that time. On macOS the event tap also sees key presses while
  watching the screen edge, to recognise the two hotkeys, and passes them
  through untouched.
- Captured keys are sent to the paired machine and nowhere else. Nothing is
  logged or stored. (Starting the app with `LANBRIDGE_TRACE` set in the
  environment prints the control decisions it makes, for finding faults:
  kinds of event with times, never which key, where the pointer is, or
  anything from the clipboard, and never to disk.)
- The controller's own pointer is hidden while it is on the other machine's
  screen, and comes back when control returns or the app ends, however it
  ends. On Windows this is a window of a few pixels under the pointer, all
  but transparent, that exists only for that time. On macOS it needs one
  undocumented system call, the same one Synergy and its descendants use,
  because macOS otherwise lets only the frontmost app hide the pointer. It
  is looked up when needed, so a macOS version without it leaves the pointer
  visible and changes nothing else.
- Ctrl+Alt+Shift+Esc (Control+Option+Shift+Esc on a Mac) always brings input
  back to the machine you are sitting at. It is handled inside the hook
  itself, so it works even if the rest of the app has stopped responding.
  Input also comes back by itself if the other machine stops answering for
  1.5 seconds.

**Keeping both machines usable.** Sharing input means one machine's
keyboard and mouse are, for a while, not its own. These rules bound that,
and each holds whatever the other machine, the network or the rest of this
app does.

- **The machine being controlled is never blocked.** Nothing is hooked or
  intercepted there. Replayed input is added beside its own keyboard and
  mouse, which keep working throughout.
- **Its own mouse wins.** While being controlled, the app notices the
  pointer moving when it replayed nothing (by reading the pointer's
  position, not by watching input), hands control back to the controller,
  and lets go of every replayed key and button. It takes up to about a
  second after the remote side stops moving, and a movement of 20 points.
- **The controller sends nothing until it is told it is welcome.** Crossing
  the edge asks the other machine to take input; that machine answers that
  it has, or that it cannot (on a Mac without the Accessibility permission,
  for example). With no answer in 0.7 seconds, or a refusal, the keyboard
  and mouse stay with the controller and the window says why. Both
  machines must run a build that has this rule; an older build never
  answers, so control is declined.
- **A disconnect ends control at once.** The moment the connection is gone
  on either side, the controller's keyboard and mouse are its own again and
  the controlled machine releases whatever was held. Nothing is queued for
  later, and reconnecting does not resume control: the pointer has to be
  pushed across the edge again.
- **The hooks cannot outlive the logic.** The code that intercepts the
  controller's input runs on its own thread. It lets go by itself if the
  rest of the app has not told it "still here" for two seconds, so a stall
  anywhere else cannot leave the keyboard and mouse captured.
- **On macOS the intercept never makes the system wait.** macOS hands each
  key press and click to the app and waits for it. The app's side of that
  never waits for a lock or calls back into the window server beyond
  detaching the pointer. If macOS switches the intercept off for slowness
  three times within thirty seconds, it is left off and the window says so,
  rather than switched back on to stall input again. It is not started at
  all unless both permissions are granted at that moment.
- **Quitting unpairs.** Closing the app unpairs every device, on both
  machines, before it exits. The next time it is opened nothing connects
  until someone chooses **Pair**; a machine that is switched on with
  LanBridge left open cannot be reached by one that was quit and reopened
  later without that click. If the app is killed, or the machine loses
  power, there is no chance to do this, and the two reconnect by
  themselves when both are next open.
- **Quitting always ends the process.** The first thing done on quitting is
  to give the keyboard, mouse and pointer back, without waiting for
  anything. The orderly shutdown that follows is given three seconds, after
  which the process exits regardless.
- **No setting is changed on either machine**, and none is meant to be
  changed by accident. A held Shift, Ctrl, Alt or Windows key repeats many
  times a second on Windows; it is sent as one press, because macOS and
  Windows both read a run of quick modifier presses as a request to switch
  on features such as Sticky Keys. Keys are replayed as ordinary key
  presses; nothing is remapped and no keyboard preference is written.

What this does not cover: the controlled machine cannot tell its own
*keyboard* from replayed keys without watching all keyboard input, which it
deliberately does not do, so typing on it does not take control back; only
its mouse does. Its keyboard works all the same.

**Clipboard.** While connected, each machine checks its clipboard a few
times a second and sends what was newly copied to the other, which puts it
on its own clipboard: text up to 4 MB, or an image up to 32 MB. This is
automatic and cannot be turned off yet. It includes anything you copy from
a password manager, and any screenshot you take to the clipboard. What was
on the clipboard before the machines connected is not sent.

Images travel as PNG files, and the app contains no image code of its own:

- Converting to and from PNG is done by the operating system's image
  library (GDI+ on Windows, AppKit on macOS). So an image arriving from the
  paired machine is decoded by that library, on Windows as soon as it
  arrives and on macOS when you paste it. A flaw in the system's PNG decoder
  would therefore be reachable by a paired device. It is not reachable by
  anyone else: only an authenticated, paired device can send anything.
- Before the system library sees the bytes, the app checks only that they
  are framed as a PNG file. Anything else is dropped, so no other image
  format's decoder is reachable this way.
- On Windows an arriving image is also offered as an uncompressed bitmap,
  because that is what most Windows programs paste. A PNG can describe a
  picture far larger than its file, so above 40 million pixels the bitmap is
  left out and only the PNG is offered.

## 2. Who it defends against

**In scope**

- Someone on the same network who can watch, replay, change or inject
  traffic, or run their own copy of lanbridge. They must not be able to pair
  without the code, read or alter a session, or impersonate a paired device.
- Anything on the internet. It must not be able to talk to the app at all.

**Out of scope**

- **Malware or another person using your account.** Any program running as
  you can already read your keystrokes, inject input and read lanbridge's
  key file. lanbridge adds nothing an attacker in that position lacks.
- **A paired device that has been compromised.** Pairing is full trust.
- **Someone with physical access** to an unlocked machine.
- **Flaws in the operating system, WebView2 or WebKit.**

## 3. Network exposure

While the app is open it holds three sockets. Apart from the update check
described in [section 12](#12-updates), it makes no other connections and
nothing goes to the internet.

| Port | Protocol | Purpose | Who can reach it |
|---|---|---|---|
| Random, chosen on first run, kept in `settings.conf` | TCP, all interfaces | Pairing and sessions | Anything that can reach the machine; only local-network sources are answered |
| 47600 | UDP, all interfaces | Hearing discovery broadcasts | Same |
| Random, new each run | UDP, main LAN interface | Sending discovery broadcasts and hearing the replies | Same |

What an unauthenticated sender can make the app do:

- **TCP.** Read 5 bytes. If they are not a valid preamble, or the source is
  not a local-network address (loopback, 10/8, 172.16/12, 192.168/16,
  169.254/16), the connection is closed. Otherwise:
  - *Pairing request:* dropped at once unless a pairing code is on screen.
    If one is, the app runs one SPAKE2 step and reads one Noise message,
    which fails without the code.
  - *Session request:* reads a 32 byte public key. If it is not a paired
    key, the connection is closed without a reply. If it is, one Noise
    message is read, which fails unless the sender holds the matching
    private key.
  - *"Show your window" request:* accepted only from the same machine. It
    brings the window forward and does nothing else.
  - *"Quit" request:* accepted only from the same machine. It closes the
    app exactly as closing its window does. A second launch sends it when
    you choose to use the new copy instead of the one already running. Any
    program running as you could already end the app, so this hands out
    nothing new.
  - Every handshake has an 8 second deadline, and no message can be larger
    than 65,535 bytes.
- **UDP.** Parse one fixed-layout packet of at most about 110 bytes and
  possibly send one packet of the same size back to the sender, at most once
  per second per sender. It cannot be used to amplify traffic.

**On networks you do not control** (hotel, café, conference), other people's
machines are "local network" too. They still cannot pair or connect, but
they can see that you run lanbridge and can send it packets. Prefer not to
run it there. On Windows, allow it through the firewall for *private*
networks only, so it is unreachable when Windows classes the network as
public.

VPN and overlay networks (for example Tailscale's 100.64/10 range) are not
treated as local, so lanbridge does not work across them.

## 4. Pairing

Pairing is how two devices learn each other's long-term public key. It is
open only while a code is on screen: two minutes, or until used or closed.

The code is six digits, about 20 bits. That is far too little to use as a
key, so it is never used as one. Instead:

1. Both sides run **SPAKE2** (a password-authenticated key exchange) with
   the code as the password. This gives them a strong shared key only if
   they used the same code. Someone who records the exchange learns nothing
   they can test guesses against offline, and someone who takes part in it
   gets exactly one guess.
2. That shared key becomes the pre-shared key of a **`Noise_XXpsk0`**
   handshake (X25519, ChaCha20-Poly1305, BLAKE2s). The handshake carries
   each device's public key and name, encrypted. Its first message is
   already keyed by the code, so a wrong guess fails before the device
   showing the code has revealed anything.
3. The device showing the code saves the other's key, then confirms. The
   other device saves only after that confirmation.

Limits on guessing: a failed attempt replaces the code on screen and shows a
notice. Five failures close pairing. An attacker who keeps trying has, at
best, five one-in-a-million chances per time you open pairing, and you see a
notice each time.

Someone in the middle of the connection (for example by answering discovery
with their own address) cannot pair as either side without the code, for the
same reason.

The code is generated from the operating system's random source.

**Unpairing and remembered devices.** There are two ways to end a pairing,
and they differ in what they do to trust.

- **Unpair** stops the two machines connecting, at once and on both: the
  machine where it is pressed tells the other, which unpairs too, and
  neither dials the other again. A machine that was switched off at the
  time is told the next time it tries to connect, and is not let in. Each
  machine keeps the other's key and shows it as *remembered*.
- **Pair** on a remembered device pairs the two again without a code. The
  machine where it is pressed connects and says, as its very first message,
  that its user asked for this; the other machine lets a remembered device
  in on that message and no other. So an unpaired machine never reconnects
  by itself, but a person at either machine can reconnect them with one
  click.
- **Forget** deletes the other machine's key. From then on it is a stranger:
  it cannot connect, and pairing needs a code again.

What follows from that: **unpairing is a switch, not a revocation.** A
remembered device is trusted exactly as before, and whoever can use either
machine can pair them again without the code. That is the point of
remembering. If you no longer trust a machine, or the person who has it,
use **Forget** on the machine you keep.

Code: [`crates/lb-net/src/pairing.rs`](crates/lb-net/src/pairing.rs).

## 5. Sessions

Every connection between paired devices starts with a **`Noise_KK`**
handshake (X25519, ChaCha20-Poly1305, BLAKE2s):

- **Both ends are authenticated.** Each side must hold the private key that
  matches the public key the other paired with.
- **Each session has fresh keys.** Recording traffic and later stealing a
  device key does not decrypt past sessions.
- **Replayed, dropped or reordered messages end the session.** Each
  direction counts its messages and uses the count as the encryption nonce.
- The dialling device sends its public key in the clear first, so the other
  knows which paired device to expect. That is an identifier, not a secret.

A peer that is silent for 1.5 seconds is treated as gone and the connection
is dropped.

Code: [`crates/lb-net/src/session.rs`](crates/lb-net/src/session.rs). Wire
format: [`crates/lb-proto/src/lib.rs`](crates/lb-proto/src/lib.rs).

## 6. Discovery

Each device broadcasts a small packet on the LAN every five seconds, and
answers the ones it hears. The packet holds the device's name, operating
system, public key and TCP port.

- **It is not authenticated and does not need to be.** The most a forged
  packet can do is make a device try to connect somewhere, and the session
  handshake there only succeeds for a device holding a paired key. A forged
  packet can delay a connection; it cannot hijack one.
- **The address a device is reached at** is taken from where its packet
  actually came from, not from anything written in it.
- **It is visible.** Anyone on the same network can see that a machine runs
  lanbridge, and its name.

Code: [`crates/lb-net/src/discovery.rs`](crates/lb-net/src/discovery.rs).

## 7. What is stored on disk

Everything machine-specific lives in the per-user settings folder
(`%APPDATA%\lanbridge` on Windows, `~/Library/Application Support/lanbridge`
on macOS). Nothing machine-specific is in this repository.

| File | Contents | Sensitive? |
|---|---|---|
| `identity.key` | This device's private and public key | **Yes.** Not encrypted. Readable by you (and by anything running as you). On macOS it is created with owner-only permissions; on Windows it relies on your profile folder's permissions. |
| `settings.conf` | Listening port; for each paired or remembered device its public key, name, last address and whether it is paired now | Low. Public keys are not secret. |
| `lanbridge.lock` | Empty. Held open while the app runs, so a second launch knows a copy is already running | No |

The web view also keeps a cache folder
(`%LOCALAPPDATA%\io.github.heuristichiker.lanbridge` on Windows). It holds no
keys.

Someone who copies `identity.key` can impersonate this device to the devices
it is paired with or remembered by. If you think that has happened: choose
**Forget** on the other machine, delete `identity.key` here, and pair again.

## 8. Process and privileges

- One ordinary user process. It never asks for administrator rights and
  installs no service, driver, login item, scheduled task or autostart
  entry. On Windows there is no installer, so nothing is written to the
  registry.
- On Windows, the WebView2 runtime starts helper processes to draw the
  window. They are children of the app and exit with it. This has been
  checked: after closing the window, no lanbridge or helper process is left
  and both ports are closed.
- The keyboard and mouse hooks (Windows low-level hooks, a macOS event tap)
  live inside this process. The operating system removes them when the
  process ends, however it ends. This has been checked on Windows.
- Input this app injects is marked, and its own hooks ignore anything
  carrying the mark, so the two halves cannot feed each other.
- The release build aborts on any internal error rather than trying to
  continue in an unknown state.

## 9. The window

The interface is plain HTML, CSS and JavaScript shown in the system web view
(WebView2 on Windows, WKWebView on macOS).

- All of it is embedded in the executable. Nothing is loaded from the
  network, including fonts.
- The content security policy allows scripts, styles and fonts from the app
  itself only: no inline scripts, no `eval`, no remote origins.
- The page can call twenty-two commands in the app (read state, start or
  cancel pairing, pair, connect, unpair, pair again, forget, set role, set
  the screen arrangement, five for updates, three for the macOS permission
  screen, one that says whether the app is running as administrator, and
  three for a second launch: what kind of launch this is, use the copy
  already running, or close it and start this one)
  and subscribe to the state updates the app pushes.
  Everything else in Tauri's built-in API is switched off, and the page has
  no file, shell or general network access.
- Device names come from other machines. They are stripped of control
  characters on arrival, escaped when handed to the page, and placed on the
  page as text, never as HTML.
- On Windows, WebView2 is a Microsoft component with its own behaviour (for
  example it may contact Microsoft services). lanbridge does not control
  that.

## 10. Dependencies and supply chain

A dependency that turns malicious would run with everything lanbridge can
do, so the aim is to have as few as possible.

**Core** (networking, pairing, sessions, discovery, settings): three direct
dependencies, all cryptography.

| Crate | Used for |
|---|---|
| `snow` | The Noise handshakes and transport encryption |
| `spake2` | The pairing key exchange |
| `getrandom` | The operating system's random source |

Together they bring in 35 crates, all of them cryptographic primitives from
the RustCrypto and dalek projects or small helpers those need. Sockets,
threads, discovery, the settings file and JSON output are written against
the Rust standard library.

**Updates:** no dependencies; the transfer is done by the operating
system's own `curl`.

**Input and clipboard:** no dependencies. Clipboard images are converted
by the operating system's own image library. The Windows and macOS calls for
hooks, injection and the clipboard are declared by hand in
[`crates/lb-input`](crates/lb-input/src), rather than through binding
crates. That code is necessarily `unsafe`; each use is commented with why
it is sound.

**Window:** Tauri, which draws the window and connects it to the core. It
brings about 210 further crates on Windows. This is the large remaining
piece and is planned to be replaced with a small hand-written web view host
once milestone 1 works.

**JavaScript:** none. There is no npm, no bundler and no JavaScript library;
the UI is three files in [`app/ui`](app/ui). The two fonts are files in the
repository under the SIL Open Font License.

**How versions are controlled**

- `Cargo.lock` is committed and pins every crate to an exact version and
  checksum. CI builds with `--locked` and fails rather than use anything
  else. A hijacked new release of a dependency cannot reach a build unless
  someone deliberately updates the lock file.
- GitHub Actions used by the workflows are pinned to exact commits, not
  tags.
- The job that publishes a release is separate from the job that compiles,
  so the token that can write to the repository never runs alongside build
  scripts. Pull requests from forks get a read-only token and publish
  nothing.

**What this does not give you:** pinned is not audited. Nobody has read all
of this third-party code for lanbridge's sake.

## 11. Builds and distribution

- The downloads in the rolling "latest" release are built by GitHub Actions
  from the `main` branch. The app shows the commit it was built from at the
  bottom of the window.
- They are **not signed** with a Windows code-signing certificate or an
  Apple Developer ID, which is why SmartScreen and Gatekeeper warn on first
  launch. The warning cannot tell you whether the file is the one this
  repository built.
- The macOS build **is signed with this project's own self-signed
  certificate.** Nobody vouches for that certificate, so it does not make
  Gatekeeper trust the app and proves nothing to someone downloading it for
  the first time. It does two things:
  - Every build has the same signer, so macOS treats an update as the same
    app and keeps its Accessibility and Input Monitoring grants.
  - The in-app updater refuses a build that is not signed by the same
    certificate as the copy that is running (see below).

  The certificate's SHA-1 fingerprint is
  `B35C58D39AD2982A48C1EE719B37679A50AE9E39`. You can see who signed a copy
  with `codesign -d -r- /Applications/LanBridge.app`.
- The certificate's private key exists only as a secret in this GitHub
  repository. The workflow is split so that the job holding it runs nothing
  but this repository's bundling script and tools that ship with macOS; the
  job that compiles the code and its dependencies never sees it. Anyone who
  could change the workflow on `main`, or the repository's secrets, could
  sign with it. A build signed with it inherits, on a Mac that already
  granted them, the permissions to watch and inject input, without macOS
  asking again. That is the cost of not being asked after every update.
- A build from source, or from a fork, has no access to the certificate and
  gets an ad-hoc signature, which Apple silicon needs to run code at all.
- Builds are not reproducible bit for bit, so a download cannot be checked
  against a local build by comparing hashes.
- If you would rather not trust the hosted build, build it yourself; the
  README has the two commands.

## 12. Updates

The app can tell you a newer build exists, fetch it, and put it in place.
Nothing is installed without a click, and nothing checks in the background.

- **When it runs.** Only when you press **Check for update**, **Update and
  restart** or **Download only**, or at launch if you have ticked "Check
  each time LanBridge opens". That box is off by default, so an untouched
  install never contacts the internet. A check at launch only reports; it
  never installs.
- **What it contacts.** `github.com` and the host GitHub redirects release
  downloads to, over HTTPS only. A check fetches a 41 byte file naming the
  commit the release was built from; a download fetches the app. GitHub
  sees your IP address and that something requested those files. Nothing
  about you or your machines is sent.
- **How.** By running the `curl` that ships with Windows and macOS, by its
  full system path, restricted to HTTPS including after redirects. This
  keeps a TLS implementation out of the app and uses the operating system's
  certificate store.
- **Download only.** The new build is saved to your Downloads folder under
  a name that includes its build id, for example
  `lanbridge-windows-x64-29fbc8b.exe`. The app does not open, run or
  install it.
- **Update and restart unpairs first.** Once the new build is in place and
  before the running copy closes, every paired device is unpaired, on both
  machines. A build you have not run before therefore never starts already
  connected to another machine: nothing can send it input, or receive
  yours, until you choose **Pair** again. The devices stay remembered, so
  that needs no code.
- **Update and restart.** The new build is downloaded next to the running
  copy and swapped with it by renaming: the running copy becomes
  `<name>.old`, the new one takes its name. LanBridge then closes its
  network port, opens the new copy and quits. The new copy deletes the
  `.old` one when it starts. There is no installer, no elevation, no helper
  process and nothing scheduled. On macOS the new app is copied out of the
  downloaded disk image, which is mounted out of sight and then discarded;
  the system tools `hdiutil`, `codesign`, `ditto` and `open` are run by
  their full paths.
- **What is verified, on macOS.** The new app's signature must be intact,
  and it must be signed by the same certificate as the running copy:
  precisely, it must satisfy the running copy's "designated requirement",
  the rule macOS itself uses to decide whether two builds are the same app.
  A build that fails either check is not installed. A copy built from
  source has no certificate to compare against, so only the first check
  applies to it.
- **What is verified, on Windows.** Only that the download is a whole
  Windows program rather than, say, an error page. Windows builds are
  unsigned, so there is nothing to check a signer against.
- **What that amounts to.** An update is as trustworthy as this
  repository's release. If the GitHub account or its build workflow were
  compromised, "Update and restart" would install and run the compromised
  build on your click, where a manual download would at least leave you to
  open it. On macOS the attacker would additionally need the signing
  secret, which the same compromise is likely to give them. If that is not
  a trade you want, use **Download only**, or build from source.
- **A side effect.** Files fetched this way do not carry the "downloaded
  from the internet" mark that browsers add, so Windows SmartScreen and
  macOS Gatekeeper do not show their first-launch warning for them.

Code: [`crates/lb-core/src/update.rs`](crates/lb-core/src/update.rs).

## 13. Known limits

- **Timing is visible.** Encryption hides what is typed, not when. Someone
  watching the network can see the rhythm of activity.
- **A paired device is fully trusted.** There is no per-device permission
  such as "clipboard only", and clipboard sharing cannot yet be switched
  off separately.
- **Other programs' synthetic input is forwarded too.** While the controller
  is capturing, input generated by other software on it (macro tools,
  remote-desktop software) is treated like the user's and sent across.
- **Anti-cheat.** Do not run lanbridge while a game protected by Riot
  Vanguard or similar is running. Injected input is what anti-cheat looks
  for. Quitting lanbridge is enough to be clean.
- **Login screen, UAC, elevated windows.** As a normal user process it
  cannot control the Windows login screen or UAC prompts, and can control
  administrator windows only if lanbridge itself runs as administrator.
- **No protection for the key at rest,** as described in section 7.
- **No audit.** The protocol uses standard, well-studied building blocks,
  but how they are put together here has only been reviewed by its author
  and tested by the suite in this repository.

## 14. Reporting a problem

Open an issue on this repository. If the details should not be public yet,
say so in the issue and leave them out, and a private way to share them will
be arranged.
