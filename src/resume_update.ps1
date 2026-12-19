$ErrorActionPreference = 'Stop'
$name = '__TASK__'
$mutex = [Threading.Mutex]::new($false, '__MUTEX__')
$locked = $false
try {
    try {
        $locked = $mutex.WaitOne([TimeSpan]::FromSeconds(45))
    } catch [Threading.AbandonedMutexException] {
        $locked = $true
    }
    if (!$locked) { throw 'Stele update policy is in use.' }
    $machine = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', 'Registry64')
    $state = $machine.OpenSubKey('__STATE__', $true)
    if ($null -ne $state -and $state.GetValue('ResumeTask') -ceq $name) {
        $policy = $machine.OpenSubKey('__POLICY__', $true)
        if ($null -ne $policy -and $policy.GetValue('NoAutoUpdate') -eq 1 -and
            $policy.GetValueKind('NoAutoUpdate') -eq 'DWord') {
            $policy.DeleteValue('NoAutoUpdate', $false)
        }
        if ($null -ne $policy) { $policy.Dispose() }
        $state.DeleteValue('ResumeDate', $false)
        $state.DeleteValue('ResumeTask', $false)
    }
    if ($null -ne $state) { $state.Dispose() }
    $machine.Dispose()
} finally {
    if ($locked) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
}
Import-Module (Join-Path $PSHOME 'Modules\ScheduledTasks')
Unregister-ScheduledTask -TaskName $name -Confirm:$false
