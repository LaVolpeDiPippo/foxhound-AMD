# Building Foxhound on Windows

This guide builds the launcher and the `victory.exe` compatibility layer from source. It does not include game files, title profiles, NVIDIA Streamline, or proprietary game assets.

## 1. Requirements

Use a 64-bit Windows 11 PC (Windows 10 22H2 can also build it) with:
- Git for Windows.
- Rust toolchain **1.98.1**. The repository's `rust-toolchain.toml` pins this version and the `x86_64-pc-windows-msvc` target.
- Visual Studio 2022 Build Tools (or Visual Studio 2022) with **Desktop development with C++**, MSVC x64/x86 build tools, and a Windows 10/11 SDK. Rust's MSVC target needs the native linker and Windows libraries.
- Windows PowerShell 5.1 or later.
- .NET Framework 4.x compiler, normally at `%WINDIR%\Microsoft.NET\Framework64\v4.0.30319\csc.exe`.

Restart the terminal after installing Rust and Visual Studio Build Tools. Open **Developer PowerShell for VS 2022** or a terminal where `cl.exe` and `link.exe` are available.

Check the tools:
```powershell
git --version
rustc --version
cargo --version
where.exe cl
Test-Path "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
```

The Rust version should report `1.98.1`. If MSVC tools are not found, reopen the Visual Studio Developer PowerShell rather than installing a GNU toolchain.

## 2. Get the source

```powershell
git clone https://github.com/LaVolpeDiPippo/foxhound-AMD.git
cd foxhound-AMD
git switch feature/amd-rdna4-16gb-profiles
```

For the default branch, omit the last command. To build a later release, check out its release tag instead.

## 3. Build only the launcher

```powershell
.\scripts\build-launcher.ps1
```

Output: `target\launcher\Foxhound.exe`. This compiles the C# launcher only, not the Rust runtime.

## 4. Build the complete distributable

Run from the repository root:

```powershell
.\scripts\build-launcher.ps1 -Package
```

This compiles `Foxhound.exe`, builds the Rust runtime with locked dependencies and the optimized `dist` profile, stages the Windows x64 package, installs the pinned AMD FidelityFX SDK runtime (verifying AMD Authenticode signatures), then creates a ZIP.

Expected outputs:
- `target\foxhound-windows-x64\Foxhound.exe`
- `target\foxhound-windows-x64\victory.exe`
- `target\foxhound-windows-x64.zip`

The package is optimized for **x86-64-v3** (AVX2/FMA/BMI). The target CPU must support that instruction set; this is not a generic baseline x64 binary.

To build an offline/minimal package without downloading FidelityFX DLLs:

```powershell
.\scripts\build-launcher.ps1 -Package -SkipFidelityFX
```

Without FidelityFX runtime files, AMD FSR remains unavailable until an official compatible AMD FidelityFX SDK folder is configured in the launcher.

## 5. Run it

Unpack `target\foxhound-windows-x64.zip` and launch `Foxhound.exe`. Keep `Foxhound.exe`, `victory.exe`, `README.txt`, `LICENSE`, `THIRD_PARTY_NOTICES.md`, and runtime subfolders together.

The launcher is not code-signed. Windows SmartScreen may show an unknown-publisher warning. Verify the SHA-256 before transferring the ZIP:

```powershell
Get-FileHash .\target\foxhound-windows-x64.zip -Algorithm SHA256
```

## 6. Troubleshooting

- **`csc.exe` missing:** install/enable the .NET Framework 4.x compiler components or use a supported Windows installation with the compiler present.
- **`link.exe` / `cl.exe` missing:** install Visual Studio 2022 Build Tools with Desktop development with C++ and the Windows SDK; use Developer PowerShell for VS 2022.
- **Rust target/linker errors:** check `rustup show` and ensure `x86_64-pc-windows-msvc` is installed. The pinned toolchain file should install the target automatically.
- **Dependency download errors:** `--locked` requires the committed `Cargo.lock`; retry with a working network connection. Do not remove `--locked` when reproducing a release build.
- **FidelityFX download or signature failure:** packaging stops rather than silently shipping unverified DLLs. Retry later, or use `-SkipFidelityFX` and configure an official AMD FidelityFX SDK directory separately.
- **Antivirus warning:** inspect the source and verify the SHA-256 before allowing the executable. Do not download repackaged builds from third-party sites.

## 7. Reproducibility

Use the pinned Rust toolchain and `Cargo.lock`, build on Windows x64 with MSVC, and keep the `dist` profile and `scripts\build-launcher.ps1` unchanged. The build script remaps local paths and sets the x86-64-v3 target CPU. Record the commit SHA and ZIP SHA-256 alongside any build you share.