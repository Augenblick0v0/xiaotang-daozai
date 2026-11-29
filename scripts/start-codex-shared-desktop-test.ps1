#requires -Version 7.4
[CmdletBinding()]
param(
    [string] $Adapter,
    [string] $Island,
    [ValidateSet('choice', 'approval')] [string] $Kind = 'choice',
    [string] $RunId,
    [switch] $PrepareOnly,
    [switch] $Waiting
)

$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$testBase = Join-Path $repo 'target/codex-shared-desktop-test'
$newRun = -not $RunId
if ($newRun) { $RunId = [Guid]::NewGuid().ToString('N') }
if ($RunId -notmatch '^[0-9a-f]{32}$') { throw 'RunId 必须是此脚本产生的测试编号' }
$testRoot = Join-Path $testBase $RunId
$testProfile = Join-Path $testRoot 'profile'
$testCodex = Join-Path $testRoot 'codex'
$testWorkspace = Join-Path $testRoot 'workspace'
$marker = Join-Path $testRoot 'ready.json'
$tokenPath = Join-Path $testRoot 'token'
$package = Get-AppxPackage -Name OpenAI.Codex
if (-not $package) { throw '当前用户没有安装商店版 Codex' }
$desktop = Join-Path $package.InstallLocation 'app/ChatGPT.exe'
$realCli = Join-Path $package.InstallLocation 'app/resources/codex.exe'
if (-not $PrepareOnly) {
    if (-not $Adapter) { throw '启动桌面端需要指定独立测试适配器' }
    $adapterExe = (Get-Item -LiteralPath $Adapter).FullName
    if ($adapterExe -eq $realCli -or $adapterExe -eq $desktop -or [IO.Path]::GetExtension($adapterExe) -ne '.exe') {
        throw 'Adapter 必须是独立的测试适配器程序'
    }
}

if ($newRun) {
    [void](New-Item -ItemType Directory -Path $testProfile, $testCodex, $testWorkspace)
    [IO.File]::WriteAllText($tokenPath, [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(32)))
    $python = Get-Command python -CommandType Application | Select-Object -First 1
    $mockScript = Join-Path $PSScriptRoot 'codex-shared-mock.py'
    $arguments = '"{0}" "{1}" --kind {2}' -f $mockScript, $testRoot, $Kind
    if ($Waiting) { $arguments += ' --waiting' }
    $mock = Start-Process -FilePath $python.Source -ArgumentList $arguments -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput (Join-Path $testRoot 'mock-events.jsonl') `
        -RedirectStandardError (Join-Path $testRoot 'mock-errors.log')
    $mockReady = Join-Path $testRoot 'mock-ready.json'
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while (-not (Test-Path -LiteralPath $mockReady)) {
        if ($mock.HasExited -or [DateTime]::UtcNow -ge $deadline) { throw "测试服务启动失败，请查看 $testRoot 下的 mock-errors.log" }
        Start-Sleep -Milliseconds 50
    }
    $start = Get-Content -LiteralPath $mockReady -Raw | ConvertFrom-Json
    $start | Add-Member -NotePropertyName mockPid -NotePropertyValue $mock.Id
    $start | Add-Member -NotePropertyName desktopPid -NotePropertyValue $null
    $start | ConvertTo-Json | Set-Content -LiteralPath $marker -Encoding utf8
}
if (-not (Test-Path -LiteralPath $marker)) { throw '测试目录缺少启动记录' }
$state = Get-Content -LiteralPath $marker -Raw | ConvertFrom-Json
if ($state.url -notmatch '^ws://127\.0\.0\.1:[0-9]{1,5}/rpc$' -or -not (Get-Process -Id $state.mockPid -ErrorAction SilentlyContinue)) {
    throw '测试服务已结束或地址无效'
}
if ($Island -and (-not $state.islandPid -or -not (Get-Process -Id $state.islandPid -ErrorAction SilentlyContinue))) {
    $islandExe = (Get-Item -LiteralPath $Island).FullName
    $islandProfile = Join-Path $testRoot 'island'
    $records = Join-Path $islandProfile 'local-plugins'
    [void](New-Item -ItemType Directory -Path $records -Force)
    $sample = Join-Path $repo 'spike/examples/codex-tasks'
    $manifest = Join-Path $sample 'plugin.json'
    $record = @{
        origin = $manifest; enabled = $true; codex_tasks_granted = $true; values = @{}; storage = $null
        package = @{
            manifest = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
            source = [IO.File]::ReadAllText((Join-Path $sample 'main.js'))
            cover = [Convert]::ToBase64String([IO.File]::ReadAllBytes((Join-Path $sample 'cover.png')))
        }
    }
    $record | ConvertTo-Json -Depth 20 -Compress | Set-Content -LiteralPath (Join-Path $records 'local-example.codex-tasks.json') -Encoding utf8
    @('visible_pages=00000000000', 'island_offset=-60', 'pet=0', 'avoid_browsers=0', 'hide_fullscreen=0', 'mail_enabled=0', 'clipboard_history=0', 'notifications=0') |
        Set-Content -LiteralPath (Join-Path $islandProfile 'settings.txt') -Encoding utf8
    $launch = [Diagnostics.ProcessStartInfo]::new($islandExe)
    $launch.UseShellExecute = $false
    $launch.Environment['DAOZAI_DATA_DIR'] = $islandProfile
    $launch.Environment['DAOZAI_CODEX_APP_SERVER_URL'] = $state.url
    $launch.Environment['DAOZAI_CODEX_APP_SERVER_TOKEN_FILE'] = $tokenPath
    $launch.ArgumentList.Add('--sdk-profile-island')
    $testIsland = [Diagnostics.Process]::Start($launch)
    $state | Add-Member -NotePropertyName islandPid -NotePropertyValue $testIsland.Id -Force
    $state | ConvertTo-Json | Set-Content -LiteralPath $marker -Encoding utf8
}
if (-not $PrepareOnly) {
    if ($state.desktopPid -and (Get-Process -Id $state.desktopPid -ErrorAction SilentlyContinue)) {
        throw '指定的测试客户端正在运行'
    }
    $testEnvironment = @{}
    foreach ($entry in (Get-ChildItem Env:)) {
        if ($entry.Name -match '^(CODEX_|OPENAI_|CHATGPT_|DAOZAI_CODEX_|ELECTRON_RUN_AS_NODE$)') { $testEnvironment[$entry.Name] = $null }
    }
    $testEnvironment['CODEX_HOME'] = $testCodex
    $testEnvironment['CODEX_ELECTRON_USER_DATA_PATH'] = $testProfile
    $testEnvironment['CODEX_CLI_PATH'] = $adapterExe
    $testEnvironment['DAOZAI_CODEX_APP_SERVER_URL'] = $state.url
    $testEnvironment['DAOZAI_CODEX_APP_SERVER_TOKEN_FILE'] = $tokenPath
    $testEnvironment['DAOZAI_CODEX_REAL_CLI'] = $realCli
    $testEnvironment['HTTP_PROXY'] = 'http://127.0.0.1:9'
    $testEnvironment['HTTPS_PROXY'] = 'http://127.0.0.1:9'
    $testEnvironment['ALL_PROXY'] = 'http://127.0.0.1:9'
    $testEnvironment['NO_PROXY'] = '127.0.0.1,localhost'
    $arguments = @(
        ('"--user-data-dir={0}"' -f $testProfile), '--disable-background-networking',
        '--proxy-server=http://127.0.0.1:9', '--proxy-bypass-list=127.0.0.1', '--disable-gpu', '--disable-extensions',
        '--remote-debugging-address=127.0.0.1', '--remote-debugging-port=0', '--force-renderer-accessibility',
        ('codex://threads/{0}' -f [Guid]::Parse($state.thread))
    )
    $timestamp = [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss')
    $client = Start-Process -FilePath $desktop -WorkingDirectory $testWorkspace -Environment $testEnvironment `
        -ArgumentList $arguments -PassThru `
        -RedirectStandardOutput (Join-Path $testRoot "desktop-$timestamp.out.log") `
        -RedirectStandardError (Join-Path $testRoot "desktop-$timestamp.err.log")
    $state.desktopPid = $client.Id
    $state | ConvertTo-Json | Set-Content -LiteralPath $marker -Encoding utf8
}
[PSCustomObject]@{
    RunId = $RunId
    TestRoot = $testRoot
    DesktopPid = $state.desktopPid
    IslandPid = $state.islandPid
    MockPid = $state.mockPid
    ThreadId = $state.thread
    TurnId = $state.turn
    AppServerUrl = $state.url
    TokenFile = $tokenPath
    MockEvents = Join-Path $testRoot 'mock-events.jsonl'
}
