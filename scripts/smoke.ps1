#Requires -Version 7.4
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Binary,
    [switch]$TestService,
    [string]$Installer = (Join-Path $PSScriptRoot '../packaging/windows/install.ps1')
)

$ErrorActionPreference = 'Stop'
$binaryPath = (Get-Item -LiteralPath $Binary).FullName
$work = Join-Path ([IO.Path]::GetTempPath()) ('bess-smoke-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work | Out-Null
$process = $null
$stdout = Join-Path $work 'stdout.log'
$stderr = Join-Path $work 'stderr.log'

function Assert-Smoke([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Wait-DashboardHealth([string]$Origin) {
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    do {
        try {
            if ((Invoke-RestMethod "$Origin/api/health" -TimeoutSec 2).status -eq 'ok') { return }
        } catch {
            Start-Sleep -Milliseconds 200
        }
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Dashboard failed its readiness check at $Origin"
}

function Read-DashboardFrame($Socket, $Token) {
    $buffer = [byte[]]::new(4096)
    $frame = [IO.MemoryStream]::new()
    try {
        do {
            $result = $Socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $Token).GetAwaiter().GetResult()
            if ($result.MessageType -eq [Net.WebSockets.WebSocketMessageType]::Close) { return $null }
            Assert-Smoke ($result.MessageType -eq [Net.WebSockets.WebSocketMessageType]::Text) 'Expected a WebSocket text frame'
            $frame.Write($buffer, 0, $result.Count)
        } until ($result.EndOfMessage)
        return [Text.Encoding]::UTF8.GetString($frame.ToArray()) | ConvertFrom-Json
    } finally {
        $frame.Dispose()
    }
}

function Connect-DashboardSocket([string]$Origin) {
    $socket = [Net.WebSockets.ClientWebSocket]::new()
    $timeout = [Threading.CancellationTokenSource]::new(10000)
    try {
        [void]$socket.ConnectAsync([uri]($Origin.Replace('http:', 'ws:') + '/ws'), $timeout.Token).GetAwaiter().GetResult()
        $hello = Read-DashboardFrame $socket $timeout.Token
        Assert-Smoke ($hello.type -eq 'hello' -and 'demo' -in $hello.sites.id) 'WebSocket topology is missing the simulated site'
        $sample = Read-DashboardFrame $socket $timeout.Token
        Assert-Smoke ($sample.type -eq 'snapshot' -and $sample.site -eq 'demo' -and $sample.online -and $sample.telemetry.pv_power_w -gt 0) 'WebSocket did not receive simulated telemetry'
        return $socket
    } catch {
        $socket.Dispose()
        throw
    } finally {
        $timeout.Dispose()
    }
}

try {
    $data = Join-Path $work 'data'
    $isolatedEnv = @{
        BESS_CONFIG = $null; BESS_BIND = $null; BESS_CONFIG_DIR = $work; BESS_DATA_DIR = $null
        BESS_SHADOW = $null; BESS_STATIC_DIR = $null; RUST_LOG = 'info'
    }
    $process = Start-Process -FilePath $binaryPath -ArgumentList "--bind 127.0.0.1:0 --data-dir `"$data`" run" -Environment $isolatedEnv -WorkingDirectory $work -RedirectStandardOutput $stdout -RedirectStandardError $stderr -PassThru
    $address = $null
    for ($attempt = 0; $attempt -lt 100 -and -not $process.HasExited; $attempt++) {
        $log = Get-Content -LiteralPath $stderr -Raw
        if ($log -match 'Dashboard listening address=(127\.0\.0\.1:\d+)') { $address = $Matches[1]; break }
        Start-Sleep -Milliseconds 100
    }
    Assert-Smoke ([bool]$address) 'Demo did not bind a port'
    Assert-Smoke ($log -match 'DEMO MODE') 'Demo startup message missing'
    $origin = "http://$address"
    Wait-DashboardHealth $origin
    & $binaryPath --bind $address healthcheck
    Assert-Smoke ($LASTEXITCODE -eq 0) 'CLI healthcheck failed'
    $instance = Invoke-RestMethod "$origin/api/instance"
    Assert-Smoke ($instance.demo -and $instance.auth_mode -eq 'open' -and -not $instance.open_access_warning) 'Unexpected demo instance status'
    $index = Invoke-WebRequest "$origin/"
    $fallback = Invoke-WebRequest "$origin/site/demo/history"
    Assert-Smoke ($index.Content -ceq $fallback.Content -and $index.Content -match '<div id="root"') 'SPA fallback or entry point missing'
    Assert-Smoke ($index.Headers['Content-Type'][0] -like 'text/html*' -and $index.Headers['Cache-Control'][0] -eq 'no-cache') 'Invalid SPA headers'
    Assert-Smoke ($index.Content -match 'src="(/assets/[^"]+-[\w-]{8}\.js)"') 'Hashed JavaScript asset missing'
    $assetUrl = $origin + $Matches[1]
    $asset = Invoke-WebRequest $assetUrl
    $tag = $asset.Headers['ETag'][0]
    Assert-Smoke ($asset.Headers['Content-Type'][0] -match '^(text|application)/javascript' -and $asset.Headers['Cache-Control'][0] -match 'immutable' -and $tag.StartsWith('"')) 'Invalid asset MIME type, cache policy or ETag'
    $cached = Invoke-WebRequest $assetUrl -Headers @{ 'If-None-Match' = $tag } -SkipHttpErrorCheck
    Assert-Smoke ($cached.StatusCode -eq 304) 'ETag revalidation did not return 304'
    foreach ($path in @('/api/missing', '/assets/missing.js')) {
        Assert-Smoke ((Invoke-WebRequest "$origin$path" -SkipHttpErrorCheck).StatusCode -eq 404) "Expected 404 for $path"
    }
    Assert-Smoke ((Invoke-WebRequest "$origin/api/plants" -Method Post -SkipHttpErrorCheck).StatusCode -eq 403) 'Demo accepted a write'
    $socket = Connect-DashboardSocket $origin
    $socket.Dispose()

    $python = if ($IsWindows) { 'python' } else { 'python3' }
    @'
import sqlite3
import sys
import time
from pathlib import Path

with sqlite3.connect(Path(sys.argv[1]).resolve().as_uri() + "?mode=ro", uri=True) as db:
    assert db.execute("PRAGMA journal_mode").fetchone()[0] == "wal"
    for _ in range(48):
        count = db.execute("SELECT count(*) FROM telemetry WHERE site='demo'").fetchone()[0]
        if count >= 9:
            print(f"SQLite persisted {count} telemetry rows")
            break
        time.sleep(0.25)
    else:
        raise AssertionError(f"only {count} telemetry rows persisted")
'@ | & $python - (Join-Path $data 'history.db')
    Assert-Smoke ($LASTEXITCODE -eq 0) 'SQLite persistence check failed'
    Write-Output 'Demo, health, SPA routing, asset caching and WebSocket verified'
} catch {
    if (Test-Path -LiteralPath $stderr) { Get-Content -LiteralPath $stderr }
    throw
} finally {
    if ($process) {
        if (-not $process.HasExited) {
            Stop-Process -InputObject $process -Force
            $process.WaitForExit()
        }
        $process.Dispose()
    }
    Remove-Item -LiteralPath $work -Recurse -Force
}

if ($TestService) {
    $state = Join-Path $env:ProgramData 'bess-dashboard'
    $installed = Join-Path $env:ProgramFiles 'bess-dashboard/bess-dashboard.exe'
    $config = Join-Path $state 'config.toml'
    if ((Get-Service 'bess-dashboard' -ErrorAction SilentlyContinue) -or (Test-Path -LiteralPath $state)) {
        throw 'The install smoke test requires a disposable machine with no existing dashboard service or data.'
    }
    try {
        & $Installer -Binary $binaryPath
        $serviceOrigin = 'http://127.0.0.1:8080'
        Wait-DashboardHealth $serviceOrigin
        Assert-Smoke ((Get-Service 'bess-dashboard').Status -eq 'Running') 'Windows service did not start'
        & $installed --config $config healthcheck
        Assert-Smoke ($LASTEXITCODE -eq 0) 'Installed service failed its CLI healthcheck'
        Assert-Smoke (Test-Path -LiteralPath $config) 'Installed config missing'
        $configHash = (Get-FileHash -LiteralPath $config).Hash
        & $Installer -Binary $binaryPath
        Wait-DashboardHealth $serviceOrigin
        Assert-Smoke ((Get-FileHash -LiteralPath $config).Hash -eq $configHash) 'Upgrade changed installed config'
        $socket = Connect-DashboardSocket $serviceOrigin
        $stopTimeout = [Threading.CancellationTokenSource]::new(10000)
        try {
            Stop-Service 'bess-dashboard'
            do { $frame = Read-DashboardFrame $socket $stopTimeout.Token } while ($null -ne $frame)
            Assert-Smoke ((Get-Service 'bess-dashboard').Status -eq 'Stopped') 'Windows service did not stop'
        } finally {
            $stopTimeout.Dispose()
            $socket.Dispose()
        }
    } finally {
        & $Installer -Uninstall
    }
    Assert-Smoke (-not (Get-Service 'bess-dashboard' -ErrorAction SilentlyContinue)) 'Service still registered'
    Assert-Smoke (-not (Test-Path -LiteralPath $installed)) 'Installed executable still exists'
    Assert-Smoke (Test-Path -LiteralPath $config) 'Uninstall removed the existing config'
    Assert-Smoke (Test-Path -LiteralPath (Join-Path $state 'history.db')) 'Uninstall removed SQLite history'
    Write-Output 'Windows service install, upgrade, health, graceful Stop and uninstall verified'
}
