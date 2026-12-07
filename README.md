# lanbridge

Share one keyboard, mouse and clipboard between a Windows PC and a Mac on the
same network. No service, no driver, nothing that starts at boot: you open it
on each machine when you want it, and quitting it leaves nothing running.

> ⚠️ **Testing is still in progress. Use at your own risk.** This tool takes
> over a keyboard and mouse, and it is still being tested on real machines.
> Expect rough edges, and know how to get out: Ctrl+Alt+Shift+Esc
> (Control+Option+Shift+Esc on a Mac) brings input back, and quitting the
> app ends everything it does.

> **Status: preview.** The two machines find each other, pair, and share
> keyboard, mouse and clipboard (text and images) over an encrypted
> connection.
> The macOS side has had far less testing than the Windows side.

**Security:** this tool is built to control a computer, so read
[SECURITY.md](SECURITY.md). It starts with a short summary.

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
   networks only.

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

**Permissions and updates.** macOS ties the Accessibility and Input
Monitoring grants to who signed the app. Builds from this repository are all
signed with the same certificate (the project's own, not one from Apple), so
an update keeps its grants. Two cases still need them granted again:

- The first time you move from an older build, made before the builds were
  signed this way, to a current one.
- A build you compile yourself, which has no certificate behind it.

If the switches are already on but LanBridge still says "Not granted",
remove LanBridge from both lists with the minus button, then grant them
again.

## Using it

Only one copy of LanBridge runs at a time on a machine. If you open it while
it is already running, the new window says so and asks which to keep: the
one already running, or this one (the other is then closed for you).

1. Open LanBridge on both machines. Each should list the other under
   **Devices** within a few seconds.
2. On one machine choose **Show pairing code**. On the other, choose **Pair**
   next to the first machine and type the six digits.
3. They stay connected until you unpair or quit. Quitting LanBridge on
   either machine unpairs both, so the next time you open it nothing is
   connected: choose **Pair** next to the other machine, which is still
   remembered and needs no code.

If a machine does not appear, choose **Pair by address** and type the address
shown under **This device** on the other machine, for example
`192.168.1.20:51234`.

**Unpair** on either machine unpairs both, at once and without asking. The
connection drops and neither tries to reconnect. Each machine still
*remembers* the other: it stays in the list, marked **Available** while it
can be seen on the network, with two buttons.

- **Pair** pairs the two again with one click, from either machine. No code
  is needed, because the key from the first pairing is still on file.
- **Forget** deletes that key. The device then needs a code to pair again.

A remembered device is still a trusted one: anyone at either machine can
pair them again with that one click. Use **Forget** when you want it to
take the code again, for a machine you are giving away, for example.

### Sharing the keyboard and mouse

Once connected, the window shows two more panes. They stay in sync between
the machines, so you can set them on either one.

- **Keyboard and mouse belong to** picks the *controller*: the machine whose
  physical keyboard and mouse you are using.
- **Screen arrangement** shows the two screens. Drag the other machine to
  the left, right, top or bottom of this one to match your desk.

Then, on the controller, push the pointer off the edge the other screen sits
on. It appears on the other machine and the keyboard follows it. Push it
back across the same edge to return.

| | Windows keyboard | Mac keyboard |
|---|---|---|
| Switch machines without the mouse | Ctrl+Alt+Shift+Space | Control+Option+Shift+Space |
| Always bring input back to this machine | Ctrl+Alt+Shift+Esc | Control+Option+Shift+Esc |

Keys are sent by position, so each machine types with its own keyboard
layout. The Windows key acts as Command and Alt as Option, and the other way
round.

**Who has the keyboard and mouse.** The machine you are sitting at always
comes first:

- The machine being controlled keeps its own keyboard and mouse working the
  whole time. Move its own mouse or trackpad and control goes straight back
  to the other machine.
- The controller's keyboard and mouse go to the other machine only once that
  machine has confirmed it is acting on them. If it refuses, does not answer
  or disconnects, they come back by themselves within about a second.
- Ctrl+Alt+Shift+Esc always brings them back at once.
- Quitting LanBridge on either machine ends all of it. Nothing it does
  outlives the app, and it changes no setting on either machine.

Text you copy on one machine can be pasted on the other.

### Sharing the clipboard

While the two machines are connected, what you copy on one can be pasted on
the other. There is nothing to switch on.

- **Text**, up to 4 MB.
- **Images**: a screenshot taken to the clipboard, or a picture copied from
  a browser, an image editor or a document. Up to 32 MB as a PNG file, which
  covers a 4K screenshot; anything larger is quietly not sent. A large image
  takes a moment longer to arrive than text does.

Copied files (from Explorer or Finder) are not sent. If you copy something
that is both text and a picture, such as spreadsheet cells, the text is what
arrives.

## Updating

The **Updates** pane at the bottom of the window shows the build you are
running. **Check for update** asks GitHub whether a newer one exists. If
there is one, you choose:

- **Update and restart** downloads the new build, puts it where the running
  copy is, and reopens LanBridge. Nothing happens without that click, and
  no installer or background helper is involved.
  - Before it closes, LanBridge unpairs the other machine, so the new build
    starts with nothing connected. The machines stay remembered: choose
    **Pair** on either one afterwards.
  - On Windows the program file is replaced where it sits, under the name
    it already has, so the firewall rule you allowed still applies.
  - On macOS the app in Applications is replaced. It has to be running from
    Applications (not from the disk image), and macOS may ask whether
    LanBridge may update apps: allow it.
  - The previous copy is kept beside the new one, with `.old` added to its
    name, until the new one has started. Then it is deleted.
- **Download only** saves the new build to your Downloads folder and does
  nothing more. Quit LanBridge and put it in place of the old one yourself.

Both machines should run the same build. Checking at launch is off unless
you tick the box; with it off, the app never contacts the internet.

## What it leaves on your machine

Nothing that runs. The app is one ordinary user process, plus on Windows the
WebView2 helper processes that draw its window and exit with it. It installs
no service, driver, login item or scheduled task.

It does keep two small folders:

| | Windows | macOS |
|---|---|---|
| Device key, paired devices, port | `%APPDATA%\lanbridge` | `~/Library/Application Support/lanbridge` |
| Web view cache | `%LOCALAPPDATA%\io.github.heuristichiker.lanbridge` | Folders named `io.github.heuristichiker.lanbridge` under `~/Library/WebKit` and `~/Library/Caches` |

To remove lanbridge completely, delete the app and those folders.

## Known limits

- **Login screen, UAC prompts, elevated windows.** lanbridge runs as a normal
  user, so it cannot control the Windows login screen or UAC prompts. It can
  control windows running as administrator only if lanbridge itself is run as
  administrator.
- **Anti-cheat.** Do not run lanbridge while a game protected by Riot Vanguard
  (or similar) is running. Injected input is exactly what anti-cheat looks
  for. Quitting lanbridge is enough to be clean: it leaves no service, driver
  or hook behind.
- **The controller's pointer is hidden, not moved.** While you are working on
  the other machine, the controller's pointer waits, hidden, at the edge it
  left by. On a Mac it can stay visible if it was left over the Dock.
- **A Windows PC with no mouse plugged in shows no pointer.** Windows only
  draws the pointer when it finds a mouse, so on a PC that is controlled
  from the Mac and has none, the pointer moves and clicks unseen. The app
  says so when it happens. Plug any mouse into the PC, or turn on **Mouse
  keys** in Settings → Accessibility → Mouse; untick "Only use mouse keys
  when Num lock is on" there to keep the number pad typing digits. lanbridge
  does not change the setting for you.
- **Several monitors.** The edge that crosses over is the outer edge of the
  whole desktop on that side.
- **Caps Lock** pressed on a Windows keyboard does not toggle on the Mac.
- **No Apple or Microsoft signature.** See the first-launch steps above.
- **Same network.** Both machines must be on the same LAN. Guest Wi-Fi and
  some mesh systems isolate devices from each other, which blocks both
  discovery and connection. VPN addresses are not treated as local.

More in [SECURITY.md](SECURITY.md#13-known-limits).

## Building from source

Needs [Rust](https://rustup.rs) (stable) and, on Windows, the Visual Studio
C++ build tools. There is no Node, npm or other build step.

```sh
cargo test --workspace --exclude lanbridge     # protocol and networking tests
cargo build --release -p lanbridge             # the app: target/release/lanbridge(.exe)
```

On macOS, [`bundle-macos.sh`](.github/scripts/bundle-macos.sh) turns the
binaries into a signed `.app` inside a `.dmg`; the
[workflow](.github/workflows/macos.yml) shows the exact steps.

`cargo run -p lb-core --example headless -- --dir <folder>` runs everything
except the window and prints its state, which is useful for testing from a
terminal. `cargo run -p lb-net --example probe -- --dir <folder>` runs the
network service alone.

To work on the UI in a browser, serve the `app` folder with any static file
server and open `/ui/index.html?scene=linked`.

### Layout

| Path | What |
|---|---|
| `crates/lb-proto` | Wire format. No dependencies |
| `crates/lb-net` | Device identity, pairing, encrypted sessions, discovery. Cryptography crates only |
| `crates/lb-input` | Keyboard and mouse capture and injection, clipboard, macOS permission checks. No dependencies |
| `crates/lb-core` | Decides when input is captured, sent, replayed and handed back. No dependencies |
| `app/src-tauri` | The desktop shell (Tauri) |
| `app/ui` | The window: plain HTML, CSS and JavaScript, plus the fonts |

## Licence

MIT. Bundled fonts (IBM Plex Sans Condensed, Cormorant Upright) are under the
SIL Open Font License; their licence texts are in `app/ui/fonts`.
