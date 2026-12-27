param([ValidateSet('Start','Worker','Status','Stop')][string]$Action='Status')
$ErrorActionPreference='Stop'
Set-Location -LiteralPath $PSScriptRoot
$c=Get-Content config.json -Raw | ConvertFrom-Json
$example=if($c.example){$c.example}else{'steam_phase1'}
if($example -notin @('steam_phase1','steam_lockstep','steam_unified')){throw 'Unsupported example'}
$name='LL-phase1-'+$c.run_id+'-'+$c.node
switch($Action){
 'Worker' {
  # Start-Process from pwsh can leave Windows PowerShell without the
  # Get-FileHash script function. Verify the same bytes through .NET.
  function Get-WorkerDigest([string]$FileName){
    $stream=[IO.File]::OpenRead((Join-Path $PSScriptRoot $FileName))
    try{
      $sha=[Security.Cryptography.SHA256]::Create()
      try{return [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-','')}finally{$sha.Dispose()}
    }finally{$stream.Dispose()}
  }
  $workerWatch=[Diagnostics.Stopwatch]::StartNew()
  function WorkerEvent($event){@{event=$event;utc=[datetime]::UtcNow.ToString('o');worker_mono_ms=$workerWatch.ElapsedMilliseconds;worker_pid=$PID;run_id=$c.run_id;node=$c.node;time_basis='Worker script observation, not SDK event'}|ConvertTo-Json -Compress|Add-Content worker-events.jsonl -Encoding utf8}
  WorkerEvent worker_started
  try {
   $prior=@(Get-Process steam_phase1,steam_role_probe,steam_lockstep,steam_unified -ErrorAction SilentlyContinue | Select-Object Id,ProcessName,SessionId,Path)
   $artifacts=@{exe_sha256=(Get-WorkerDigest "$example.exe");dll_sha256=(Get-WorkerDigest 'steam_api64.dll');session_id=(Get-Process -Id $PID).SessionId;user=[Security.Principal.WindowsIdentity]::GetCurrent().Name;prior_test_processes=$prior;steam_processes=@(Get-Process steam -ErrorAction SilentlyContinue | Select-Object Id,SessionId,Path);app_id=(Get-Content steam_appid.txt -Raw).Trim();example=$example}
   $artifacts | ConvertTo-Json -Depth 5 | Set-Content artifacts.json -Encoding utf8
   if($prior.Count){throw 'Prior Steam test process still running'}
   if($c.exe_sha256 -and ($artifacts.exe_sha256 -ne $c.exe_sha256 -or $artifacts.dll_sha256 -ne $c.dll_sha256)){throw 'Deployed binary hash mismatch'}
   $argv=@($c.run_id,$c.node,$c.commit,($c.ids -join ','),[string]$c.timeout,$PSScriptRoot)
   if($example -eq 'steam_unified'){
    if($c.fault_mode -eq 'lobby-events'){
      if($c.frames -ne 0 -or $c.auth_mode -ne 'auth-gate-only'){throw 'Expected a zero-frame lobby observation'}
      $env:LL_LOBBY_STALL=if($c.lobby_stall){'1'}else{'0'}
    }elseif($c.frames -notin @(600,6000) -or $c.auth_mode -ne 'auth-gate-only' -or $c.fault_mode -notin @('none','leave-c-shop2','leave-c-kickoff2','handoff-shop2','handoff-rejoin','rejoin-after-loss','handoff-shop3','handoff-chain','loss-cutoff','loss-successor','loss-auto','loss-settlement','loss-final')){throw 'Invalid unified run'}
    if($c.fault_mode -in @('loss-cutoff','loss-successor','loss-auto') -and $c.frames -ne 600){throw 'Invalid cutoff loss length'}
    if($c.fault_mode -notin @('none','lobby-events','loss-cutoff','loss-successor','loss-auto') -and $c.frames -ne 6000){throw 'Migration and rejoin require full match'}
    if($c.fault_mode -eq 'rejoin-after-loss' -and $c.scheduled_rounds -ne 2){throw 'Absent rejoin requires two scheduled rounds'}
    $env:LL_FAULT=$c.fault_mode
    $env:LL_FRAME_LIMIT=[string]$c.frames
    if($null -ne $c.scheduled_rounds){
      if($c.scheduled_rounds -notin @(2,3)){throw 'Invalid match schedule'}
      $env:LL_SCHEDULED_ROUNDS=[string]$c.scheduled_rounds
    }
    $env:LL_UNIFIED_RUN=$c.run_id
    $env:LL_NODE=$c.node
    $env:LL_IDS=$c.ids -join ','
    $env:LL_SECONDS=[string]$c.timeout
    $argv=@('--ignored','--exact','steam::timeline::opening::trial::live::steam_trio','--nocapture','--test-threads=1')
   }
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
  if($example -eq 'steam_unified'){
    # Normal Release requires no Stop. On failure, give the child its own
    # shutdown path. The worker retains the sole total-deadline watchdog.
    if(!(Test-Path exit.txt)){
      Set-Content stop ok -Encoding ascii
      $wait=[Diagnostics.Stopwatch]::StartNew()
      while(!(Test-Path exit.txt) -and $wait.Elapsed.TotalSeconds -lt 15){Start-Sleep -Milliseconds 250}
    }
    if((Test-Path exit.txt) -and (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue)){Unregister-ScheduledTask $name -Confirm:$false}
    break
  }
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
