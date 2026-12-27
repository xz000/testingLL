param(
 [string[]]$SteamIds=@(),
 [ValidateRange(1,10)][int]$Rounds=3,
 [ValidateRange(60,300)][int]$TimeoutSeconds=150,
 [string]$OutputRoot='',
 [ValidateRange(0,12000)][int]$LockstepFrames=0,
 [switch]$UnifiedShop,
 [switch]$RemotePair,
 [switch]$LobbyStall,
 [ValidateRange(2,3)][int]$ScheduledRounds=3,
 [ValidateSet('none','lobby-events','drop-c-200-once','leave-c-shop2','leave-c-kickoff2','handoff-shop2','handoff-rejoin','rejoin-after-loss','handoff-shop3','handoff-chain','loss-cutoff','loss-successor','loss-auto','loss-settlement','loss-final')][string]$FaultMode='none',
 [ValidateSet('observe-only','auth-prewarm','auth-gate-only')][string]$AuthMode='observe-only'
)
$ErrorActionPreference='Stop'
$controllerEntryUtc=[datetime]::UtcNow.ToString('o')
$scheduledMatch=$UnifiedShop -and $LockstepFrames -eq 6000 -and $FaultMode -notin @('loss-settlement','loss-final')
if($PSBoundParameters.ContainsKey('ScheduledRounds') -and !$scheduledMatch){throw 'ScheduledRounds requires a complete unified match'}
if($FaultMode -eq 'rejoin-after-loss' -and $ScheduledRounds -ne 2){throw 'Absent rejoin requires two scheduled rounds'}
if($ScheduledRounds -eq 2 -and $FaultMode -in @('handoff-shop3','handoff-chain')){throw 'A third shop requires three scheduled rounds'}
$lobbyEvents=$FaultMode -eq 'lobby-events'
if($lobbyEvents -and (!$UnifiedShop -or $LockstepFrames -ne 0 -or $Rounds -ne 1 -or $AuthMode -ne 'auth-gate-only')){
 throw 'Lobby-only observation requires -UnifiedShop -Rounds 1 -AuthMode auth-gate-only and zero frames'
}
if(!$lobbyEvents -and $FaultMode -ne 'none' -and $LockstepFrames -lt 202){throw 'Fault mode requires lockstep with at least 202 frames'}
if($FaultMode -in @('loss-cutoff','loss-successor','loss-auto') -and (!$UnifiedShop -or $LockstepFrames -ne 600)){throw 'Cutoff loss requires a unified 600 frame trial'}
if($FaultMode -in @('leave-c-shop2','leave-c-kickoff2','handoff-shop2','handoff-rejoin','rejoin-after-loss','handoff-shop3','handoff-chain','loss-settlement','loss-final') -and (!$UnifiedShop -or $LockstepFrames -ne 6000)){throw 'Migration and rejoin require the unified 6000 frame ceiling'}
if($RemotePair -and !$lobbyEvents){throw 'RemotePair is only available for the zero-frame lobby observation'}
if($LobbyStall -and !$lobbyEvents){throw 'LobbyStall requires lobby-events'}
$nodes=if($RemotePair){'B','C'}else{'A','B','C'}
$creator=$nodes[0]
if($SteamIds.Count -ne $nodes.Count -or @($SteamIds|Select-Object -Unique).Count -ne $nodes.Count -or @($SteamIds|Where-Object {$_ -notmatch '^[1-9][0-9]+$'}).Count){throw "Distinct SteamIDs required in $nodes order"}
$repo=Split-Path -Parent $PSScriptRoot
if($UnifiedShop){
 if(!$lobbyEvents -and ($Rounds -ne 1 -or $LockstepFrames -notin @(600,6000) -or $FaultMode -notin @('none','leave-c-shop2','leave-c-kickoff2','handoff-shop2','handoff-rejoin','rejoin-after-loss','handoff-shop3','handoff-chain','loss-cutoff','loss-successor','loss-auto','loss-settlement','loss-final') -or $AuthMode -ne 'auth-gate-only')){
  throw 'UnifiedShop requires -Rounds 1 -LockstepFrames 600 (baseline, loss-auto, loss-successor or loss-cutoff) or 6000 (match ceiling) -AuthMode auth-gate-only'
 }
 if($LockstepFrames -eq 6000 -and $TimeoutSeconds -lt 220){throw 'Allow 220+ seconds for auth, match and release'}
 if(!$OutputRoot){$OutputRoot=Join-Path $repo 'target/steam-unified-shop'}
}
if(!$OutputRoot){$OutputRoot=Join-Path $repo 'target/steam-phase1'}
New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
$OutputRoot=(Resolve-Path $OutputRoot).Path
$example=if($LockstepFrames){'steam_lockstep'}else{'steam_phase1'}
$reporter=if($LockstepFrames){'steam-lockstep-report.py'}else{'steam-phase1-report.py'}
$exe=Join-Path $repo "target/debug/examples/$example.exe"
if($UnifiedShop){
 $example='steam_unified'
 $reporter=if($lobbyEvents){'steam-lobby-events-report.py'}else{'steam-unified-report.py'}
 Push-Location $repo
 try{
  $build=& cargo test --locked --offline -p client --features steam --no-run --message-format=json
  if($LASTEXITCODE){throw 'Failed to build the opt-in test binary'}
  $tests=@($build | ForEach-Object {$_ | ConvertFrom-Json} | Where-Object {$_.target.name -eq 'client' -and $_.profile.test -and $_.executable})
  if($tests.Count -ne 1){throw 'Expected one client test binary'}
  $exe=$tests[0].executable
  $oldPath=$env:Path
  try{
   $env:Path=(Join-Path $repo 'target/debug')+';'+$oldPath
   $list=& $exe --list --ignored
  }finally{$env:Path=$oldPath}
  if($LASTEXITCODE -or !($list -match '^steam::timeline::opening::trial::live::steam_trio: test$')){throw 'Missing unified Steam test'}
 }finally{Pop-Location}
}
$dll=Join-Path $repo 'target/debug/steam_api64.dll'
if(!(Test-Path $exe) -or !(Test-Path $dll)){throw 'Build example and stage steam_api64.dll first'}
$commit=git -C $repo rev-parse HEAD
$dirty=[bool](git -C $repo status --porcelain)
$opt=@('-C','-o','BatchMode=yes','-o','StrictHostKeyChecking=yes','-o','ConnectTimeout=5','-o','ServerAliveInterval=5','-o','ServerAliveCountMax=2')
$script:phase='initialization'
$script:controllerWatch=[Diagnostics.Stopwatch]::StartNew()
function ControlEvent($event,$detail){
 if(!$script:root){return}
 $row=@{event=$event;utc=[datetime]::UtcNow.ToString('o');mono_ms=$script:controllerWatch.ElapsedMilliseconds;run_id=$script:rid;phase=$script:phase;detail=$detail}
 # Never let a busy event log prevent Release, cleanup, or evidence collection.
 # Keep the failed rows separately in controller.json and fail control at the end.
 try {
  $line=$row|ConvertTo-Json -Compress -Depth 8
  [IO.File]::AppendAllText("$script:root/controller-events.jsonl",$line+[Environment]::NewLine)
 }catch{
  $script:logFailures.Add(@{row=$row;error=$_.Exception.Message})
  $script:overall=1
 }
}
function Remote($node,$command){
 $begin=[datetime]::UtcNow.ToString('o');$watch=[Diagnostics.Stopwatch]::StartNew()
 ControlEvent ssh_start @{node=$node;command=$command;start_utc=$begin}
 $out=& ssh @opt "PC-$node" $command;$code=$LASTEXITCODE
 ControlEvent ssh_end @{node=$node;command=$command;start_utc=$begin;end_utc=[datetime]::UtcNow.ToString('o');duration_ms=$watch.ElapsedMilliseconds;exit_code=$code}
 if($code -ne 0){throw "SSH $node failed ($code)"};$out
}
function Put($node,$file,$name){
 ControlEvent scp_start @{node=$node;file=$name;direction='deploy'}
 & scp @opt -q $file ("PC-{0}:{1}/{2}" -f $node,$script:rid,$name);$code=$LASTEXITCODE
 ControlEvent scp_end @{node=$node;file=$name;direction='deploy';exit_code=$code}
 if($code -ne 0){throw "SCP $node failed"}
}
function Status($n){if($n -eq 'A'){$s=& powershell -NoProfile -ExecutionPolicy Bypass -File "$script:root/A/node.ps1" -Action Status}else{$s=Remote $n "powershell -NoProfile -ExecutionPolicy Bypass -File $script:rid\node.ps1 -Action Status"}; $s|ConvertFrom-Json}
function Signal($name,$value){
 $script:phase="signal_$name";ControlEvent signal @{name=$name;value=$value}
 $source=if($RemotePair){$script:root}else{"$script:root/A"}
 Set-Content "$source/$name.tmp" $value -Encoding ascii
 Move-Item "$source/$name.tmp" "$source/$name"
 foreach($n in 'B','C'){Put $n "$source/$name" "$name.tmp";Remote $n "cmd /d /c move /y $script:rid\$name.tmp $script:rid\$name" | Out-Null}
}
function WaitAll($field){
 $script:phase="wait_$field"
 do{
  $all=$true
  foreach($n in $nodes){$s=Status $n;if($null -ne $s.exit){throw "$n exited $($s.exit) waiting for $field"};if(!$s.$field){$all=$false}}
  if($all){return}
  if([datetime]::UtcNow -gt $script:deadline){throw "Controller deadline waiting for $field"}
  Start-Sleep -Milliseconds 250
 }while($true)
}
$overall=0
for($round=1;$round -le $Rounds;$round++){
 $prefix=if($UnifiedShop -or $LockstepFrames){'lockstep'}else{'phase1'}
 $script:rid=$prefix+'-'+[datetime]::UtcNow.ToString('yyyyMMddTHHmmss')+'-'+[guid]::NewGuid().ToString('N').Substring(0,8)
 $script:root=Join-Path $OutputRoot $rid
 $script:logFailures=New-Object 'System.Collections.Generic.List[object]'
 New-Item -ItemType Directory $root | Out-Null
 $sources=@{}
 if($UnifiedShop){
  $files=@('Cargo.lock','Cargo.toml','client/src/main.rs','client/src/steam.rs','net/src/unified.rs','net/src/lockstep.rs','net/src/proto.rs','game-core/src/shop.rs','game-core/src/netcode.rs','game-core/src/meta.rs','net-steam/src/transport_steam.rs','net-steam/src/session.rs','tools/steam-phase1.ps1','tools/steam-phase1-node.ps1','tools/steam-output-capture.cs',"tools/$reporter",'client/src/steam/timeline.rs')
  $files+=@('net-steam/src/lobby_chat.rs','net-steam/src/lib.rs','net-steam/src/lobby_member.rs','net-steam/src/steam_diagnostics.rs','game-core/src/lib.rs','game-core/src/world_ser.rs','net/src/frame.rs','client/src/shop_input.rs','client/src/shop_input/tests.rs')
  $files+=@(Get-ChildItem "$repo/client/src/steam/timeline" -Recurse -File -Filter '*.rs' | ForEach-Object {$_.FullName.Substring($repo.Length+1).Replace('\','/')})
 }else{
  $files=@("net-steam/examples/$example.rs",'net/src/lockstep.rs','net/src/proto.rs','net-steam/src/transport_steam.rs','net-steam/src/session.rs','game-core/src/netcode.rs','tools/steam-phase1.ps1','tools/steam-phase1-node.ps1','tools/steam-output-capture.cs',"tools/$reporter",'Cargo.lock','net-steam/src/steam_diagnostics.rs','net-steam/examples/steam_lockstep/diagnostics.rs','net-steam/examples/steam_lockstep/network_debug.rs','net-steam/examples/steam_lockstep/readiness.rs')
 }
 foreach($file in $files){$sources[$file]=(Get-FileHash (Join-Path $repo $file)).Hash}
 foreach($file in $sources.Keys){
  $snapshot=Join-Path "$root/executed-sources" $file
  New-Item -ItemType Directory -Path (Split-Path -Parent $snapshot) -Force | Out-Null
  Copy-Item -LiteralPath (Join-Path $repo $file) -Destination $snapshot
  if((Get-FileHash $snapshot).Hash -ne $sources[$file]){throw "Source changed while snapshotting: $file"}
 }
 $manifest=@{run_id=$rid;app_id=908660;commit=$commit;dirty=$dirty;ids=$SteamIds;exe_sha256=(Get-FileHash $exe).Hash;dll_sha256=(Get-FileHash $dll).Hash;round=$round;utc=[datetime]::UtcNow.ToString('o');example=$example;target_frames=$LockstepFrames;timeout_seconds=$TimeoutSeconds;source_sha256=$sources;fault_mode=$FaultMode;auth_mode=$AuthMode;auth_preflight_timeout_seconds=90;diagnostic_window_seconds=45}
 if($FaultMode -eq 'loss-settlement'){$manifest.settlement_policy='replace-tail-v1'}
 if($lobbyEvents){$manifest.nodes=$nodes;$manifest.lobby_stall=[bool]$LobbyStall}
 if($scheduledMatch){$manifest.capture_terminal=$true;$manifest.scheduled_rounds=$ScheduledRounds}
 $manifest | ConvertTo-Json | Set-Content "$root/manifest.json" -Encoding utf8
 ControlEvent controller_entry @{entry_utc=$controllerEntryUtc;time_basis='PowerShell script entry, not Codex invocation or approval'}
 git -C $repo status --porcelain | Set-Content "$root/git-status.txt" -Encoding utf8
 Write-Output "RUN $rid"
 $launchAttempts=@();$local=$null;$reason='';$script:phase='deploy';$diagnosticWindow=$null
 try{
  foreach($n in $nodes){
   New-Item -ItemType Directory "$root/$n" | Out-Null
   Copy-Item $exe "$root/$n/$example.exe"
   Copy-Item $dll "$root/$n/steam_api64.dll"
   Copy-Item "$PSScriptRoot/steam-phase1-node.ps1" "$root/$n/node.ps1"
   Copy-Item "$PSScriptRoot/steam-output-capture.cs" "$root/$n/steam-output-capture.cs"
   @{run_id=$rid;node=$n;commit=$commit;ids=$SteamIds;timeout=$TimeoutSeconds;example=$example;frames=$LockstepFrames;exe_sha256=$manifest.exe_sha256;dll_sha256=$manifest.dll_sha256;fault_mode=$FaultMode;auth_mode=$AuthMode;scheduled_rounds=$manifest.scheduled_rounds;lobby_stall=$manifest.lobby_stall}|ConvertTo-Json|Set-Content "$root/$n/config.json" -Encoding utf8
   Set-Content "$root/$n/steam_appid.txt" 908660 -Encoding ascii
   if($n -ne 'A'){
    Remote $n "cmd /d /c mkdir $rid" | Out-Null
    foreach($f in @("$example.exe",'steam_api64.dll','node.ps1','steam-output-capture.cs','config.json','steam_appid.txt')){Put $n "$root/$n/$f" $f}
   }
  }
  $script:deadline=[datetime]::UtcNow.AddSeconds($TimeoutSeconds+15)
  $script:phase='start_nodes'
  # A lost SSH acknowledgement may still mean a running worker. Mere deployment cannot.
  foreach($n in 'B','C'){
   $launchAttempts+=$n
   Remote $n "powershell -NoProfile -ExecutionPolicy Bypass -File $rid\node.ps1 -Action Start" | Out-Null
  }
  if(!$RemotePair){
   $launchAttempts+='A'
   $local=Start-Process powershell -WindowStyle Hidden -PassThru -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',('"{0}/A/node.ps1"' -f $root),'-Action','Worker')
  }
  do{$s=Status $creator;if($null -ne $s.exit){throw "$creator exited before lobby"};if($s.lobby){break};if([datetime]::UtcNow -gt $deadline){throw 'Lobby deadline'};Start-Sleep -Milliseconds 300}while($true)
  Signal join $s.lobby
  WaitAll ready
  Signal go ok
  WaitAll complete
  Signal release ok
  do{
   $done=$true;foreach($n in $nodes){$s=Status $n;if($null -eq $s.exit){$done=$false}elseif($s.exit -ne 0){throw "$n exited $($s.exit)"}}
   if($done){break};if([datetime]::UtcNow -gt $deadline){throw 'Exit deadline'};Start-Sleep -Milliseconds 300
  }while($true)
 }catch{
  $reason=[string]$_;Write-Output "FAIL $reason";$overall=1
  ControlEvent controller_failure @{reason=$reason}
  # No SSH retries or stop/release during this bounded observation window.
  if($launchAttempts.Count){
   $script:phase='diagnostic_window';$diagnosticWindow=[datetime]::UtcNow.ToString('o')
   ControlEvent diagnostic_window_start @{seconds=45;reason=$reason}
   $drainWatch=[Diagnostics.Stopwatch]::StartNew()
   while($drainWatch.Elapsed.TotalSeconds -lt 45){Start-Sleep -Milliseconds 500}
   ControlEvent diagnostic_window_end @{elapsed_ms=$drainWatch.ElapsedMilliseconds}
  }
 }
 finally{
  $script:phase='cleanup';ControlEvent cleanup_start @{}
  if('A' -in $launchAttempts){& powershell -NoProfile -ExecutionPolicy Bypass -File "$root/A/node.ps1" -Action Stop}
  foreach($n in $launchAttempts){
   if($n -eq 'A'){continue}
   try{Remote $n "powershell -NoProfile -ExecutionPolicy Bypass -File $rid\node.ps1 -Action Stop" | Out-Null}catch{$reason+="; cleanup $n : $_";$overall=1}
    $logs=@('events.jsonl','result.json','exit.txt','stderr.log','console.log','output-capture.jsonl','artifacts.json','worker-events.jsonl')
    if($UnifiedShop){$logs+=@('frames.bin','pid.txt')}
    if($manifest.capture_terminal -or $FaultMode -eq 'loss-final'){$logs+='terminal.bin'}
    if($FaultMode -eq 'loss-final' -and $n -eq 'B'){$logs+='terminal-notice.bin'}
    if($FaultMode -eq 'loss-auto' -or ($n -eq 'C' -and $FaultMode -in @('leave-c-shop2','leave-c-kickoff2','rejoin-after-loss','loss-cutoff','loss-successor','loss-settlement'))){$logs+='recovered.bin'}
    foreach($f in $logs){
    ControlEvent scp_start @{node=$n;file=$f;direction='collect'}
    & scp @opt -q ("PC-{0}:{1}/{2}" -f $n,$rid,$f) "$root/$n/$f";$scpCode=$LASTEXITCODE
    ControlEvent scp_end @{node=$n;file=$f;direction='collect';exit_code=$scpCode}
    if($scpCode -ne 0){$reason+="; missing $n/$f";$overall=1}
   }
  }
  if($script:logFailures.Count){$reason+="; controller log write failures: $($script:logFailures.Count)"}
  @{error=$reason;launch_attempts=$launchAttempts;log_failures=$script:logFailures.ToArray();diagnostic_window_started=$diagnosticWindow;utc=[datetime]::UtcNow.ToString('o')}|ConvertTo-Json -Depth 10|Set-Content "$root/controller.json" -Encoding utf8
 }
 & python "$PSScriptRoot/$reporter" $root
 if($LASTEXITCODE -ne 0){$overall=1}
 Start-Sleep -Seconds 2
}
exit $overall
