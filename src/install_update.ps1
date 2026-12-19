# Embedded in the release executable. The staging file lives beside Stele.
$ErrorActionPreference = 'Stop'
$target = $env:STELE_UPDATE_FILE
$stage = $env:STELE_UPDATE_STAGE
$expected = $env:STELE_UPDATE_HASH
$oldHash = $env:STELE_UPDATE_OLD
$parentId = [int]$env:STELE_UPDATE_PID
if (!$target -or !$stage -or $expected -notmatch '^[a-f0-9]{64}$' -or
    $oldHash -notmatch '^[a-f0-9]{64}$' -or $parentId -le 0 -or
    [IO.Path]::GetDirectoryName($target) -ine [IO.Path]::GetDirectoryName($stage) -or
    [IO.Path]::GetFileName($stage) -notlike ".stele-$parentId-*.tmp" -or
    [IO.Path]::GetExtension($target) -ine '.exe') { exit 1 }

function Test-SteleImage([string]$Path, [string]$Hash) {
    if (![IO.File]::Exists($Path) -or
        ([IO.File]::GetAttributes($Path) -band [IO.FileAttributes]::ReparsePoint)) { return $false }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $Hash
}

function Start-SteleImage {
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $target
    $info.WorkingDirectory = [IO.Path]::GetDirectoryName($target)
    $info.UseShellExecute = $false
    foreach ($name in @('FILE','STAGE','HASH','OLD','PID')) {
        $info.EnvironmentVariables.Remove("STELE_UPDATE_$name")
    }
    $child = [Diagnostics.Process]::Start($info)
    if (!$child -or $child.WaitForExit(1500)) { throw 'Stele failed to start.' }
}

$backup = "$target.$([Guid]::NewGuid().ToString('N')).bak"
$swapped = $false
try {
    $parent = Get-Process -Id $parentId -ErrorAction SilentlyContinue
    if ($parent -and !$parent.WaitForExit(30000)) { throw 'Stele is still running.' }
    if (!(Test-SteleImage $stage $expected) -or !(Test-SteleImage $target $oldHash)) {
        throw 'The installation or downloaded file has changed.'
    }
    [IO.File]::Replace($stage, $target, $backup)
    $swapped = $true
    if (!(Test-SteleImage $target $expected)) { throw 'Verification failed.' }
    Start-SteleImage
} catch {
    $failure = $_.Exception.Message
    if ($swapped -and (Test-SteleImage $backup $oldHash) -and (Test-SteleImage $target $expected)) {
        if (![IO.File]::Exists($stage)) { [IO.File]::Replace($backup, $target, $stage) }
    }
    if ((Test-SteleImage $target $oldHash) -and (!$parent -or $parent.HasExited)) {
        try { Start-SteleImage } catch { $failure += ' ' + $_.Exception.Message }
    }
    Add-Type -AssemblyName System.Windows.Forms
    [void][Windows.Forms.MessageBox]::Show("Stele 更新未完成。$failure", 'Stele')
    exit 1
} finally {
    if (Test-SteleImage $stage $expected) { [IO.File]::Delete($stage) }
}
if (Test-SteleImage $backup $oldHash) { [IO.File]::Delete($backup) }
