param(
    [ValidateSet('Start', 'Worker')][string]$Mode = 'Start',
    [string]$ExePath,
    [string]$OutputRoot = (Join-Path $PSScriptRoot '../target/gui-startup'),
    [string]$RunDir,
    [switch]$NoAudio
)

$ErrorActionPreference = 'Stop'
$sessionId = (Get-Process -Id $PID).SessionId

if ($Mode -eq 'Start') {
    if (!$ExePath) { throw 'Specify the packaged client executable with -ExePath.' }
    $exe = (Resolve-Path -LiteralPath $ExePath).Path
    $root = New-Item -ItemType Directory -Path $OutputRoot -Force
    $name = 'CircleBrawl-GuiStartup-' + [guid]::NewGuid().ToString('N')
    $run = (New-Item -ItemType Directory -Path (Join-Path $root.FullName $name)).FullName
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    @{
        exe_path = $exe
        exe_sha256 = (Get-FileHash -LiteralPath $exe).Hash
        user = $identity
        controller_session = $sessionId
        no_audio = [bool]$NoAudio
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'manifest.json') -Encoding UTF8

    Write-Output "run_dir=$run"
    $registered = $false
    try {
        $arguments = '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "{0}" -Mode Worker -RunDir "{1}"' -f $PSCommandPath, $run
        # Use Windows PowerShell on either a PowerShell 7 or Windows PowerShell controller.
        $windowsPowerShell = Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe'
        $action = New-ScheduledTaskAction -Execute $windowsPowerShell -Argument $arguments
        $principal = New-ScheduledTaskPrincipal -UserId $identity -LogonType Interactive -RunLevel Limited
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 1)
        Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings | Out-Null
        $registered = $true
        Start-ScheduledTask -TaskName $name
        $resultPath = Join-Path $run 'result.json'
        $deadline = [DateTime]::UtcNow.AddSeconds(45)
        while (!(Test-Path -LiteralPath $resultPath) -and [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 250
        }
        if (!(Test-Path -LiteralPath $resultPath)) {
            $taskResult = (Get-ScheduledTaskInfo -TaskName $name).LastTaskResult
            throw ('No interactive worker result before deadline (Task Scheduler result 0x{0:X8}).' -f $taskResult)
        }
        $json = Get-Content -LiteralPath $resultPath -Raw
        Write-Output $json
        if (($json | ConvertFrom-Json).status -ne 'PASS') { exit 1 }
    } catch {
        @{ status = 'CONTROLLER_FAIL'; error = [string]$_; utc = [DateTime]::UtcNow.ToString('o') } |
            ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'controller-error.json') -Encoding UTF8
        throw
    } finally {
        if ($registered) {
            Unregister-ScheduledTask -TaskName $name -Confirm:$false
        }
    }
    return
}

$result = @{
    status = 'FAIL'
    worker_session = $sessionId
    interactive = [Environment]::UserInteractive
    user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    pid = $null
    game_session = $null
    window_handle = 0
    event_loop_reached = $false
    close_requested = $false
    forced_cleanup = $false
    exit_code = $null
    error = $null
}
$process = $null
try {
    if ($sessionId -eq 0 -or !$result.interactive) {
        throw 'The worker must run in the logged-in Windows desktop session.'
    }
    $config = Get-Content -LiteralPath (Join-Path $RunDir 'manifest.json') -Raw | ConvertFrom-Json
    if ($result.user -ne $config.user) { throw 'The worker user differs from the task principal.' }
    if ((Get-FileHash -LiteralPath $config.exe_path).Hash -ne $config.exe_sha256) {
        throw 'The executable changed after scheduling.'
    }
    $arguments = @('--solo')
    if ($config.no_audio) { $arguments += '--no-audio' }
    $stderr = Join-Path $RunDir 'stderr.log'
    $process = Start-Process -FilePath $config.exe_path -WorkingDirectory (Split-Path -Parent $config.exe_path) -ArgumentList $arguments -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $RunDir 'stdout.log') -RedirectStandardError $stderr
    $null = $process.Handle
    $result.pid = $process.Id
    $result.game_session = $process.SessionId
    if ($result.game_session -ne $sessionId) { throw 'The game process started in another session.' }

    $deadline = [DateTime]::UtcNow.AddSeconds(25)
    while (!$process.HasExited -and [DateTime]::UtcNow -lt $deadline) {
        $process.Refresh()
        $result.window_handle = $process.MainWindowHandle.ToInt64()
        $result.event_loop_reached = [bool](Select-String -LiteralPath $stderr -SimpleMatch '[main] entering event loop' -Quiet)
        if ($result.window_handle -ne 0 -and $result.event_loop_reached) { break }
        Start-Sleep -Milliseconds 200
    }
    if (!$result.event_loop_reached -or $result.window_handle -eq 0) { throw 'GUI startup marker or window missing.' }
    if ($process.WaitForExit(1000)) { throw 'The game exited immediately after GUI startup.' }
    $result.close_requested = $process.CloseMainWindow()
    if (!$result.close_requested -or !$process.WaitForExit(5000)) { throw 'The game did not close normally.' }
    if ($process.ExitCode -ne 0) { throw ('Game exit code {0}.' -f $process.ExitCode) }
    $result.status = 'PASS'
} catch {
    $result.error = [string]$_
} finally {
    if ($process) {
        if (!$process.HasExited) {
            $result.forced_cleanup = $true
            try {
                Stop-Process -Id $process.Id -ErrorAction Stop
                $null = $process.WaitForExit(3000)
            } catch {
                $result.error += " Cleanup failed. $_"
            }
        }
        if ($process.HasExited) { $result.exit_code = $process.ExitCode }
    }
    $result.utc = [DateTime]::UtcNow.ToString('o')
    $temporary = Join-Path $RunDir 'result.tmp'
    $result | ConvertTo-Json | Set-Content -LiteralPath $temporary -Encoding UTF8
    Move-Item -LiteralPath $temporary -Destination (Join-Path $RunDir 'result.json')
}
if ($result.status -ne 'PASS') { exit 1 }
