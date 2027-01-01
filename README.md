<p align="center"><img src="docs/images/banner.svg" width="100%" alt="Rusty Terminal: Work with interactive Windows shells in tabs"></p>
<h1 align="center"><img src="docs/images/icon.svg" width="40" height="40" align="middle" alt=""> Rusty Terminal</h1>
<p align="center">
  <a href="https://github.com/rusty-win-tools/Terminal/actions/workflows/windows.yml"><img src="https://github.com/rusty-win-tools/Terminal/actions/workflows/windows.yml/badge.svg?branch=main" alt="Windows CI and release"></a>
  <a href="https://github.com/rusty-win-tools/Terminal/actions/workflows/security.yml"><img src="https://github.com/rusty-win-tools/Terminal/actions/workflows/security.yml/badge.svg?branch=main" alt="Repository security"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>
<p align="center"><a href="#windows-downloads">Install</a> &middot; <a href="#open-a-shell">Open a shell</a> &middot; <a href="#keyboard-shortcuts">Shortcuts</a> &middot; <a href="#local-data-and-limits">Data</a> &middot; <a href="#build">Build</a> &middot; <a href="https://github.com/rusty-win-tools/Terminal/blob/main/docs/images/icon.ico?raw=true">Windows icon</a></p>

A local, tabbed Windows terminal. Each tab owns a Windows pseudoconsole (ConPTY) and an interactive shell. Alacritty’s terminal engine and `vte` interpret the output as a resizable cell grid, including cursor movement, alternate screens, ANSI and indexed colors, and 24-bit RGB.

## Windows downloads

Choose the download that matches **Settings > System > About > System type**. No GitHub account is required.

| Your PC | Installer | Portable |
| --- | --- | --- |
| Intel or AMD (x64) | [Install x64](https://github.com/rusty-win-tools/Terminal/releases/latest/download/Terminal-windows-x64.msi) | [x64 ZIP](https://github.com/rusty-win-tools/Terminal/releases/latest/download/Terminal-windows-x64.zip) |
| Windows on Arm (ARM64) | [Install ARM64](https://github.com/rusty-win-tools/Terminal/releases/latest/download/Terminal-windows-arm64.msi) | [ARM64 ZIP](https://github.com/rusty-win-tools/Terminal/releases/latest/download/Terminal-windows-arm64.zip) |

- **Installer:** Close the app before updating. Run the MSI, then open **Rusty Terminal** from Start. It installs for your account only. Uninstall in **Settings > Apps** without removing your data or portable copies.
- **Portable:** Extract the **entire ZIP** into a new folder and run `Terminal.exe`. Keep `rusty-terminal-engine.exe`, the runtime, resources and subfolders together.

Both formats contain the WinUI 3 app, its local Rust engine, .NET and the Windows App SDK.
`Terminal.exe` alone is not a portable copy. To check the download in PowerShell, run
`Get-FileHash .\Terminal-windows-x64.msi -Algorithm SHA256`, replacing the filename with your MSI or ZIP.
Compare the hash with the entry in [SHA256SUMS.txt](https://github.com/rusty-win-tools/Terminal/releases/latest/download/SHA256SUMS.txt) from the same release.

Use Windows 11 or Windows 10 version 1809 or later. No administrator privileges or separate terminal server are needed.

## Open a shell

1. In **New tab**, enter, browse to or drop a local folder. The folder applies to new tabs only. Dropping a folder never types or runs its name. Network and mapped network drives aren't supported.
2. Choose **Command Prompt**, **Windows PowerShell** or **PowerShell 7**. The last option requires an installed `pwsh.exe` under `Program Files\PowerShell\7` or in a local, absolute `PATH` entry. WindowsApps aliases are skipped. Hover over a shell to check its path. Use Refresh after installing a shell.
3. Click the grid to focus it. Type normally; Enter, Tab, arrows, navigation and editing keys, Ctrl combinations and F1–F12 go to the shell except for app shortcuts. Resize the window to change the console dimensions.
4. Use **+** for the default shell or its neighboring arrow to choose a different shell and starting folder. Up to eight tabs can be open, including exited tabs. A purple dot marks background activity. **Start** shows the launch directory, not subsequent directory changes.
5. Type `exit` to end the shell and keep its last screen available for searching and copying. **New like this** opens a separate session. Closing a live tab or quitting with running shells requires confirmation.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| Ctrl+Shift+T / Ctrl+Shift+N | Open the default shell / choose a shell and folder |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+Shift+W | Close the active tab |
| Ctrl+Shift+F | Find literal text in the active screen and retained scrollback; uppercase makes a query case-sensitive |
| Enter / Shift+Enter / Escape in Find | Next match / previous match / close Find |
| Wheel, scrollbar, Shift+Page Up or Page Down | Scroll through output |
| Shift+Home / Shift+End | Oldest output / return to the bottom |
| Drag / Alt+drag | Select text / select a rectangle |
| Double-click / triple-click | Select a word / logical line |
| Ctrl+Shift+A / Ctrl+Shift+C | Select all retained text / copy selection |
| Ctrl+C | Copy a selection, otherwise send an interrupt |
| Ctrl+V, Ctrl+Shift+V or Shift+Insert | Paste clipboard text |
| Ctrl+Plus / Ctrl+Minus / Ctrl+0 | Increase, decrease or reset text size |
| Ctrl+Comma / Ctrl+B | Preferences / toggle the sidebar |

**Paste never appends Enter.** Multiline text, tabs, control characters and potentially misleading directional marks require review. They're replaced with spaces; only the displayed single line can be confirmed. Press Escape to cancel. Pastes larger than 32 KiB are refused. Applications which request bracketed paste receive its VT delimiters. Always review untrusted text: programs in raw-input mode can act immediately on individual characters.

## Local data and limits

- Terminal works offline. It has no remote connection feature, telemetry or network service. Commands run with your current Windows permissions, not in a sandbox. Shells, programs you run, the Windows clipboard and OS policies have their own storage and network behavior.
- Terminal does not save keystrokes, command history, output, search terms or starting folders. `%LOCALAPPDATA%\Rusty\Terminal.WinUI` holds a session lock, appearance, preferences and optional update results. Clipboard access is user-initiated; VT clipboard operations (OSC 52) are disabled.
- Command Prompt starts with `/d` to skip AutoRun. PowerShell skips profiles and uses fixed initialization to request `SaveNothing` for PSReadLine in this session, or unload it if that fails. PowerShell 7 receives process-local telemetry opt-out and update-check overrides. These settings do not disable external auditing or logging.
- Each shell is assigned to its own Windows job at creation. Ending that shell, closing its tab or exiting Terminal also stops processes remaining in that job. **Save work first**, including in programs started from the shell. Terminal never enumerates or terminates unrelated shells. A restrictive host job or system policy may prevent launch.
- New tabs default to 2,000 scrollback lines; choose 500–5,000 in **Preferences**. Cursor shape and scrollback apply to new tabs; text size and blink affect the display immediately. The visible grid is capped at 480 × 240 cells. Full-screen programs may use an alternate screen without scrollback.
- This is not a complete Windows Terminal or xterm implementation. Mouse gestures are for selection and scrollback, not application mouse reporting. Graphics protocols, clickable links and persistent sessions are not supported. Complex scripts, emoji and some key combinations depend on the installed fonts, keyboard layout, ConPTY and the running program.

## App updates

**App updates > Check for updates** compares this copy with the latest stable release on GitHub.
Turn on **Check automatically** for daily checks while the app is open and an in-app notice for each new version.
Checks are optional and off by default. They request only this app's public release address, never upload
your files or install anything. Check preferences and results are saved locally.

## Worksets and offline guide

Open **Worksets** from the sidebar or press **Ctrl+Alt+J**. Search page names,
saved worksets and the built-in guide. Press Enter to open the first matching page.
Choose **Build**, add pages in the order you use them, rearrange the steps and
save a named workset. Reopen it under **Saved** and choose a step to go there.
Press **Ctrl+Alt+J** again to pick up at the next step. A step changes the view;
it never automatically runs a command. Up to 24 worksets are stored locally in
`worksets.txt` alongside appearance settings.

## WinUI 3 and local builds

The Windows downloads use WinUI 3 and a local Rust engine. Settings and
Worksets live in `%LOCALAPPDATA%\Rusty\Terminal.WinUI`, separate from the classic app.

For a framework-dependent build, use the .NET 10 SDK, Windows App Runtime 2, stable Rust
for MSVC, Visual C++ tools and the Windows SDK:

```powershell
dotnet build .\winui\RustyTerminal.csproj -c Release -r win-x64 -p:Platform=x64
cargo test --locked --release --manifest-path .\winui\engine\Cargo.toml
```

Open `Terminal.exe` in the build output. Keep `rusty-terminal-engine.exe` and
the other output files beside it. Press **Ctrl+Alt+J** for Worksets and help.

For a self-contained build, run `.\release.ps1` from the repository root.
It checks the Rust engine, publishes the WinUI project and verifies the ZIP
under `dist`. The root Cargo project also contains the classic interface.
GitHub Actions builds x64 and ARM64, checks the installers against the ZIPs,
and publishes both formats and checksums only for the PR merge at the tip of `main`.

## Build

Install stable Rust with the Windows MSVC toolchain, Visual Studio C++ Build Tools and a Windows SDK including `rc.exe`. Install the matching Rust target, MSVC CRT and SDK libraries for each architecture you build. From this checkout in PowerShell:

```powershell
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
.\release.ps1 -Architecture x64
.\release.ps1 -Architecture arm64
```

The Rust engine uses the static CRT, checks the native architecture and writes portable archives under `dist`. Cross-target tests are compiled, not executed. Tests use synthetic terminal streams and keyboard events, plus a short noninteractive `cmd.exe /d /q /c` echo-and-exit check in an isolated project fixture. They do not open interactive user sessions or touch the system clipboard.

### Build the Windows installer

From the repository root in PowerShell 7.3 or later, with the .NET 10 SDK:

```powershell
.\release.ps1 -Architecture x64
.\installer\build.ps1 -Architecture x64
```

Use `arm64` in both commands for Windows on Arm. The installer script restores WiX 5.0.2
in a temporary folder and checks every installed file against the ZIP before writing
the MSI to `dist`.
