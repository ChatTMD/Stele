[CmdletBinding()]
param(
    [ValidateSet('Build', 'Run', 'Preview', 'StopPreview', 'Package', 'Test', 'ListSources')]
    [string] $Action = 'Build'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$previewBin = Join-Path $root 'target\preview'
$previewExe = Join-Path $previewBin 'stele.exe'

# cppvsdbg can disconnect from a run-without-debugging session before the
# window exits. Never touch manual launches, other checkouts, or release builds.
function Stop-StelePreview {
    $started = Get-Date
    foreach ($process in @(Get-Process -Name stele -ErrorAction SilentlyContinue)) {
        if ($process.Path -ne $previewExe -or $process.StartTime -gt $started) { continue }
        $instance = Get-CimInstance Win32_Process -Filter "ProcessId=$($process.Id)"
        if ($instance.CommandLine -notmatch '\s"?--vscode-preview"?\s*$' -or $process.HasExited) { continue }
        if (!$process.MainWindowHandle) {
            [void]$process.WaitForInputIdle(2000)
            $process.Refresh()
        }
        if (!$process.HasExited) {
            [void]$process.CloseMainWindow()
            if (!$process.WaitForExit(5000)) {
                throw "Stele preview $($process.Id) is still open. Check for a confirmation dialog."
            }
        }
    }
}

if ($Action -eq 'StopPreview') {
    Stop-StelePreview
    return
}

# Single source allowlist for GitHub and source distribution. Listing it is
# read-only and does not compile, package, stage or upload anything.
function Get-SteleSourceFiles {
    $manifest = Get-Content -LiteralPath (Join-Path $root 'Cargo.toml') -Raw -Encoding UTF8
    $include = [regex]::Match($manifest, '(?ms)^include\s*=\s*\[(.*?)\]')
    if (!$include.Success) { throw 'Missing source allowlist in Cargo.toml.' }
    $files = foreach ($entry in $include.Groups[1].Value.Split(',')) {
        if (!$entry.Trim()) { continue }
        if ($entry.Trim() -cnotmatch '^"(Cargo\.toml|Cargo\.lock|README\.md|assets/(?:stele|list|overview|folders|files)\.png|(?:src|scripts)/(?:[a-z_]+/)*[a-z_-]+\.(?:rs|ps1|cmd))"$') {
            throw "Unexpected source entry: $entry"
        }
        $name = $Matches[1]
        $path = Join-Path $root $name
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing source file: $name" }
        $name
    }
    foreach ($required in 'Cargo.toml','Cargo.lock','README.md','src/main.rs','scripts/build.ps1','scripts/icon.ps1') {
        if ($files -cnotcontains $required) { throw "Missing required source entry: $required" }
    }
    $files
}

if ($Action -eq 'ListSources') {
    Get-SteleSourceFiles
    return
}
if ($Action -eq 'Package') { $null = Get-SteleSourceFiles }

if ($Action -ne 'Package') {
    # Keep the development build cache local to this checkout.
    $hash = [Security.Cryptography.SHA256]::Create()
    try {
        $workspaceBytes = [Text.Encoding]::UTF8.GetBytes($root.ToUpperInvariant())
        $workspaceId = [BitConverter]::ToString($hash.ComputeHash($workspaceBytes)).Replace('-', '').Substring(0, 16)
    } finally {
        $hash.Dispose()
    }
}

$cargo = Get-Command cargo.exe -ErrorAction SilentlyContinue
if ($cargo) {
    $cargoPath = $cargo.Source
} else {
    $cargoPath = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (!(Test-Path -LiteralPath $cargoPath -PathType Leaf)) {
        throw 'Rust (Cargo) is required. Install it from https://rustup.rs/.'
    }
}
$cargoDir = Split-Path -Parent $cargoPath
$rustc = Join-Path $cargoDir 'rustc.exe'
$target = 'x86_64-pc-windows-msvc'
$targetDir = $env:CARGO_TARGET_DIR
if (!$targetDir) {
    $targetDir = 'target'
    if ($Action -ne 'Package') {
        $targetDir = Join-Path $env:LOCALAPPDATA "SteleBuildTools\cargo-$workspaceId"
    }
}
$mingw = $env:STELE_MINGW_LIB
if (!$mingw) {
    $mingw = Join-Path $env:LOCALAPPDATA 'SteleBuildTools\clang64\lib'
}

Push-Location -LiteralPath $root
try {
    if ((Test-Path -LiteralPath (Join-Path $mingw 'libkernel32.a')) -and
        (Test-Path -LiteralPath (Join-Path $mingw 'libunwind.a'))) {
        $sysroot = & $rustc --print sysroot
        if ($LASTEXITCODE -ne 0) { throw 'Could not locate the Rust sysroot.' }
        $linker = Join-Path $sysroot 'lib\rustlib\x86_64-pc-windows-msvc\bin\gcc-ld\ld.lld.exe'
        if (!(Test-Path -LiteralPath $linker)) { throw 'Could not find the Rust LLVM linker.' }
        $target = 'x86_64-pc-windows-gnullvm'
        $env:STELE_LLVM_LINKER = $linker
        $env:STELE_MINGW_LIB = $mingw
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER = Join-Path $PSScriptRoot 'mingw-link.cmd'
        $env:CARGO_ENCODED_RUSTFLAGS = @(
            '-C', 'linker-flavor=ld', '-L', "native=$mingw", '-C', 'target-feature=+crt-static'
        ) -join [char]31
    }

    if ($Action -eq 'Test') {
        & $cargoPath test --locked --target $target --target-dir $targetDir
        if ($LASTEXITCODE -ne 0) { throw "Cargo test failed ($LASTEXITCODE)." }
        return
    }

    $buildProfile = 'debug'
    $buildArgs = @('build', '--locked', '--target', $target, '--target-dir', $targetDir)
    if ($Action -eq 'Package') {
        $buildProfile = 'release'
        $buildArgs += '--release'
        if ($target -eq 'x86_64-pc-windows-msvc') {
            if ($env:CARGO_ENCODED_RUSTFLAGS) {
                $env:CARGO_ENCODED_RUSTFLAGS += ([char]31 + '-C' + [char]31 + 'target-feature=+crt-static')
            } elseif ($env:RUSTFLAGS) {
                $env:RUSTFLAGS += ' -C target-feature=+crt-static'
            } else {
                $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS += ' -C target-feature=+crt-static'
            }
        }
    }
    & $cargoPath @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "Cargo build failed ($LASTEXITCODE)." }

    $artifact = Join-Path $targetDir "$target\$buildProfile\stele.exe"
    if ($Action -in 'Preview', 'Run') {
        # Windows locks running images. Keep Cargo's output free for rebuilds.
        if ($Action -eq 'Preview') { Stop-StelePreview }
        New-Item -ItemType Directory -Path $previewBin -Force | Out-Null
        # Patch a private copy before replacing the debugger's launch target.
        $staged = Join-Path $env:TEMP ("stele-" + [guid]::NewGuid() + ".exe")
        try {
            Copy-Item -LiteralPath $artifact -Destination $staged
            & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'icon.ps1') -Exe $staged
            if ($LASTEXITCODE -ne 0) { throw "Preview icon update failed ($LASTEXITCODE)." }
            Copy-Item -LiteralPath $staged -Destination $previewExe -Force
        } finally {
            Remove-Item -LiteralPath $staged -ErrorAction SilentlyContinue
        }
        if ($Action -eq 'Run') {
            $process = Start-Process -FilePath $previewExe -PassThru
            $process.WaitForExit()
            if ($process.ExitCode -ne 0) { throw "Stele closed with error $($process.ExitCode)." }
        }
    }
    if ($Action -eq 'Package') {
        $dist = Join-Path $root 'dist'
        New-Item -ItemType Directory -Path $dist -Force | Out-Null
        $exe = Join-Path $dist 'Stele.exe'
        & (Join-Path $PSScriptRoot 'icon.ps1') -Exe (Resolve-Path -LiteralPath $artifact).Path
        Copy-Item -LiteralPath $artifact -Destination $exe -Force
        $output = Get-Item -LiteralPath $exe
        Write-Output ('{0} ({1:N1} KiB)' -f $output.FullName, ($output.Length / 1KB))
    }
} finally {
    Pop-Location
}
