$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSHOME 'Modules\ScheduledTasks')
$name = '__TASK__'
$at = [DateTime]::ParseExact('__DATE__', 'yyyy-MM-dd HH:mm:ss', [Globalization.CultureInfo]::InvariantCulture)
$action = New-ScheduledTaskAction -Execute '__EXE__' -Argument ('-NoLogo -NoProfile -NonInteractive -EncodedCommand ' + '__SCRIPT__')
$trigger = New-ScheduledTaskTrigger -Once -At $at
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 5)
$principal = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest
Register-ScheduledTask -TaskName $name -Action $action -Trigger $trigger -Settings $settings -Principal $principal | Out-Null
