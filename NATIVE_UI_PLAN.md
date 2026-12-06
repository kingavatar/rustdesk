# Native Shell Plan — WinUI 3 + SwiftUI

Status: plan only. Branch: `native-shell` (from `lan-only-pq`). No native UI code yet.
Goal: remove Flutter from the **home and settings** path on Windows and macOS, while keeping the existing Flutter session window for remote desktop.

## 1. Decision and evidence

Build two thin native front ends:

- **Windows:** C# + WinUI 3 (Windows App SDK), packaged as an unpackaged `.exe` for development and MSIX for release.
- **macOS:** SwiftUI (macOS 13+) in an Xcode project, with a Swift Package for the bridge client and tests.
- **Shared backend:** one small JSON bridge in the existing Rust app (`rustdesk --shell-json`). It owns config, ID, temporary password, service status, option sync, and session launching.
- **Session window:** unchanged Flutter app, launched with `--connect <peer>`. The native shell is the entry point; Flutter is only loaded when a session is requested.

Why not a single Rust UI:

| Option | Evidence | Why not here |
|---|---|---|
| egui / Slint | 105–157 MB peak in a heavy benchmark; 10.5–13.2 MiB stripped | not native widgets; acrylic/vibrancy needs custom work. Slint’s backdrop blur is still an open issue. |
| Tauri | 307–739 MB peak in the same benchmark; 6.4 MiB binary + webview | webview cost is real; not native controls. |
| GPUI | 4.3 MiB binary, but pre-1.0, breaking changes, no reusable first-party widget suite | too unstable for a shipping shell. |
| iced | 8.5 MiB, but 143 MB idle in a music-player test, more UI code | heavier than needed for a small shell. |

Native WinUI 3 and SwiftUI give the actual platform materials (Mica/Acrylic on Windows, `NSVisualEffectView` vibrancy on macOS), native controls, and no bundled UI engine. The cost is two small codebases and one shared contract. That is acceptable for a home/settings surface.

The 15-framework benchmark is a heavy 5-module app on macOS M1; it is used for relative ordering, not as our memory budget. Native-class peak was ~101–183 MB there; our targets are below.

## 2. Goals

- Native home screen on both OSes: ID, temporary password, direct-access status, connect field.
- Native settings screen: direct access, port, pairing key, ID/relay/API/key fields, Apply.
- Real Acrylic/Mica/vibrancy and native controls.
- No Flutter engine, Dart VM, or Flutter assets loaded for home/settings.
- Same RustDesk config, service, and PQC behavior as the existing app.
- Direct connect launches the existing Flutter session window via `--connect`.
- Keep the Flutter app buildable and usable as a fallback.

## 3. Non-goals

- Replacing the remote-session window (video, input, clipboard, file transfer, multi-monitor).
- Replacing the service, installer, or crypto stack.
- Mobile UIs.
- Tray/menu-bar features in v1 (phase 2).
- Localization in v1 (English; structure can accept localized strings later).

## 4. Architecture

```text
+-------------------+        JSON over stdin/stdout        +---------------------------+
|  WinUI 3 shell    |  <--------------------------------->  |  rustdesk --shell-json    |
|  (C# / .NET 8)    |        one request / one response     |  (existing Rust binary)   |
+-------------------+                                       |  config, ID, password,    |
                                                            |  options, service status  |
+-------------------+        JSON over stdin/stdout        |  session launch           |
|  SwiftUI shell    |  <--------------------------------->  +-------------+-------------+
|  (macOS 13+)      |                                                    |
+-------------------+                                                    | config / IPC
                                                                         v
                                                              +-------------------------+
                                                              | RustDesk service / app  |
                                                              +-------------------------+

Connect button:
  shell -> bridge {"cmd":"launch","peer":"..."} -> spawn rustdesk --connect <peer>
  -> existing Flutter session window
```

The bridge is part of the existing Rust binary, not a new heavy crate. It can call `ui_interface`, `ipc`, `Config`, and platform service functions, so options are applied to the running service exactly as the Flutter UI does.

## 5. Bridge contract

Invocation: `rustdesk --shell-json` (or the installed binary path). The bridge reads **one JSON object from stdin**, writes **one JSON object to stdout**, and exits. Secrets are passed on stdin, never argv. No network. No UI/Flutter initialization.

### Requests

```json
{"cmd":"state"}
{"cmd":"set_options","options":{"direct-server":"Y","direct-access-port":"21118","direct-pairing-key":"..."}}
{"cmd":"launch","peer":"192.168.1.10"}
{"cmd":"service","action":"status"}
{"cmd":"service","action":"restart"}
```

### Responses

```json
{"ok":true,"data":{"id":"123456789","password":"abcd1234","direct_server":true,"direct_port":21118,"pairing_key":"...","service_running":true,"options":{"custom-rendezvous-server":"","relay-server":"","api-server":"","key":""}}}
{"ok":true,"data":{}}
{"ok":false,"error":"invalid option: foo"}
```

Rules:

- `state` is the only read command v1; the home screen polls it every 2 s or on window focus.
- `set_options` accepts only an allowlist: `direct-server`, `direct-access-port`, `direct-pairing-key`, `custom-rendezvous-server`, `relay-server`, `api-server`, `key`.
- `launch` spawns `current_exe --connect <peer>`; no shell, no argument interpolation.
- `service` uses the existing platform helpers; `restart` is best-effort and reports failure.
- One-line JSON only. Logs go to stderr/log file. Max stdin size 64 KiB.
- Bridge module: `src/shell_bridge.rs`; request parsing and response serialization are pure and unit-tested. Entry point in `src/core_main.rs` returns before `StartUi`.

## 6. Windows — WinUI 3

Stack: .NET 8, Windows App SDK 1.6+, C#, WinUI 3, no MVVM framework dependency (plain `INotifyPropertyChanged` to keep the tree small).

Project layout:

```text
shell/windows/
  RustDeskShell.sln
  RustDeskShell/
    RustDeskShell.csproj
    App.xaml / App.xaml.cs
    MainWindow.xaml / MainWindow.xaml.cs
    Views/HomePage.xaml(.cs)
    Views/SettingsPage.xaml(.cs)
    ViewModels/HomeViewModel.cs
    ViewModels/SettingsViewModel.cs
    Services/ShellBridgeClient.cs
    Services/JsonModels.cs
    Styles/Theme.xaml
  RustDeskShell.Tests/
```

UI:

- Window 420x640, min 360x480; custom title bar with app name and gear/home button.
- `MicaBackdrop` on Windows 11, `DesktopAcrylicBackdrop` fallback; dark theme by default.
- Home: card with ID + copy, password + copy, status pill (`Direct access on` / `off`), connect text box + Connect button.
- Settings: direct access toggle, port, pairing key (Generate/Copy), advanced ID/relay/API/key fields, Apply, Back.
- Errors shown inline/toast; no modal dead ends.
- Keyboard: Enter connects; Esc returns from settings.

Bridge client:

- `ProcessStartInfo` with `RedirectStandardInput/Output/Error`, UTF-8, `UseShellExecute=false`, 4 s timeout, cancellation.
- Serialize/deserialize with `System.Text.Json`; one static options object.
- No bridge code generation; the contract is the JSON above.

Build and test:

```powershell
cd shell/windows
dotnet build RustDeskShell.sln -c Release
dotnet test RustDeskShell.Tests -c Release
```

Tests: JSON fixtures for state/set_options/errors, bridge timeout/cancellation, view-model state transitions with a fake bridge. No UI automation required for v1.

## 7. macOS — SwiftUI

Stack: Swift 5.9+, macOS 13+, Xcode 15+, SwiftUI + AppKit interop.

Project layout:

```text
shell/macos/
  project.yml                 # XcodeGen; generated project is committed or generated in CI
  RustDeskShell/
    RustDeskShellApp.swift
    Models/ShellState.swift
    Services/ShellBridgeClient.swift
    Views/HomeView.swift
    Views/SettingsView.swift
    Views/VisualEffectView.swift
    Assets.xcassets
  RustDeskShellTests/
    ShellBridgeClientTests.swift
    ShellStateTests.swift
```

UI:

- `WindowGroup`, hidden title bar, `.windowResizability(.contentSize)`, 420x640.
- `VisualEffectView` wrapping `NSVisualEffectView` with `.hudWindow` / `.underWindowBackground`, `.behindWindow`, `state = .active`, rounded layer; dark appearance.
- Home: ID/password cards with copy buttons, status pill, connect field, Connect.
- Settings: direct access toggle, port, pairing key (Generate/Copy), advanced server/key fields, Apply, Back.
- Use native controls (`TextField`, `Toggle`, `Button`, `Form`/`GroupBox` styled as cards) and SF Symbols.

Bridge client:

- `Process` with pipes; write JSON to stdin, read stdout; `async` wrapper; 4 s timeout; cancel on window close.
- `Codable` structs matching the contract; errors surfaced as a typed `BridgeError`.

Build and test:

```bash
cd shell/macos
xcodegen generate
xcodebuild -project RustDeskShell.xcodeproj -scheme RustDeskShell -configuration Release build
swift test --package-path .   # if the SPM test target is used
```

Tests: JSON fixtures, error mapping, view-model transitions. No UI snapshots required for v1.

## 8. Session launch and settings sync

- `launch` is a bridge command. It spawns the current Rust binary with `--connect <peer>`; the Flutter session window handles the connection.
- The bridge is the same binary; no path discovery or duplicated launch logic.
- `set_options` calls the existing option sync path, so the running service receives changes. If the service is not running, the bridge reports `service_running: false`; the UI shows “start the service to apply”.
- No crypto changes in this plan. The native shell only reads/writes the pairing key and direct-access options.

## 8.1 Biometric trusted devices and 2FA (CNSA mode)

Current strict build: trusted devices and 2FA are **disabled**, so the fallback is the password. The current trusted-device feature is a 32-byte SHA-256 token ("remember this device"), not a WebAuthn/passkey credential. The "Fingerprint" shown in the RustDesk UI is the peer public-key fingerprint, not Touch ID. There is no passkey/biometric login in the current app.

Planned credential, when the native shell owns settings/authentication:

- Replace the token protocol with an **ML-DSA-87 device credential**: the server stores the device's public key, sends a SHA-384 challenge, and verifies the ML-DSA-87 signature; keep expiry/revocation.
- **macOS 26+**: CryptoKit `SecureEnclave.MLDSA87.PrivateKey` with Touch ID access control. This gives a hardware-backed ML-DSA-87 key and keeps the fingerprint UX. Older macOS falls back to a Keychain-stored ML-DSA-87 key gated by Touch ID.
- **Windows**: an ML-DSA-87 key wrapped by DPAPI/CNG and gated by Windows Hello. Hardware-backed ML-DSA via TPM/Pluto/Windows Hello is not generally available yet; Windows Hello/passkey PQ support is on Microsoft's roadmap.
- **2FA**: TOTP-HMAC-SHA-512 (re-enrollment required) or the same ML-DSA device approval. TOTP-SHA-1 is not used in CNSA mode.
- **Do not use a standard passkey as the proof**: platform passkeys are normally P-256/Ed25519, not CNSA. ML-DSA passkeys exist (1Password, webauthn.io, CTAP/RFC 9964), but native macOS/Windows passkey creation support is not mainstream yet. A Secure Enclave/Hello-gated ML-DSA key is the practical native path.
- **Blockers**: trusted-device protocol redesign (token to public-key credential), macOS 26+ and Swift/CryptoKit interop, Windows hardware-backed ML-DSA availability, FIPS 140-3 validation of the ML-DSA module/keystore, and enrollment/revocation UI. The fingerprint is a local unlock factor; it does not produce the ML-DSA signature itself.

This is a native-shell task, not a gate flip in the strict build. Keep password fallback until it lands.

## 9. PQC current state (prerequisite)

The PQC work is on `lan-only-pq` and is included in `native-shell`’s base:

- ML-KEM-1024 + X25519 key exchange v2 for peer handshakes.
- ML-DSA-87 + Ed25519 hybrid peer identity signatures.
- Pre-shared pairing key mixed into v2 session keys; direct IP fails closed without a pairing key or configured peer key.
- hbb_common tests: 113 pass. Root crate compiles and test targets type-check.
- Full handshake tests require the native media libs (opus/vpx/yuv/aom); run them on a build machine.
- Rendezvous/ID-server root signatures remain Ed25519; the relay server KEM advertisement requires an hbbs that supports it. The peer handshake and direct-IP path are the PQ-protected paths.

## 10. Local-model workflow

Use local models for the repetitive UI and test work; keep the bridge contract, security review, and packaging decisions with the reviewer.

Rules for each slice:

1. One task = one declared file set, one contract, one acceptance command.
2. Provide the exact contract/JSON fixture and the target framework versions.
3. The model must run the scoped build/test and paste the output.
4. The reviewer checks: no files outside the slice, no new dependencies, no crypto/config format changes, AGENTS.md compliance, error handling, secrets on stdin only.
5. Maximum two automatic follow-up iterations; then review/rewrite in-house.
6. No local model touches `src/`, `libs/`, or the bridge protocol without explicit approval.

Prompt template:

```text
Repository: <path>, branch: native-shell.
Read NATIVE_UI_PLAN.md sections 5 and 6 (or 7).
Implement task <ID> only. Allowed files: <list>.
Do not add dependencies. Do not edit the bridge contract.
Acceptance: <build/test command> must pass.
Output: diff summary, command output, and any assumptions.
```

## 11. Task breakdown

Phase A — bridge (reviewer-owned, local model can do tests):

| ID | Task | Files | Acceptance |
|---|---|---|---|
| A1 | JSON request/response types + allowlist | `src/shell_bridge.rs` | unit tests for parse/serialize/unknown option |
| A2 | `state` command: ID, password, options, service status | `src/shell_bridge.rs` | fixture test |
| A3 | `set_options` via existing sync path | `src/shell_bridge.rs` | fixture + service sync check |
| A4 | `launch` with `--connect`, service status/restart | `src/shell_bridge.rs` | unit test for arg construction; manual launch smoke |
| A5 | `--shell-json` entry before UI init | `src/core_main.rs` | CLI smoke with no UI; logs on stderr |

Phase B — Windows WinUI (local model, reviewer):

| ID | Task | Files | Acceptance |
|---|---|---|---|
| B1 | Project skeleton, app/window, theme, backdrop | `shell/windows/...` | `dotnet build` |
| B2 | JSON models + bridge client | `Services/*` | unit tests with fixtures |
| B3 | Home view + view model | `Views/Home*`, `ViewModels/Home*` | build + VM tests |
| B4 | Settings view + view model | `Views/Settings*`, `ViewModels/Settings*` | build + VM tests |
| B5 | Title bar, navigation, copy/toast | `MainWindow*`, `Styles/*` | manual smoke |
| B6 | Package/unpackaged launch, app icon | `.csproj`, packaging | `dotnet publish` + launch |

Phase C — macOS SwiftUI (local model, reviewer):

| ID | Task | Files | Acceptance |
|---|---|---|---|
| C1 | App entry, window, vibrancy wrapper | `RustDeskShellApp.swift`, `VisualEffectView.swift` | `xcodebuild` |
| C2 | Codable models + bridge client | `Services/*`, `Models/*` | unit tests |
| C3 | Home view + model | `Views/Home*` | build + model tests |
| C4 | Settings view + model | `Views/Settings*` | build + model tests |
| C5 | Navigation, copy/toast, dark appearance | `Views/*` | manual smoke |
| C6 | App bundle, icon, signing hooks | `project.yml`, scripts | `xcodebuild` + launch |

Phase D — packaging/rollout (reviewer):

| ID | Task | Acceptance |
|---|---|---|
| D1 | Install both front ends alongside the existing app | installers build |
| D2 | Default entry points / shortcuts; Flutter fallback | manual on Win/mac |
| D3 | Resource measurement (idle/home) | targets below |
| D4 | Regression pass for pairing/direct/PQC | both OSes |
| D5 | macOS Touch ID + Secure Enclave ML-DSA-87 device credential | macOS 26+; `xcodebuild` + manual |
| D6 | Windows Hello-gated ML-DSA-87 device credential | Windows 11; `dotnet build` + manual |
| D7 | Trusted-device v2 protocol + 2FA SHA-512/ML-DSA approval | protocol tests + both OSes |

## 12. Verification targets

| Check | Target |
|---|---|
| Home/settings cold start | < 1 s |
| Idle RAM, home/settings | < 100 MB per OS |
| Idle CPU | < 1% |
| No Flutter process/assets loaded for home/settings | Process tree check |
| Direct connect | Launches session with `--connect` |
| Pairing key | Set on both devices; mismatched key fails closed |
| Settings sync | `set_options` updates the running service |
| PQC regression | `cargo test -p hbb_common --lib`; handshake tests on a build machine |

## 13. Risks

- **Two codebases drift.** Mitigation: shared JSON contract and fixtures; UI-only differences.
- **WinUI 3 packaging/signing.** Start unpackaged for dev; MSIX later.
- **SwiftUI/Xcode project churn.** Use XcodeGen `project.yml`; commit generated project only if needed.
- **Bridge latency.** One process per action; acceptable for home/settings. If it exceeds 300 ms, add a persistent `--shell-json --server` mode.
- **Service not running.** Surface `service_running: false`; offer a start/restart action; do not silently write options without reporting.
- **Local-model code quality.** Small slices, strict file ownership, tests, two-iteration cap.
- **Flutter session dependency.** Explicitly retained; native session is out of scope.

## 14. Out of scope

- Native video/input/clipboard session window.
- Mobile native UIs.
- Changes to the PQC protocol, pairing-key derivation, or config format.
- Auto-update, tray/menu-bar, localization, accessibility polish (phase 2).
