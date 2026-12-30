<div align="center">
  <img src="src-tauri/icons/icon-1024.png" alt="OpenDesk" width="128" height="128" />

  # OpenDesk

  Control your Linak standing desk from the menu bar.

  [![CI](https://github.com/erenkan/opendesk/actions/workflows/ci.yml/badge.svg)](https://github.com/erenkan/opendesk/actions/workflows/ci.yml)
  [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
</div>

- Move to a saved height with one click (up to six presets)
- Hold the arrows to move the desk by hand
- See the live height in cm or inches
- Get a reminder to change position every 1–240 minutes

## Install

[Download the latest release](https://github.com/erenkan/opendesk/releases/latest)
for macOS 11+ (Apple Silicon or Intel) or Linux. The macOS build is signed and
notarized. To update, open **Settings → Check for updates**.

Allow Bluetooth when macOS asks, then click **BLE** at the bottom of the panel
and pick your desk. If the list stays empty, check **System Settings → Privacy &
Security → Bluetooth**.

Linux needs BlueZ 5.50+ and your user in the `bluetooth` group. GNOME also needs
the AppIndicator extension to show the tray icon.

## Supported desks

| Desk                                | Status                       |
|-------------------------------------|------------------------------|
| Linak DPG1C                         | Works                        |
| IKEA Idåsen                         | Works                        |
| Other Linak desks                   | Should work, not tested      |
| Jiecang, FlexiSpot, Uplift, Desky   | Not supported, PRs welcome   |

Heights assume a desk that goes down to 68 cm. If yours has a different lowest
point, the readout is off by the difference.

## Development

You need Rust 1.92+, Node 20.19+ or 22.12+, pnpm 10 and the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/).

```bash
pnpm install
pnpm tauri dev      # hot reload
pnpm app:rebuild    # macOS: build and open the real .app (needs Xcode)
pnpm app:logs       # follow the log file
```

If `tauri dev` crashes at launch on macOS 26 or later
([tao#1171](https://github.com/tauri-apps/tao/issues/1171)), use
`pnpm app:rebuild`.

To add a desk brand, open a
[new desk issue](https://github.com/erenkan/opendesk/issues/new/choose) with the
Bluetooth protocol details. The code goes in a module next to
[`linak.rs`](src-tauri/src/ble/linak.rs), and `find_desk` in
[`manager.rs`](src-tauri/src/ble/manager.rs) has to recognize the desk.

## License

[MIT](LICENSE)
