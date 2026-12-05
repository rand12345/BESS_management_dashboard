#Requires -Version 7.4
#Requires -RunAsAdministrator
[CmdletBinding(SupportsShouldProcess)]
param(
    [string]$Binary = (Join-Path $PSScriptRoot '../../bess-dashboard.exe'),
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$serviceName = 'bess-dashboard'
$program = Join-Path $env:ProgramFiles $serviceName
$state = Join-Path $env:ProgramData $serviceName
$installed = Join-Path $program 'bess-dashboard.exe'
$config = Join-Path $state 'config.toml'
$example = Join-Path $state '.env.example'
$service = Get-Service -Name $serviceName -ErrorAction SilentlyContinue

if ($Uninstall) {
    if ($PSCmdlet.ShouldProcess($serviceName, 'Uninstall service and executable')) {
        if ($service) {
            Stop-Service -InputObject $service
            $service.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
            $service.Dispose()
            Remove-Service -Name $serviceName
        }
        if (Test-Path -LiteralPath $installed) {
            Remove-Item -LiteralPath $installed -Force
        }
        if ((Test-Path -LiteralPath $program) -and -not (Get-ChildItem -LiteralPath $program -Force)) {
            Remove-Item -LiteralPath $program
        }
    }
    return
}

$source = (Get-Item -LiteralPath $Binary).FullName
if (-not $PSCmdlet.ShouldProcess($serviceName, 'Install and start Windows service')) {
    return
}
New-Item -ItemType Directory -Path $program, $state -Force | Out-Null
# Use well-known SIDs so this works on Windows in any language.
& icacls.exe $state /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-19:(OI)(CI)M' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'Could not set service data directory permissions' }

$stagedBinary = Join-Path $program ('bess-dashboard-' + [guid]::NewGuid() + '.exe')
try {
    Copy-Item -LiteralPath $source -Destination $stagedBinary
    & $stagedBinary --version
    if ($LASTEXITCODE -ne 0) { throw 'The release executable could not start' }

    if (-not (Test-Path -LiteralPath $config) -or -not (Test-Path -LiteralPath $example)) {
        $staging = Join-Path $state ('.init-' + [guid]::NewGuid())
        try {
            $stagedConfig = Join-Path $staging 'config.toml'
            & $stagedBinary --config $stagedConfig --data-dir $state init
            if ($LASTEXITCODE -ne 0) { throw 'Could not initialize the dashboard configuration' }
            foreach ($file in @('config.toml', '.env.example')) {
                $destination = Join-Path $state $file
                if (-not (Test-Path -LiteralPath $destination)) {
                    [IO.File]::Move((Join-Path $staging $file), $destination)
                }
            }
        } finally {
            if (Test-Path -LiteralPath $staging) {
                Remove-Item -LiteralPath $staging -Recurse -Force
            }
        }
    }

    if ($service) {
        Stop-Service -InputObject $service
        $service.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
        $service.Dispose()
    }
    [IO.File]::Move($stagedBinary, $installed, $true)
} finally {
    if (Test-Path -LiteralPath $stagedBinary) {
        Remove-Item -LiteralPath $stagedBinary -Force
    }
}

if (-not $service) {
    $commandLine = '"{0}" --config "{1}" --data-dir "{2}" service run' -f $installed, $config, $state
    New-Service -Name $serviceName -DisplayName 'BESS Management Dashboard' -BinaryPathName $commandLine -StartupType Manual | Out-Null
}
& sc.exe config $serviceName obj= 'NT AUTHORITY\LocalService' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'Could not set the service account' }
Set-Service -Name $serviceName -StartupType Automatic
Start-Service -Name $serviceName
