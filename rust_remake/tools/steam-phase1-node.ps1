param([ValidateSet('Start','Worker','Status','Stop')][string]$Action='Status')
$ErrorActionPreference='Stop'
Set-Location -LiteralPath $PSScriptRoot
$c=Get-Content config.json -Raw | ConvertFrom-Json
$example=if($c.example){$c.example}else{'steam_phase1'}
if($example -notin @('steam_phase1','steam_lockstep')){throw 'Unsupported example'}
$name='LL-phase1-'+$c.run_id+'-'+$c.node
switch($Action){
 'Worker' {
  $workerWatch=[Diagnostics.Stopwatch]::StartNew()
  function WorkerEvent($event){@{event=$event;utc=[datetime]::UtcNow.ToString('o');worker_mono_ms=$workerWatch.ElapsedMilliseconds;worker_pid=$PID;run_id=$c.run_id;node=$c.node;time_basis='Worker script observation, not SDK event'}|ConvertTo-Json -Compress|Add-Content worker-events.jsonl -Encoding utf8}
  WorkerEvent worker_started
  try {
   $prior=@(Get-Process steam_phase1,steam_role_probe,steam_lockstep -ErrorAction SilentlyContinue | Select-Object Id,ProcessName,SessionId,Path)
   $artifacts=@{exe_sha256=(Get-FileHash "$PSScriptRoot/$example.exe").Hash;dll_sha256=(Get-FileHash "$PSScriptRoot/steam_api64.dll").Hash;session_id=(Get-Process -Id $PID).SessionId;user=[Security.Principal.WindowsIdentity]::GetCurrent().Name;prior_test_processes=$prior;steam_processes=@(Get-Process steam -ErrorAction SilentlyContinue | Select-Object Id,SessionId,Path);app_id=(Get-Content steam_appid.txt -Raw).Trim();example=$example}
   $artifacts | ConvertTo-Json -Depth 5 | Set-Content artifacts.json -Encoding utf8
   if($prior.Count){throw 'Prior Steam test process still running'}
   if($c.exe_sha256 -and ($artifacts.exe_sha256 -ne $c.exe_sha256 -or $artifacts.dll_sha256 -ne $c.dll_sha256)){throw 'Deployed binary hash mismatch'}
   $argv=@($c.run_id,$c.node,$c.commit,($c.ids -join ','),[string]$c.timeout,$PSScriptRoot)
   if($example -eq 'steam_lockstep'){$argv+= [string]$c.frames}
   if($example -eq 'steam_lockstep'){$argv+= $(if($c.fault_mode){[string]$c.fault_mode}else{'none'});$argv+= $(if($c.auth_mode){[string]$c.auth_mode}else{'observe-only'})}
   Add-Type -Path "$PSScriptRoot/steam-output-capture.cs" -ReferencedAssemblies System.Web.Extensions
   # argv contains validated identifiers/numbers plus one quoted directory.
   $argumentLine=($argv | ForEach-Object {'"'+([string]$_)+'"'}) -join ' '
   WorkerEvent capture_run_before
   $code=[SteamOutputCapture]::Run("$PSScriptRoot/$example.exe",$argumentLine,$PSScriptRoot,($c.timeout+10)*1000,$c.run_id,$c.node)
   WorkerEvent capture_run_returned
   Set-Content exit.tmp $code -Encoding ascii
   Move-Item exit.tmp exit.txt
  } catch {$_ | Out-File worker-error.txt; Set-Content exit.txt 125}
 }
 'Start' {
  if(Test-Path exit.txt){throw 'Run directory already used'}
  $taskAction=New-ScheduledTaskAction -Execute 'powershell.exe' -Argument ('-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File "'+$PSScriptRoot+'\node.ps1" -Action Worker') -WorkingDirectory $PSScriptRoot
  $principal=New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
  $settings=New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Seconds ($c.timeout+30))
  Register-ScheduledTask -TaskName $name -Action $taskAction -Principal $principal -Settings $settings | Out-Null
  Start-ScheduledTask $name
 }
 'Status' {
  $o=@{node=$c.node;run_id=$c.run_id;exit=$null}
  foreach($f in 'ready','complete','lobby'){if(Test-Path $f){$o[$f]=(Get-Content $f -Raw).Trim()}}
  if(Test-Path exit.txt){$o.exit=[int](Get-Content exit.txt)}
  $o | ConvertTo-Json -Compress
 }
 'Stop' {
  Set-Content stop ok -Encoding ascii
  Start-Sleep -Milliseconds 500
  if(Test-Path pid.txt){
    $idValue=[int](Get-Content pid.txt)
    $p=Get-Process -Id $idValue -ErrorAction SilentlyContinue
    if($p -and $p.Path -eq "$PSScriptRoot\$example.exe"){if(!$p.WaitForExit(3000)){Stop-Process -Id $idValue -Force}}
  }
  if(Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue){Stop-ScheduledTask $name -ErrorAction SilentlyContinue;Unregister-ScheduledTask $name -Confirm:$false}
 }
}
