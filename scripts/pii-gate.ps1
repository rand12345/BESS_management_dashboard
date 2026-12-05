# PowerShell entry point for the same rules and Git snapshots used on macOS and Linux.
# On Windows Git for Windows supplies Bash and the required Unix utilities.
$ErrorActionPreference = 'Stop'
$git = Get-Command git -CommandType Application | Select-Object -First 1
$gate = (Join-Path $PSScriptRoot 'pii-gate.sh').Replace('\', '/')
$bash = $null

if ($env:OS -eq 'Windows_NT') {
    $gitDir = Split-Path $git.Source
    $candidates = @(
        (Join-Path $gitDir '../bin/bash.exe')
        (Join-Path $gitDir '../../bin/bash.exe')
        (Join-Path $env:ProgramFiles 'Git/bin/bash.exe')
    )
    $bash = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
        Select-Object -First 1
    if ($bash) { $bash = (Resolve-Path -LiteralPath $bash).Path }
} else {
    $bash = (Get-Command bash -CommandType Application | Select-Object -First 1).Source
}

if (-not $bash) {
    [Console]::Error.WriteLine('PII gate: Git for Windows Bash is required.')
    exit 1
}

& $bash $gate @args
exit $LASTEXITCODE
