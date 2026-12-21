# Local Windows builds

This branch is based on upstream Zed v1.33.0. It has no scheduled updater and
publishes no binaries. Keep the upstream main branch separate from local/windows.

## First build

Install Git, PowerShell 7, Rustup and the [Windows build prerequisites](docs/src/development/windows.md).
For x64 use Visual Studio 2022 Build Tools with C++ x64/x86, matching Spectre
libraries, Windows 11 SDK 26100 and CMake. In PowerShell 7 run

```powershell
git clone -c core.longpaths=true --branch local/windows --single-branch https://github.com/Slavo0/zed.git Zed
cd Zed
rustup toolchain install 1.100.0-x86_64-pc-windows-msvc --profile minimal
pwsh -NoProfile -File .\script\local-build.ps1 -Native
```

The build script reads rust-toolchain.toml. With an isolated Rustup installation,
pass -CargoHome and -RustupHome pointing to its cargo and rustup directories.
For the isolated layout used on the original build machine, run

```powershell
$tools = Join-Path $env:LOCALAPPDATA 'ZedBuild'
.\script\local-build.ps1 -Native -CargoHome "$tools\cargo" -RustupHome "$tools\rustup"
```

The native option enables CPU-specific Rust code generation. Rebuild on every PC.
Omit -Native for the usual target CPU. Release optimization applies in both modes.
Keep the executable with conpty.dll and the OpenConsole subdirectories. Close all stable Zed windows before normal launch. Windows uses a shared instance mutex even with a separate data directory. To test without touching the installed
editor or its settings use a separate data directory.

```powershell
& .\target\x86_64-pc-windows-msvc\release\zed.exe --user-data-dir "$env:LOCALAPPDATA\ZedLocalTest"
```

For a temporary smoke test alongside a running stable editor, set
`$env:ZED_STATELESS = '1'` in a fresh PowerShell process before the command
above. Close that shell after testing. Stateless mode uses an in-memory
database and is unsuitable for normal persistent sessions.

Set `"diagnostic_underline_thickness": 1.6` in settings.json to tune the
diagnostic wave width in logical pixels (0.5 to 4.0).

## PlatformIO controls

On Windows, open a single local folder containing platformio.ini at its root.
Install the companion ZedPlatformIO profile for this fork. Its private
tasks.json and debug.json live beside Bridge.exe in %APPDATA%/ZedPlatformIO.
Zed registers them in memory for the worktree and removes them when the
marker disappears. The PlatformIO keyboard context follows the registered
worktree. No .zed files are generated. Regular C projects keep Zed's
standard clangd. A user-specified clangd executable takes precedence.

The status bar offers Project Tasks, Home, Build, Upload, Clean, Test,
Monitor and New Terminal. Click the environment or port to change it.
Zed watches .pio/zed-env and .pio/zed-port even when ignored. A saved
environment takes precedence over the first default_envs entry and then
the first declared environment. Dynamic configuration requires Core.
Open a single project root for toolbar actions. Restart Zed after profile
installation or removal, and restart clangd if adding a marker in place.
Building the editor alone does not install PlatformIO, a toolchain or tasks.
The picker is also available with Ctrl+Alt+E in source files. Use F4 to
select PlatformIO: Debug, F9 for a breakpoint and F5 to rerun or continue.
Only run tasks in trusted projects. Check the environment before uploading.

## Rebuilds and size

Cargo caches compiled dependencies in target. Keep the toolchain, profile,
target and CPU flags stable to reuse them. Both CLI and Zed embed the Git
revision and watch the HEAD reflog. Even documentation commits can cause a
new link. The release profile uses ThinLTO. For development, the upstream
release-fast profile disables LTO and has its own cache.

The local script uses plain release settings. Upstream Windows packaging
adds --config .cargo/bundle-config.toml to optimize many workspace crates
for size and keeps speed optimization for selected components. PDB files
are separate from the installed executable.

## Manual updates only

Run `pwsh -NoProfile -File .\script\local-check.ps1` to compare the local manifest
with the latest stable upstream release. This only reads GitHub release metadata.
The build script embeds ZED_UPDATE_EXPLANATION to disable editor update polling.
Extension updates are independent.

To try a new base, add https://github.com/zed-industries/zed.git as upstream
if absent. Start from a clean local/windows branch. Create a separate trial
branch and merge the selected official stable tag there. For shallow clones
fetch sufficient history first. Resolve conflicts, verify rust-toolchain.toml,
build and test with isolated user data. Only then fast-forward local/windows
and push it. No force push is needed.
