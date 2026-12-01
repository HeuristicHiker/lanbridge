# lanbridge

Share one keyboard, mouse and clipboard between a Windows PC and a Mac on the
same network. No service, no driver, nothing that starts at boot: you open it
on each machine when you want it, and quitting it leaves nothing running.

> **Status: preview (milestone 1a).** The two machines find each other, pair
> and hold an encrypted connection. Keyboard, mouse and clipboard sharing are
> the next milestone and are **not active yet**.

## Download

The newest build of `main` is always here:

| Machine | File |
|---|---|
| Windows 10/11, 64-bit | [lanbridge-windows-x64.exe](https://github.com/HeuristicHiker/lanbridge/releases/latest/download/lanbridge-windows-x64.exe) |
| macOS 11 or later, Apple silicon and Intel | [lanbridge-macos-universal.dmg](https://github.com/HeuristicHiker/lanbridge/releases/latest/download/lanbridge-macos-universal.dmg) |

The app shows its build id at the bottom of the window. Both machines should
show the same one.

### First launch on Windows

There is no installer. Put the `.exe` anywhere and run it.

1. SmartScreen may say the publisher is unknown. Choose **More info**, then
   **Run anyway**.
2. Windows Firewall asks whether to allow it. Allow it on **private**
   networks. Without this the Mac cannot reach the PC, though the PC can still
   reach the Mac.

### First launch on macOS

The build is not signed with an Apple Developer ID, so macOS blocks the first
launch.

1. Open the `.dmg` and drag **LanBridge** into **Applications**. Do not run it
   from the disk image: macOS then runs it from a temporary location and the
   permissions below will not stick.
2. Open LanBridge. macOS says it cannot verify the app. Choose **Done**.
3. Open **System Settings → Privacy & Security**, scroll down to the message
   about LanBridge, and choose **Open Anyway**. Confirm with your password.
4. LanBridge shows its permissions screen. Grant **Accessibility** and
   **Input Monitoring**, and choose **Allow** when macOS asks about finding
   devices on your local network.

If you prefer the terminal, this replaces steps 2 and 3:

```sh
xattr -dr com.apple.quarantine /Applications/LanBridge.app
```

**After each update**, macOS may ask for Accessibility and Input Monitoring
again. It ties those grants to the app's signature, and an unsigned build has
a different one every time. If the switches are already on but LanBridge still
says "Not granted", remove LanBridge from both lists with the minus button,
then grant them again.

## Using it

1. Open LanBridge on both machines. Each should list the other under
   **Devices** within a few seconds.
2. On one machine choose **Show pairing code**. On the other, choose **Pair**
   next to the first machine and type the six digits.
3. From then on the two connect by themselves whenever both are open.

If a machine does not appear, choose **Pair by address** and type the address
shown under **This device** on the other machine, for example
`192.168.1.20:51234`.

## What it leaves on your machine

Nothing that runs. The app is one ordinary user process, plus on Windows the
WebView2 helper processes that draw its window and exit with it. It installs
no service, driver, login item or scheduled task.

It does keep two small folders of settings:

| | Windows | macOS |
|---|---|---|
| Device key, paired devices, port | `%APPDATA%\lanbridge` | `~/Library/Application Support/lanbridge` |
| Web view cache | `%LOCALAPPDATA%\io.github.heuristichiker.lanbridge` | `~/Library/WebKit/io.github.heuristichiker.lanbridge` and `~/Library/Caches/io.github.heuristichiker.lanbridge` |

To remove lanbridge completely, delete the app and those folders.

## Security

This channel will carry every keystroke, so:

- **Pairing.** The six digit code drives SPAKE2, a password-authenticated key
  exchange: someone on your network gets one guess per attempt and learns
  nothing they can test offline. A wrong guess replaces the code, and five
  wrong guesses close pairing. Pairing exchanges each device's long-term
  public key.
- **Sessions.** Every connection is a `Noise_KK` handshake (X25519,
  ChaCha20-Poly1305, BLAKE2s). Both sides must hold the key the other paired
  with, and each session gets fresh keys. A device that is not paired is
  disconnected before anything it sends is processed.
- **Nothing machine-specific is in this repository.** Each machine picks a
  random port on first run and keeps it, with its device key and paired
  devices, in the settings folder above.
- **Not hidden:** that two machines are running lanbridge, their names, and
  the timing of packets. Someone watching your network cannot read
  keystrokes, but can see when you are typing.

The wire format is documented at the top of
[`crates/lb-proto/src/lib.rs`](crates/lb-proto/src/lib.rs), pairing in
[`pairing.rs`](crates/lb-net/src/pairing.rs) and sessions in
[`session.rs`](crates/lb-net/src/session.rs).

### Dependencies

Third-party code is a risk for a tool like this, so versions are pinned:
`Cargo.lock` and `package-lock.json` are committed, CI refuses to build with
anything else, npm install scripts are disabled, and GitHub Actions are pinned
to exact commits. Reducing the number of dependencies is ongoing work.

## Known limits

- **Login screen, UAC prompts, elevated windows.** lanbridge runs as a normal
  user, so it cannot control the Windows login screen or UAC prompts. It can
  control windows running as administrator only if lanbridge itself is run as
  administrator.
- **Anti-cheat.** Do not run lanbridge while a game protected by Riot Vanguard
  (or similar) is running. Injected input is exactly what anti-cheat looks
  for. Quitting lanbridge is enough to be clean: it leaves no service, driver
  or hook behind.
- **Unsigned builds.** See the first-launch steps above.
- **Same network.** Both machines must be on the same LAN. Guest Wi-Fi and
  some mesh systems isolate devices from each other, which blocks both
  discovery and connection.

## Building from source

Needs [Rust](https://rustup.rs) (stable), Node.js 20 or later, and on Windows
the Visual Studio C++ build tools.

```sh
cd app
npm ci --ignore-scripts
npx tauri build --no-bundle        # Windows: target/release/lanbridge.exe
npx tauri build                    # macOS: target/release/bundle/dmg/
```

Tests for the protocol and networking crates:

```sh
cargo test --workspace --exclude lanbridge
```

`cargo run -p lb-net --example probe -- --dir <folder>` runs the network
service without the UI and prints its state, which is useful for checking
discovery between two machines.

### Layout

| Path | What |
|---|---|
| `crates/lb-proto` | Wire format |
| `crates/lb-net` | Device identity, pairing, encrypted sessions, discovery |
| `crates/lb-input` | macOS permission checks; input capture and injection next |
| `app` | The desktop app (Tauri shell and UI) |

## Licence

MIT. Bundled fonts (IBM Plex Sans Condensed, Cormorant Upright) are under the
SIL Open Font License.
