# OpenKodo Quota

Windows notification-area app that tracks your OpenKodo quota. It shows the three limits (5-hour window, week, plan month) in a ring icon, a detail panel and Windows notifications.

It is written in Rust with the [Rune](https://github.com/anomalyco/rune) UI framework and the [anytaskbar](https://github.com/vasilvestre/anytaskbar) taskbar widget crate. The tray app, panel and script layout follow [opencode-go-quota](https://github.com/vasilvestre/opencode-go-quota).

## Features

- Tray icon drawn as a coloured ring: green below the alert threshold, orange above it, red at the limit or when a quota window is blocked. A badge in the middle shows which window it is: `5H`, `S`/`W` (week) or `M` (month).
- **Taskbar widget** (like TraySense): a small transparent readout on the taskbar, left of the icons, showing `Kodo  5H 38 %  W 73 %  M 71 %` in plain text and updating with the quota. It passes clicks through, stays above the taskbar, follows the chosen screen and adapts the text colour to the light or dark taskbar theme. It hides itself when the taskbar disappears (a fullscreen game or video) and comes back as soon as the taskbar returns. Enabled by default; you turn it on or off from the right-click menu or the Settings page.
- Choice of the shown windows ("Shown windows"): 5-hour window, Week, Month, one or several. The tray icon shows the fullest checked window and its badge. The widget drops noisy windows: a full window hides the shorter windows and shows the time until reset instead of 100 %. Longer windows stay visible, and a 0 % window stays when no window is full. You change it in the right-click menu and in the Settings page.
- Tooltip with the three used percentages.
- Panel on a click on the icon: three gauges (ring, percentage, time before reset, sparkline), 24 h / 7 d history.
- Settings page (button at the top right): theme System / Light / Dark, panel opacity (100, 90, 80 or 70 %), horizontal and vertical position (left, centre, right, top, bottom), choice of the screen when several are connected. The position applies at once and is kept for the next opening.
- Right-click menu on the icon: the three live gauges (remaining percentage and reset time), Open panel, Refresh, check boxes Windows alerts and Launch at login, submenus Theme, Opacity, Shown windows, Position (Horizontal / Vertical), Screen, version number, Quit. The check marks follow the panel settings in both directions.
- Windows notifications when a threshold is crossed (80 % then 95 % by default), once per quota window.
- "Launch at login" setting that writes the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry.
- Automatic read of the OpenKodo key, with no typing: `OPENKODO_API_KEY`, then the OpenKodo CLI config (`~/.config/openkodo/config.json`), then the OpenCode `opencode.db` credential, then `auth.json`, then the WSL distributions mounted under `\\wsl.localhost`.
- Linux/COSMIC panel applet mode (`--applet`), using the shared anytaskbar widget.

## Data sources

- Endpoint: `GET https://api.openkodo.ai/api/plugin/usage` with `Authorization: Bearer <ok_live_ key>`.
- Fields shown: `window_5h_used_pct` (5-hour window, resets at `resets_5h_at`), `window_7d_used_pct` (week, resets at `resets_7d_at`) and `plan_used_pct` (plan month, resets at `period_end`). Percentages are floored for display, so 99.9 % shows 99 %. A window marks `rate-limited` at 100 % or more.
- The key lookup checks `OPENKODO_API_KEY`, then `~/.config/openkodo/config.json` (written by `ok auth login`), then the `credential` table of `%USERPROFILE%\.local\share\opencode\opencode.db` (row `integration_id = 'openkodo'`, written by the OpenKodo plugin for OpenCode), then legacy `auth.json`.
- The app reads these files read-only. It calls the API every 5 minutes (or when the panel opens). The endpoint allows 60 requests per minute per account and caches its response for 10 seconds.
- Samples go to `%LOCALAPPDATA%\openkodo-quota\history.json` (14 days). Settings go to `settings.json`, alert state goes to `alerts.json`.

## Check the key and the API

```powershell
C:\Users\vasil\AppData\Local\Programs\OpenKodoQuota\openkodo-quota.exe --check
```

Expected output:

```text
Key found: C:\Users\vasil\.local\share\opencode\opencode.db
5 h       :  12 % used (resets in 4 h 32 min)
Week      :  63 % used (resets in 4 h 22 min)
Month     :  66 % used (resets in 11 d 12 h)
```

## Launch at login

```powershell
openkodo-quota.exe --set-login on
openkodo-quota.exe --set-login off
```

You can also flip the "Launch at login" switch in the panel.

## Repository layout

- `src/openkodo.rs`: OpenKodo usage API client and local credential lookup.
- `src/main.rs`: tray app, right-click menu, polling worker and Windows notifications.
- `src/view.rs`, `src/history.rs`, `src/icon.rs`, `src/i18n.rs`: panel view, history, tray icon and translations.
- `src/applet.rs`: COSMIC panel applet mode.
- `anytaskbar` and `rune` are git dependencies. The crate depends on `anytaskbar` without the OpenCode Go core.

## Tests

```bash
cargo test
cargo build
cargo run -- --snap /tmp/openkodo-quota.png --scene loaded --theme dark
```

Preview scenes: `loaded`, `error`, `critical`, `settings`, `light80`. The `--snap`, `--tree` and `--script` options come from Rune and render without a display.

The property tests use [tear](https://github.com/anomalyco/tear) (`tear-pbt`). They check the tray window choice and severity ordering in `src/icon.rs`, and history pruning and tray flag fallback in `src/history.rs`. Run them with the rest through `cargo test`. Options through environment variables:

- `PBT_SEED=<seed> cargo test` repeats a run with the same seed.
- `PBT_MAX_RUNS=500 cargo test` sets cases per property.
- `PBT_STATS=1 cargo test <filter> -- --nocapture` prints label counts.
- `PBT_FAILURE_DIR=none cargo test` stops writes to `.tear-failures/`.

## Windows build

### CI

The `vasilvestre/openkodo-quota` repository builds the exe on every push to `main` (`.github/workflows/windows.yml`, `windows-latest` runner, MSVC). The exe uses the static CRT and is stripped, so it runs without the Visual C++ Redistributable. The `openkodo-quota-windows-x64` artifact holds:

- `openkodo-quota-windows-x64.zip`: the portable exe plus this README. Unzip it and run the exe.
- `openkodo-quota-setup-<version>.exe`: the per-user installer (Inno Setup, `installer/openkodo-quota.iss`). It installs to `%LOCALAPPDATA%\Programs\OpenKodoQuota`, creates the Start menu shortcut and removes the login entry on uninstall. It is not signed: SmartScreen shows "Windows protected your PC". Click "More info", then "Run anyway".

```bash
gh run list --limit 3
gh run download -n openkodo-quota-windows-x64
```

A `v*` tag pushes the portable zip and the installer to a GitHub release.

The release build uses the Windows GUI subsystem: starting the exe from Explorer or at login opens no console. The `--check`, `--probe` and `--set-login` options print their output only when standard output is redirected (for example `openkodo-quota.exe --check > out.txt`) or from an attached console.

### Locally

```bash
~/projects/oss/openkodo-quota/scripts/build-windows.sh
```

The script copies the sources to `C:\Users\<you>\projects\openkodo-quota` then runs `cargo build --release`. The executable lands in `target\release\openkodo-quota.exe`.

### Install the new exe

The exe lives in `%LOCALAPPDATA%\Programs\OpenKodoQuota\openkodo-quota.exe`. To replace the installed exe and restart it:

```powershell
Get-Process openkodo-quota -ErrorAction SilentlyContinue | Stop-Process -Force
Copy-Item target\release\openkodo-quota.exe "$env:LOCALAPPDATA\Programs\OpenKodoQuota\openkodo-quota.exe" -Force
Start-Process "$env:LOCALAPPDATA\Programs\OpenKodoQuota\openkodo-quota.exe"
```

The `Run` entry `dev.vasilvestre.openkodo-quota` handles startup with Windows (the "Launch at login" switch or `--set-login on`).

Next:

```powershell
C:\Users\vasil\AppData\Local\Programs\OpenKodoQuota\openkodo-quota.exe
```
