# ============================================================================
#  Steam 发布编译脚本（SteamPipe / steamcmd）
#
#  用途：把 client 编译成 release，收集产物（exe + steam_api64.dll），
#        生成 app_build VDF，再调用 steamcmd 上传到 Steam 后台。
#
#  用法：
#     powershell -ExecutionPolicy Bypass -File publish.ps1 -SteamUser xvzan  # 【推荐】编译+上传构建（不改线上）
#     powershell -ExecutionPolicy Bypass -File publish.ps1 -BuildOnly        # 只编译+收集产物，不上传
#     powershell -ExecutionPolicy Bypass -File publish.ps1 -SetLive <branch> # 上传并把构建设为 <branch> 上线
#     powershell -ExecutionPolicy Bypass -File publish.ps1 -Target demo      # 【demo】试玩版：AppID 1042120 / Depot 1042121
#     powershell -ExecutionPolicy Bypass -File publish.ps1 -Target demo -BuildOnly   # 只看 demo 的 staging 内容
#
#  -Target full（默认）/ demo 只差：AppID、DepotID、编译期 feature（`client/demo` → AppID 1042120 且关工坊/成就/天梯）。
#  两个版本应用同一个 commit 出包（协议一致）；具体差异见 STEAM_DEMO_PLAN.md。
#
#  默认只上传、不设分支上线（本 app 的 `default` 分支拒绝 steamcmd SetLive，会报 Failure）：
#  上传后到 Steamworks「Builds」页用下拉把新构建设到 default 上线（owner 在网页可操作）。
#  非默认分支（beta）的 SetLive 是可行的，可全自动。
#     powershell -ExecutionPolicy Bypass -File publish.ps1 -SteamUser xvzan # 非交互（靠已缓存登录态登录）
#
#  前置：
#    1) 已装 steamcmd（见 $SteamCmd），或让脚本从官网下载。
#    2) 到 Steamworks 后台创建应用，AppID=908660，建好 Depot（记下 DepotID）。
#    3) 填下面的配置节：$DepotId / $SteamUser（凭据用环境变量，别写死进脚本！）
#
#  注意：
#    - AppID 的三种位置各管各的（见文件头注释 / 说明文档）：
#        代码 const APP_ID        -> 运行时 init_app（非 Steam 启动时兜底）
#        steam_appid.txt          -> 本地直接跑 exe 的开发调试用，发布版【不打包】
#        本脚本的 VDF "AppID"     -> 真正"发布上传"绑定 appid 的地方
#    - 本脚本只负责编译+上传；实际发布操作会改动线上分支，运行前请再三确认
#      SetLive / DepotID / 凭据无误。
# ============================================================================

[CmdletBinding()]
param(
    # 上传后设为哪个分支上线；**留空（默认）= 只上传构建、不改线上**（之后网页手动上线）。
    # 注意 Steam 默认主分支名是 `default`（不是 public）；本 app 的 default 拒绝 steamcmd
    # SetLive（报 Failure），故默认留空。要自动上线非默认分支（如 beta）就传分支名。
    [string]$SetLive = '',
    # 显式声明「只提交构建、不设分支上线」（与 SetLive 留空等价，语义更清楚）。
    [switch]$NoSetLive,
    # 只编译+收集产物，不调用 steamcmd 上传（用于本地检查 staging 内容）。
    [switch]$BuildOnly,
    # 新候选包使用独立目录，保留已有 staging。
    [ValidatePattern('^steam-rc-[A-Za-z0-9-]+$')] [string]$CandidateName,
    # Steam 登录账号（非交互用；留空则读 $env:STEAM_USER，再留空则交互询问）。
    [string]$SteamUser = '',
    # 可选：覆盖默认的 steamcmd.exe 路径。
    [ValidateSet('full', 'demo')] [string]$Target = 'full'
)

$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot

# ----------------------------------------------------------------------------
# 配置节（需自行填写 / 覆盖）
# ----------------------------------------------------------------------------
# demo / 正式版只差三样：AppID、DepotID、编译期 feature（`client/demo` → AppID 1042120 + 关工坊/成就/天梯）。
# Steamworks 后台前提（demo）：1042120 下建好 Depot（1042121）、并与 908660 建立 “Demo of app” 关联。
if ($Target -eq 'demo') {
    $AppId        = 1042120
    $DepotId      = 1042121
    $Features     = 'client/demo,client/unified-ffa,client/gui'
    $StagingName  = 'steam-pipe-demo'
    $BuildLabel   = 'demo'
} else {
    $AppId        = 908660
    # Depot ID = 908661「Circle Brawl Content」（当前仅 Windows，语言 = 所有语言）。
    # 未来加 Linux 等平台：为每个平台各新建一个 depot，并在 VDF 的 Depots 里列出多个。
    $DepotId      = 908661
    $Features     = 'client/unified-ffa,client/gui'
    $StagingName  = 'steam-pipe'
    $BuildLabel   = 'full'
}

# Steam 登录账号（带 bot 的账号）。
# 出于安全考虑，本脚本不再把密码写进命令行（同机任意进程可读命令行参数）。
# 改用 steamcmd 已缓存的登录态：先手动跑一次 `steamcmd +login <账号>`，
# 凭据写入 loginusers.vdf 后即可只用账号名登录。账号可用 $env:STEAM_USER 注入。
if (-not $SteamUser -and $env:STEAM_USER) { $SteamUser = $env:STEAM_USER }

# steamcmd 位置；为空时自动探测常见路径，找不到则提示从官网下载。
# 仓库根（git 根）是 rust_remake 的上一级（含 steam_api64.dll / steam_appid.txt），
# steamcmd.exe 放在仓库根\steamcmd\ 下，符合 run-steam.ps1 对“根目录”的约定。
# 说明：SteamCMD 会把登录缓存写到它自己的配置目录里（常见是 steamcmd\config / steamcmd\Steam\config），
# 这样同一台机器上的后续运行可以复用已保存的登录状态，而不是每次都要求输入密码。
if (-not $SteamCmdExe) {
    $root = Split-Path $PSScriptRoot -Parent
    $SteamCmdExe = Join-Path $root 'steamcmd\steamcmd.exe'
}
$SteamCmdRoot = Split-Path $SteamCmdExe -Parent
$SteamCmdConfigDir = Join-Path $SteamCmdRoot 'config'
if (-not $BuildOnly -and -not (Test-Path $SteamCmdConfigDir)) {
    New-Item -ItemType Directory -Path $SteamCmdConfigDir -Force | Out-Null
}
# ----------------------------------------------------------------------------

if ($CandidateName) { $StagingName = $CandidateName }
$Staging = Join-Path $PSScriptRoot "target\$StagingName"
if ($CandidateName -and (Test-Path -LiteralPath $Staging)) {
    throw "Candidate staging already exists: $Staging"
}
$Content = Join-Path $Staging 'content'
$OutDir  = Join-Path $Staging 'output'
$Vdf     = Join-Path $Staging "app_build_$AppId.vdf"

Write-Host "== 1/4 cargo build --release (client + $Features) [target=$Target] ==" -ForegroundColor Cyan
# 注意：native 命令的 stderr（如 cargo 编译进度）在 PS5.1+$ErrorActionPreference='Stop' 下若被
# 2>&1 重定向会误报为 NativeCommandError。这里不重定向，让输出直接透传，失败靠 $LASTEXITCODE 判断。
# `client/gui` = 发布版 GUI 子系统（不弹命令行窗口）；详见 client/Cargo.toml 的 gui feature 注释。
# Keep release packages separate from manual builds and archived test runs.
$BuildRoot = Join-Path $PSScriptRoot 'target\steam-release-build'
& cargo build --locked --release -p client --features $Features --target-dir $BuildRoot
if ($LASTEXITCODE -ne 0) { Write-Host '[FAIL] build 失败' -ForegroundColor Red; Pop-Location; exit 1 }

# ----------------------------------------------------------------------------
# 收集产物到 content/
# ----------------------------------------------------------------------------
Write-Host '== 2/4 收集产物到 staging ==' -ForegroundColor Cyan
if (Test-Path $Content) { Remove-Item $Content -Recurse -Force }
New-Item -ItemType Directory -Path $Content -Force | Out-Null
New-Item -ItemType Directory -Path $OutDir  -Force | Out-Null

# exe
$exe = Join-Path $BuildRoot 'release\client.exe'
if (-not (Test-Path $exe)) { Write-Host "[FAIL] 找不到 $exe" -ForegroundColor Red; Pop-Location; exit 1 }
Copy-Item $exe (Join-Path $Content 'client.exe') -Force
Write-Host "[ok] client.exe"

# 校验发布版是 GUI 子系统（subsystem=2，不弹命令行窗口）。这是发布版的关键体验要求。
try {
    $fs = [System.IO.File]::OpenRead((Join-Path $Content 'client.exe'))
    $br = [System.IO.BinaryReader]::new($fs)
    $fs.Seek(0x3c, [System.IO.SeekOrigin]::Begin) | Out-Null
    $peOff = $br.ReadInt32()
    $fs.Seek($peOff + 24 + 68, [System.IO.SeekOrigin]::Begin) | Out-Null
    $sub = $br.ReadUInt16()
    $br.Dispose(); $fs.Dispose()
    # 2=IMAGE_SUBSYSTEM_WINDOWS_GUI（无命令行窗口）；3=IMAGE_SUBSYSTEM_WINDOWS_CUI（弹命令行窗口）
    if ($sub -eq 2) {
        Write-Host '[ok] 发布版为 GUI 子系统（不弹命令行窗口）' -ForegroundColor Green
    } else {
        throw "Invalid client PE subsystem $sub. Expected Windows GUI."
    }
} catch {
    throw "GUI verification failed: $_"
}

# steam_api64.dll（从 steamworks-sys 的编译输出目录找；找不到就提示手放一个）
$dllCands = @(
    (Join-Path $BuildRoot 'release\build\steamworks-sys-*\out\steam_api64.dll'),
    (Join-Path (Split-Path $PSScriptRoot -Parent) 'steam_api64.dll'),
    (Join-Path $PSScriptRoot 'steam_api64.dll')
)
$dll = $dllCands | Where-Object { Test-Path $_ } | Select-Object -First 1
if ($dll) {
    $copies = @(Get-Item -Path $dll -ErrorAction Stop)
    $dllHashes = @($copies | Get-FileHash -Algorithm SHA256 | Select-Object -ExpandProperty Hash -Unique)
    if ($dllHashes.Count -ne 1) { throw 'Ambiguous Steam DLL builds. Check the release build directory.' }
    Copy-Item -LiteralPath $copies[0].FullName -Destination (Join-Path $Content 'steam_api64.dll') -Force
    Write-Host "[ok] steam_api64.dll"
} else {
    throw 'Missing steam_api64.dll'
}

# 完整 CJK 字体：随 exe 分发（运行时从 exe 同目录加载，不内联进二进制）。
# 字体 = LXGW 文楷 Mono Lite（Medium）。已移除内联回退——缺失时客户端会直接报错启动失败。
$fontName = 'LXGWWenKaiMonoLite-Medium.ttf'
$font = Join-Path $PSScriptRoot "assets/fonts/$fontName"
if (Test-Path $font) {
    Copy-Item $font (Join-Path $Content $fontName) -Force
    Write-Host "[ok] $fontName"
} else {
    throw "Missing assets/fonts/$fontName"
}
# SIL OFL-1.1 要求字体随附许可文本：$fontName 是 LXGW 文楷（LXGW WenKai），
# 商用/再分发均允许，但必须一并打包许可说明，否则违反开源字体许可。
$lic = Join-Path $PSScriptRoot 'assets/fonts/FONT_LICENSE.md'
if (Test-Path $lic) {
    Copy-Item $lic (Join-Path $Content 'FONT_LICENSE.md') -Force
    Write-Host '[ok] FONT_LICENSE.md (OFL-1.1)'
} else {
    throw 'Missing assets/fonts/FONT_LICENSE.md'
}

# 【发布版刻意不复制 steam_appid.txt】—— 玩家从 Steam 客户端启动，无需该文件。

# Verify the actual staged EXE, independently of the Cargo feature arguments.
$protocol = 119
$demoFlag = ($Target -eq 'demo').ToString().ToLowerInvariant()
$expected = "app_id=$AppId protocol=$protocol unified_ffa=true demo=$demoFlag steam=true gui=true"
$identity = (& (Join-Path $Content 'client.exe') --steam-build-info | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $identity -cne $expected) {
    throw "Package mismatch. Expected '$expected', got '$identity' (exit $LASTEXITCODE)."
}
Write-Host "[ok] $identity"
$files = @(Get-ChildItem -LiteralPath $Content -File | Sort-Object Name | ForEach-Object {
    [ordered]@{name=$_.Name; sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash}
})
[ordered]@{
    app_id=$AppId; depot_id=$DepotId; protocol=$protocol; edition=$BuildLabel
    features=@($Features.Split(',') -replace '^client/', ''); identity=$identity; files=$files
} | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $Staging 'manifest.json') -Encoding Ascii

Write-Host "`n--- staging content 内容 ---"
Get-ChildItem $Content | Select-Object Name, Length | Format-Table -AutoSize

if ($BuildOnly) {
    Write-Host "`n[BuildOnly] 已编译+收集完成，未上传。" -ForegroundColor Green
    Pop-Location; exit 0
}

# ----------------------------------------------------------------------------
# 生成 app_build VDF
# ----------------------------------------------------------------------------
Write-Host '== 3/4 生成 app_build VDF ==' -ForegroundColor Cyan
if ($DepotId -eq 'REPLACE_WITH_YOUR_DEPOT_ID') {
    Write-Host '[FAIL] 请先填写脚本顶部 $DepotId（Steamworks 后台的 Depot ID）。' -ForegroundColor Red
    Pop-Location; exit 1
}

$esc = { param($p) ($p -replace '\', '\\') -replace '"', '\"' }
# VDF 里路径要用 /，避免反斜杠转义坑。
$contentRoot = ($Content -replace '\\', '/')
$outRoot     = ($OutDir  -replace '\\', '/')

# SetLive 行：-NoSetLive / 留空时不写入（只提交构建，不上线到分支）。
if ($NoSetLive) { $SetLive = '' }
$setLiveLine = if ($SetLive) { "`t`"SetLive`" `"$SetLive`"" } else { '' }
if (-not $SetLive) {
    Write-Host '[info] 不设分支上线（仅提交构建）；随后到 Steamworks「构建设置」页手动上线。' -ForegroundColor Yellow
}

$vdfBody = @"
"AppBuild"
{
	"AppID" "$AppId"
	"Desc" "rust_remake $BuildLabel build ($(Get-Date -Format 'yyyy-MM-dd HH:mm'))"
	"BuildOutput" "$outRoot"
	"ContentRoot" "$contentRoot"
$setLiveLine
	"Depots"
	{
		"$DepotId"
		{
			"FileMapping"
			{
				"LocalPath" "*"
				"DepotPath" "."
				"recursive" "1"
			}
		}
	}
}
"@
$vdfBody | Set-Content -Path $Vdf -Encoding UTF8
Write-Host "[ok] $Vdf"
Write-Host ($vdfBody)

# -----------------------------------------------------------------------------
# 调用 steamcmd 上传
# -----------------------------------------------------------------------------
Write-Host '== 4/4 steamcmd 上传 ==' -ForegroundColor Cyan
Write-Host "[info] SteamCMD 配置目录：$SteamCmdConfigDir"

# 默认不依赖环境变量，而是优先尝试复用 steamcmd 自己的缓存。
# 出于安全考虑，密码绝不进入命令行参数；无缓存时直接提示用户先手动登录以缓存凭据。
if (-not $SteamUser) {
    $SteamUser = Read-Host 'Steam 登录账号（留空时尝试使用已缓存登录态）'
}
$cachedLoginUsers = Join-Path $SteamCmdConfigDir 'loginusers.vdf'
if ($SteamPass) {
    Write-Host '[WARN] 出于安全考虑不再把密码写进命令行（同机任意进程可读命令行）。已忽略。' -ForegroundColor Yellow
    Write-Host '       请先手动运行一次 steamcmd +login <账号>，凭据写入 loginusers.vdf 后本脚本只需 +login <账号>。' -ForegroundColor Yellow
    $SteamPass = ''
}
if (-not $SteamUser) {
    Write-Host '[info] 未提供账号：将尝试直接 +run_app_build（依赖已缓存且未过期的登录态）。' -ForegroundColor Yellow
} elseif (-not (Test-Path $cachedLoginUsers)) {
    # 不直接失败：不同版本的 steamcmd 缓存位置不同（有的写 config/loginusers.vdf，
    # 有的只在 config/config.vdf 的 Accounts 里记住账号）。继续走 +login <账号>，
    # 真无缓存时 steamcmd 自己会提示输入密码，错误更直观。
    Write-Host '[WARN] 未找到 config/loginusers.vdf；将尝试 +login <账号>（若已有缓存登录态应能直接登录，否则 steamcmd 会要求输入密码）。' -ForegroundColor Yellow
}
if (-not (Test-Path $SteamCmdExe)) {
    Write-Host "[FAIL] 找不到 steamcmd：$SteamCmdExe" -ForegroundColor Red
    Write-Host '       从官网下载并解压到仓库根目录的 steamcmd\ 下（与 steam_api64.dll 同级），或用 -SteamCmdExe 指定路径。'
    Pop-Location; exit 1
}

$steamArgs = @()
if ($SteamUser) {
    # 仅传账号名；密码不进命令行，依赖 steamcmd 已缓存登录态。
    $steamArgs += '+login'
    $steamArgs += $SteamUser
}
$steamArgs += '+run_app_build'
$steamArgs += $Vdf
$steamArgs += '+quit'

& $SteamCmdExe @steamArgs
if ($LASTEXITCODE -ne 0) {
    Write-Host '[FAIL] steamcmd 返回非零退出码，请检查凭据 / DepotID / 网络。' -ForegroundColor Red
    Write-Host '       如果缓存失效，手动输入账号/密码即可；SteamCMD 会在：'
    Write-Host "       $SteamCmdConfigDir"
    Write-Host '       生成/更新缓存。'
    Pop-Location; exit 1
}
Write-Host "`n✅ 上传完成。到 Steamworks 后台「Builds」确认，并决定何时设为默认。"
Write-Host "   当前登录缓存目录：$SteamCmdConfigDir"
Pop-Location
