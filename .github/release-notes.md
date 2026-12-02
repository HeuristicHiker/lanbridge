⚠️ **Testing is still in progress. Use at your own risk.** This tool takes
over a keyboard and mouse and is still being tested on real machines.

The newest build of `main`, replaced on every push. The app shows its build
id at the bottom of the window; both machines should show the same one.

| Machine | File |
|---|---|
| Windows 10/11, 64-bit | `lanbridge-windows-x64.exe` |
| macOS 11 or later, Apple silicon and Intel | `lanbridge-macos-universal.dmg` |

**Windows:** run the `.exe`; there is no installer. SmartScreen may warn that
the publisher is unknown: choose "More info", then "Run anyway". Allow it
through the firewall on private networks when Windows asks.

**macOS:** open the `.dmg` and drag LanBridge to Applications before running
it. The build is not signed with an Apple Developer ID, so the first launch is
blocked: open System Settings, go to Privacy & Security, scroll down and
choose "Open Anyway". Full steps are in the
[README](https://github.com/HeuristicHiker/lanbridge#first-launch-on-macos).

Later builds can be fetched from inside the app: see "Updates" at the bottom
of its window.

These builds are previews with no Apple or Microsoft signature. Read
[SECURITY.md](https://github.com/HeuristicHiker/lanbridge/blob/main/SECURITY.md)
before relying on them.
