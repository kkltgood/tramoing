# Tramoing — Network Speed & Traffic Monitor

[简体中文](README.md) · [English](README.en.md)

**Tramoing is a lightweight, open-source network speed and traffic monitor for the Windows taskbar and macOS menu bar.** See real-time upload and download speeds, find which apps use your bandwidth, and track local traffic history. Optional CPU/GPU usage and temperature displays bring system monitoring to the same panel.

Built with Rust and egui. Basic monitoring needs no Electron, Python, or other external runtime. The optional Windows temperature component uses .NET, with existing compatible dependencies reused and missing dependencies installed on demand.

[Download the latest release](https://github.com/kkltgood/tramoing/releases/latest) · [Release history](https://github.com/kkltgood/tramoing/releases) · [Report an issue](https://github.com/kkltgood/tramoing/issues) · [Development guide (中文)](docs/development.md) · [MIT License](LICENSE)

## Preview

| Dark theme | Light theme |
| --- | --- |
| ![Tramoing network traffic panel in dark mode](docs/images/panel-dark.png) | ![Tramoing network traffic panel in light mode](docs/images/panel-light.png) |

These screenshots show a Windows demo instance. macOS shares the panel layout; per-app network blocking is currently Windows-only.

## Features

- **Real-time network speed:** upload/download rates and recent traffic graphs, with live, 1-minute, 5-minute, and 1-hour views.
- **Per-app bandwidth monitoring:** identify busy applications and pin important apps to the top, even when they have no traffic.
- **Taskbar and menu bar widgets:** compact network speed and optional CPU/GPU usage and temperatures, with configurable colors and refresh intervals.
- **Windows game overlay:** enable separately in **Settings → Game overlay**; off by default. One horizontal row shows live network speed, CPU/GPU usage and temperatures, and frame rate above your game. Once valid frame data is captured from the foreground app, it keeps monitoring that app when you switch away. Valid readings show `FPS` and a number; missing frame data shows `FPS --`. Choose each metric's visibility and colors. Lock for mouse passthrough, unlock to drag, or position by screen percentage; position, colors, font size, background opacity, and enabled state are saved. Taskbar preferences remain independent. Supports windowed and borderless games; exclusive fullscreen coverage is not guaranteed.
- **Local IP address:** centered in the panel footer, refreshed automatically, with click-to-copy.
- **Traffic history** in **Settings → Statistics** shows download and upload curves for all apps. The app picker lists the highest-usage apps first for the displayed period. Select apps to compare one line per app, showing the sum of its downloads and uploads each minute. The chart opens at 24 hours. You can also choose 12, 6, or 1 hour. Point at a time on the chart and scroll the mouse wheel to zoom around it. On a Mac trackpad, scroll vertically with two fingers or pinch to zoom. Drag the zoomed chart to browse the period and hover to inspect a minute. Choose **Fit** to show the full range. History is stored locally in SQLite with configurable retention, CSV export, and per-app traffic alerts.
- **Windows application firewall controls:** block or restore network access for a selected executable, including connections through local proxies. Requires the bundled administrator helper.
- **App connections:** click an app row or its arrow to inspect TCP/UDP sockets, IPv4/IPv6 endpoints, states and PIDs, with a copy action. Refreshes about every two seconds while open. Windows UDP provides local endpoints only.
- **Error reporting:** errors offer to export diagnostic logs through a dialog; reports stay on your device and are not uploaded automatically.
- **Desktop integration:** light/dark/system themes, a language dropdown with system preference, Simplified Chinese and English, animated settings tabs, and optional launch at login. Language changes apply and save immediately; translation resources support adding more languages.
- **In-app updates:** **Settings → General → Startup & updates** shows the time and result of the last check. Automatic and manual checks both download a newer compatible installer when the release provides a valid SHA-256. You choose when to install it.

## Download and install

Download the installer for your system and processor from [GitHub Releases](https://github.com/kkltgood/tramoing/releases/latest):

| System | Package |
| --- | --- |
| Windows 10/11, Intel or AMD 64-bit | `Tramoing-<version>-windows-x64-setup.exe` |
| Windows 11, ARM64 | `Tramoing-<version>-windows-arm64-setup.exe` |
| macOS 11+, Apple Silicon | `Tramoing-<version>-macos-arm64.dmg` |
| macOS 11+, Intel | `Tramoing-<version>-macos-x64.dmg` |

Windows installers include the matching network collection helper; administrator permission is required to install it. On macOS, open the DMG and drag Tramoing to Applications, or double-click the app and confirm installation. A fresh installation reveals the panel once near its menu bar item; upgrades restart in the background. Linux is not supported.

Every package has a SHA-256 checksum. Windows installers are currently unsigned; macOS packages use ad-hoc signing and are not Developer ID signed or notarized.

### In-app updates

Automatic checks are on by default. Once the app has been running for 10 seconds, it checks if it has never checked before or its last check was at least 24 hours ago. It does not check while closed or while the computer is asleep.

If the first download attempt fails, the app retries up to eight times, waiting 2, 4, 8, 16, then 30 seconds for each of the last four retries. Partial progress does not reset that limit. An active download resumes after an unexpected exit using only the retries it had left. If the retries run out, choose **Open release page** to get the installer in your browser or **Resume download** to start a fresh round of retries with any reusable data. Paused downloads and partial downloads from older versions also require a manual resume.

Once the installer passes SHA-256 verification, choose **Restart and update** to install now or **Install on next launch** to keep working. In the latter case, the next launch verifies the cached installer offline before attempting installation. Without a choice, nothing is installed. Windows may still ask for administrator approval.

## Temperature and network limitations

Overlay FPS measures DXGI/D3D9 Present submissions, rather than displayed or generated frames, and requires the matching updated administrator helper. It initially samples the foreground app; after obtaining valid FPS, it keeps that process as the target until it exits. Apps other than games can also produce frame events. Missing or stale frame data, unsupported Vulkan/OpenGL games, and collector failures show `FPS --`; settings provide collector error details. Turning off the overlay or its frame-rate switch releases collection; if the UI exits unexpectedly, the helper expires its request lease after about five seconds. Overlay hardware sampling runs independently every second while needed; network rates use the existing live aggregate, regardless of the history view selected in the main panel.

Temperature readings depend on available hardware sensors. macOS uses supported AppleSMC sensors. Windows x64 CPU temperature uses an isolated built-in LibreHardwareMonitor 0.9.6 component managed by the elevated helper. The base installer does not bundle that component, .NET, or PawnIO. In performance settings, choose **Download components**, then **Install and enable** after verification. Only missing dependencies are downloaded; .NET and PawnIO use pinned official download URLs with versioned dependency Release attachments as backups. Compatible components and dependencies are reused across normal app updates. No separate monitor application is required. GPU temperature prefers WDDM and falls back to built-in GPU sensors (NVAPI for NVIDIA); existing LibreHardwareMonitor/OpenHardwareMonitor WMI providers remain optional fallbacks. ARM64 and some older CPU families currently lack built-in sensor support; the application still runs and explains the missing reading. Unavailable sensors display `--°C`. Hiding temperatures stops the worker after its short request lease expires. Hiding temperatures keeps the installed files available for later use. Uninstalling Tramoing retains the shared .NET runtime and PawnIO driver for other applications.

Traffic is attributed to applications and may differ from network adapter counters or ISP billing. Loopback traffic is excluded. On Windows, proxy traffic generally belongs to the proxy process; macOS attempts client attribution, with limits for short connections, proxy chains, and TUN configurations. See the [troubleshooting and accounting guide (中文)](docs/troubleshooting.md).

## Build from source

Install Rust stable. Windows also needs the MSVC C++ build tools and Windows SDK; macOS needs Xcode Command Line Tools.

```sh
git clone https://github.com/kkltgood/tramoing.git
cd tramoing
cargo run -p tray-app --locked -- --mock --show
```

`--mock` uses demo traffic without starting the collector or saving traffic history. Settings can still be saved; set `TM_DATA_DIR` to a separate directory for isolated testing. For production packaging, native validation, and release instructions, see the [development guide (中文)](docs/development.md).

## Data and feedback

Settings, history, and logs are stored locally in `%LOCALAPPDATA%\Tramoing\` on Windows or `~/Library/Application Support/Tramoing/` on macOS. Diagnostic export requires your confirmation and does not upload the report. Review logs before sharing them: error details may include local paths.

Use the error dialog or **Settings → General → Diagnostics & feedback** to export a report, then include it with your OS version, app version, and reproduction steps in an [issue](https://github.com/kkltgood/tramoing/issues).

Tramoing is available under the [MIT License](LICENSE). Contributions are welcome.
