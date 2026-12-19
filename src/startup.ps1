# Input contains an action and opaque identifiers only. Resolve every identifier
# against a fresh enumeration, never execute a listed command or accept a path.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$request = [Console]::In.ReadToEnd() | ConvertFrom-Json
$action = $request.action
if ($action -notin 'list','enable','disable','delete') { throw 'Invalid operation' }
$pending = [Collections.Generic.HashSet[string]]::new()
foreach ($id in $request.ids) { [void]$pending.Add($id) }
$items = [Collections.Generic.List[object]]::new()
$partial = $false
$hash = [Security.Cryptography.SHA256]::Create()
$approvalRoot = 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved'
$fixed = @([IO.DriveInfo]::GetDrives() | Where-Object { $_.DriveType -eq 'Fixed' -and $_.IsReady } | ForEach-Object Name)

function Read-Entry($name,$source,$command,$target,$identity,$enabled,$removable,$change) {
    $path = [Environment]::ExpandEnvironmentVariables("$target").Trim().Trim('"')
    $status = 'unknown'
    $company = ''
    if ($path -match '^[a-z]:\\' -and $path -notmatch '[%*?]' -and $fixed -contains $path.Substring(0,3)) {
        try {
            $attr = [IO.File]::GetAttributes($path)
            if (!($attr -band [IO.FileAttributes]::Directory)) {
                $status = 'present'
                try { $company = [Diagnostics.FileVersionInfo]::GetVersionInfo($path).CompanyName } catch {}
            }
        } catch [IO.FileNotFoundException],[IO.DirectoryNotFoundException] {
            $status = 'missing'
        } catch {}
    }
    $key = [string]::Join([char]0, [string[]]@($source,$name,$identity,$command,$target,$enabled,$status,$removable))
    $id = [Convert]::ToBase64String($hash.ComputeHash([Text.Encoding]::Unicode.GetBytes($key)))
    if ($action -ne 'list') {
        if (!$pending.Contains($id)) { return }
        if ($action -eq 'delete' -and !$removable) { return }
        if ($action -ne 'delete' -and $null -eq $enabled) { return }
        & $change
        [void]$pending.Remove($id)
        return
    }
    $items.Add(@{id=$id;name=$name;source=$source;command=$command;path=$path;status=$status;company=$company;enabled=$enabled;removable=$removable})
}

function Read-Approval($base,$group,$valueName) {
    if (!$group) { return $null }
    $key = $base.OpenSubKey("$approvalRoot\$group")
    if (!$key) { return $true }
    try { $data = $key.GetValue($valueName) } finally { $key.Close() }
    if ($null -eq $data) { return $true }
    if ($data -is [byte[]] -and $data.Length -eq 12) {
        if ($data[0] -eq 2) { return $true }
        if ($data[0] -eq 3) { return $false }
    }
    return $null
}
function Set-Approval($base,$group,$valueName) {
    $bytes = [byte[]]::new(12)
    $bytes[0] = 2
    if ($action -eq 'disable') {
        $bytes[0] = 3
        [BitConverter]::GetBytes([DateTime]::UtcNow.ToFileTimeUtc()).CopyTo($bytes,4)
    }
    $key = $base.CreateSubKey("$approvalRoot\$group")
    try { $key.SetValue($valueName,$bytes,[Microsoft.Win32.RegistryValueKind]::Binary) } finally { $key.Close() }
}

foreach ($scope in 'HKCU','HKLM') {
    $base = if ($scope -eq 'HKCU') { [Microsoft.Win32.Registry]::CurrentUser } else { [Microsoft.Win32.Registry]::LocalMachine }
    foreach ($view in '','WOW6432Node\') {
        if ($view -and $scope -eq 'HKCU') { continue }
        foreach ($kind in 'Run','RunOnce') {
            $keyPath = "Software\$($view)Microsoft\Windows\CurrentVersion\$kind"
            $group = if ($kind -eq 'RunOnce') { '' } elseif ($view) { 'Run32' } else { 'Run' }
            $source = "$scope $kind"
            if ($view) { $source += ' (32)' }
            try {
                $key = $base.OpenSubKey($keyPath)
                if (!$key) { continue }
                foreach ($name in $key.GetValueNames()) {
                    if (!$name) { continue }
                    try {
                        $raw = $key.GetValue($name,$null,[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                        if ($raw -isnot [string]) {continue}
                        $target = ''
                        $line = [Environment]::ExpandEnvironmentVariables($raw).Trim()
                        if ($line -match '^"([^"]+)"(?:\s|$)') { $target = $Matches[1] }
                        elseif ($line -match '^([a-z]:\\.*?\.(?:exe|com|cmd|bat))(?:\s|$)') { $target = $Matches[1] }
                        elseif ($line -match '^([\w.-]+\.exe)(?:\s|$)') {
                            $system = [IO.Path]::Combine([Environment]::SystemDirectory,$Matches[1])
                            if ([IO.File]::Exists($system)) { $target = $system }
                        }
                        $enabled = Read-Approval $base $group $name
                        Read-Entry $name $source $raw $target $keyPath $enabled $true {
                            if ($action -eq 'delete') {
                                $write = $base.OpenSubKey($keyPath,$true)
                                try {
                                    if ($write.GetValue($name,$null,1) -cne $raw) {throw 'Entry changed'}
                                    $write.DeleteValue($name,$true)
                                } finally { $write.Close() }
                            } else { Set-Approval $base $group $name }
                        }
                    } catch { $partial = $true }
                }
                $key.Close()
            } catch { $partial = $true }
        }
    }
    try {
        $folder = if ($scope -eq 'HKCU') { 'Startup' } else { 'CommonStartup' }
        $directory = [Environment]::GetFolderPath($folder)
        if (!$directory) {continue}
        $shell = New-Object -ComObject WScript.Shell
        foreach ($file in [IO.DirectoryInfo]::new($directory).GetFiles()) {
            if ($file.Extension -notin '.lnk','.exe','.cmd','.bat','.vbs','.com') {continue}
            try {
                $link = $file.Extension -eq '.lnk'
                $target = $file.FullName
                $command = $target
                if ($link) {
                    $shortcut = $shell.CreateShortcut($file.FullName)
                    $target = $shortcut.TargetPath
                    $command = ('"{0}" {1}' -f $target,$shortcut.Arguments).Trim()
                }
                $enabled = Read-Approval $base 'StartupFolder' $file.Name
                $stamp = $file.LastWriteTimeUtc.Ticks
                Read-Entry $file.BaseName "$scope Startup" $command $target "$($file.FullName)|$stamp" $enabled $link {
                    if ($action -eq 'delete') {
                        $file.Refresh()
                        if (!$link -or $file.LastWriteTimeUtc.Ticks -ne $stamp) { throw 'Link changed' }
                        $file.Delete()
                    } else { Set-Approval $base 'StartupFolder' $file.Name }
                }
            } catch { $partial = $true }
        }
    } catch { $partial = $true }
}

function Read-TaskFolder($folder) {
    if ($folder.Path -eq '\Microsoft\Windows') {return}
    foreach ($task in $folder.GetTasks(1)) {
        try {
            $definition = $task.Definition
            $types = @($definition.Triggers | ForEach-Object Type)
            if (8 -notin $types -and 9 -notin $types) {continue}
            $exec = $definition.Actions.Item(1)
            if ($exec.Type -ne 0) {continue}
            $simple = $definition.Actions.Count -eq 1 -and @($types | Where-Object { $_ -notin 8,9 }).Count -eq 0
            $command = ('"{0}" {1}' -f $exec.Path,$exec.Arguments).Trim()
            $enabled = if ($simple) {[bool]$task.Enabled} else {$null}
            Read-Entry $task.Name 'Windows Task' $command $exec.Path "$($task.Path)|$($task.Xml)" $enabled $simple {
                if ($folder.GetTask($task.Name).Xml -cne $task.Xml) { throw 'Task changed' }
                if ($action -eq 'delete') { $folder.DeleteTask($task.Name,0) }
                else { $task.Enabled = ($action -eq 'enable') }
            }
        } catch { $script:partial = $true }
    }
    foreach ($sub in $folder.GetFolders(0)) {
        try { Read-TaskFolder $sub } catch { $script:partial = $true }
    }
}
try {
    $service = New-Object -ComObject Schedule.Service
    $service.Connect()
    Read-TaskFolder $service.GetFolder('\')
} catch { $partial = $true }
[Console]::Write((@{items=$items.ToArray();partial=$partial;failed=$pending.Count} | ConvertTo-Json -Depth 4 -Compress))

