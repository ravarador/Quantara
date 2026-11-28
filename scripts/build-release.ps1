<#
.SYNOPSIS
Builds a release of the current commit into release\<date>-<commit>\, for installing on this PC (Doc 14, 14.8;
Stage 5, B11).

.DESCRIPTION
Refuses a working tree with changes, so that every release is a commit. Runs scripts\check.ps1, then builds the
three programs with no features, and with TRADING_COMMIT set to the commit, which each prints with --version:
    cargo build --release --locked -p tradingd -p tradingctl -p tradingtask
It puts them in release\<date>-<commit>.partial\, laid out like C:\Program Files\Trading\ (Doc 11, 11.6):
    tradingd.exe, tradingd.pdb, tradingctl.exe, tradingtask.exe
    ui\    a copy of ui\dist, which check.ps1 has just built
    db\    00__create_database.sql, V###__name.sql and ops\ (not tests\)
runs each program's --version there, and renames the folder to release\<date>-<commit>\ only when each names the
commit and no features.

To install the folder: Doc 11, 11.6 the first time, 11.11 for an upgrade.

Written in a Linux container without PowerShell, where the same build and --version checks ran as plain commands:
the script itself needs testing on your PC.

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build-release.ps1
#>
#Requires -Version 5.1
[CmdletBinding()]
param()
Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot
$Programs = @('tradingd', 'tradingctl', 'tradingtask')
$Files = @('tradingd.exe', 'tradingd.pdb', 'tradingctl.exe', 'tradingtask.exe')

function Write-Section([string]$Title) {
    Write-Host ''
    Write-Host "== $Title" -ForegroundColor Cyan
}

function Find-Tool([string]$Name, [string]$Hint) {
    $found = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $found) { throw "$Name isn't installed or isn't on PATH: $Hint" }
    return $found.Path
}

# Runs a program in a folder and returns its exit code; with -Capture, returns what it wrote to stdout too, while
# its stderr still shows.
function Invoke-Native {
    param([string]$Exe, [string[]]$Arguments, [string]$Dir, [switch]$Capture)
    # A program's stderr under 'Stop' would become an exception in Windows PowerShell 5.1: check exit codes instead.
    $ErrorActionPreference = 'Continue'
    $global:LASTEXITCODE = -1
    Push-Location -LiteralPath $Dir
    try {
        if ($Capture) {
            $out = & $Exe @Arguments
            return [pscustomobject]@{ Code = $global:LASTEXITCODE; Output = @($out) }
        }
        & $Exe @Arguments | Out-Host
        return [pscustomobject]@{ Code = $global:LASTEXITCODE; Output = @() }
    } finally {
        Pop-Location
    }
}

function Assert-CleanTree([string]$Git, [string]$When) {
    $r = Invoke-Native -Exe $Git -Arguments @('status', '--porcelain', '--untracked-files=normal') -Dir $Root -Capture
    if ($r.Code -ne 0) { throw "git status failed (exit code $($r.Code))" }
    $changes = @($r.Output | Where-Object { $_ })
    if ($changes.Count -gt 0) {
        throw "the working tree has changes $When, and a release is built from a commit only:`n  $($changes -join "`n  ")"
    }
}

function Get-Commit([string]$Git) {
    $r = Invoke-Native -Exe $Git -Arguments @('rev-parse', '--short=12', 'HEAD') -Dir $Root -Capture
    $commit = ($r.Output -join '').Trim()
    if ($r.Code -ne 0 -or $commit -cnotmatch '^[0-9a-f]{12,40}$') { throw "git rev-parse gave '$commit' (exit code $($r.Code))" }
    return $commit
}

$failure = $null
$savedCommit = $env:TRADING_COMMIT
$total = [System.Diagnostics.Stopwatch]::StartNew()
try {
    $git = Find-Tool 'git.exe' 'install Git for Windows (Stage 5, B01)'
    $cargo = Find-Tool 'cargo.exe' 'install Rust with rustup (Stage 5, B01), then open a new window'
    $shell = (Get-Process -Id $PID).Path

    Assert-CleanTree $git 'before the build'
    $commit = Get-Commit $git
    $name = '{0}-{1}' -f (Get-Date -Format 'yyyy-MM-dd'), $commit
    $releaseDir = Join-Path $Root 'release'
    $final = Join-Path $releaseDir $name
    $partial = Join-Path $releaseDir "$name.partial"
    if (Test-Path -LiteralPath $final) { throw "$final exists already: this commit was released today. Delete that folder to build it again" }

    Write-Section "check.ps1 on commit $commit"
    $r = Invoke-Native -Exe $shell -Arguments @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'check.ps1')) -Dir $Root
    if ($r.Code -ne 0) { throw "check.ps1 failed (exit code $($r.Code)), so no release was built" }
    Assert-CleanTree $git 'after check.ps1'
    if ((Get-Commit $git) -ne $commit) { throw "HEAD moved from $commit while check.ps1 ran: build the release again" }

    Write-Section "release build of commit $commit, with no features"
    $env:TRADING_COMMIT = $commit
    $r = Invoke-Native -Exe $cargo -Arguments @('build', '--release', '--locked', '-p', 'tradingd', '-p', 'tradingctl', '-p', 'tradingtask') -Dir $Root
    if ($r.Code -ne 0) { throw "cargo build --release failed (exit code $($r.Code))" }
    $r = Invoke-Native -Exe $cargo -Arguments @('metadata', '--no-deps', '--format-version', '1', '--locked') -Dir $Root -Capture
    if ($r.Code -ne 0) { throw "cargo metadata failed (exit code $($r.Code))" }
    $meta = ($r.Output -join "`n") | ConvertFrom-Json
    $versions = @{}
    foreach ($p in $meta.packages) { $versions[[string]$p.name] = [string]$p.version }
    foreach ($p in $Programs) { if (-not $versions.ContainsKey($p)) { throw "cargo metadata lists no package $p" } }
    $built = Join-Path $meta.target_directory 'release'
    foreach ($f in $Files) {
        if (-not (Test-Path -LiteralPath (Join-Path $built $f) -PathType Leaf)) { throw "the build left no $f in $built" }
    }
    $dist = Join-Path (Join-Path $Root 'ui') 'dist'
    if (-not (Test-Path -LiteralPath (Join-Path $dist 'index.html') -PathType Leaf)) { throw "ui\dist has no index.html: check.ps1's ui build writes it" }
    $dbIn = Join-Path $Root 'db'
    $sql = @(Get-ChildItem -LiteralPath $dbIn -File | Where-Object { $_.Name -ceq '00__create_database.sql' -or $_.Name -cmatch '^V\d{3}__.+\.sql$' } | Sort-Object Name)
    if (@($sql | Where-Object { $_.Name -ceq '00__create_database.sql' }).Count -ne 1) { throw "db\00__create_database.sql is missing" }
    if (@($sql | Where-Object { $_.Name -cmatch '^V\d{3}__' }).Count -eq 0) { throw "db\ has no V###__name.sql files" }

    Write-Section "assembling release\$name"
    if (Test-Path -LiteralPath $partial) {
        # Left by a release that failed its checks: this script made it, and only this name is ever removed.
        if ((Split-Path -Leaf $partial) -cnotmatch '^\d{4}-\d{2}-\d{2}-[0-9a-f]{12,40}\.partial$') { throw "won't remove $partial" }
        Remove-Item -LiteralPath $partial -Recurse -Force
    }
    New-Item -ItemType Directory -Path $partial | Out-Null
    foreach ($f in $Files) { Copy-Item -LiteralPath (Join-Path $built $f) -Destination $partial }
    Copy-Item -LiteralPath $dist -Destination (Join-Path $partial 'ui') -Recurse
    $dbOut = Join-Path $partial 'db'
    New-Item -ItemType Directory -Path $dbOut | Out-Null
    foreach ($f in $sql) { Copy-Item -LiteralPath $f.FullName -Destination $dbOut }
    Copy-Item -LiteralPath (Join-Path $dbIn 'ops') -Destination (Join-Path $dbOut 'ops') -Recurse

    Write-Section 'each program names its build'
    foreach ($p in $Programs) {
        $expected = '{0} {1} (commit {2}, features: none)' -f $p, $versions[$p], $commit
        $r = Invoke-Native -Exe (Join-Path $partial "$p.exe") -Arguments @('--version') -Dir $partial -Capture
        $got = ($r.Output -join "`n").Trim()
        if ($r.Code -ne 0 -or $got -cne $expected) {
            throw "$p.exe --version printed '$got' (exit code $($r.Code)), not '$expected'; the folder stays as $partial"
        }
        Write-Host $got
    }
    # On 28 Nov 2026 the rename failed once on the PC and the folder kept its .partial name; the error wasn't kept.
    # Right after the programs ran, something can hold the folder for a moment (an antivirus scan of the new .exe
    # files, or Explorer showing the folder), so the rename is tried again for up to 30 seconds, and the error shows.
    for ($try = 1; ; $try++) {
        try {
            Rename-Item -LiteralPath $partial -NewName $name
            break
        } catch {
            if ($try -ge 30) { throw "couldn't rename $partial to $name after $try tries: $($_.Exception.Message)" }
            if ($try -eq 1) { Write-Host "the folder is still in use ($($_.Exception.Message)); trying again every second" }
            Start-Sleep -Seconds 1
        }
    }

    Write-Section "release\$name"
    foreach ($f in $Files) {
        $item = Get-Item -LiteralPath (Join-Path $final $f)
        $hash = (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        Write-Host ('{0}  {1,12:N0}  {2}' -f $hash, $item.Length, $f)
    }
    $uiCount = @(Get-ChildItem -LiteralPath (Join-Path $final 'ui') -Recurse -File).Count
    $dbCount = @(Get-ChildItem -LiteralPath (Join-Path $final 'db') -Recurse -File).Count
    Write-Host "ui\  $uiCount files;  db\  $dbCount files"
} catch {
    $failure = $_.Exception.Message
} finally {
    $env:TRADING_COMMIT = $savedCommit
}
if ($failure) {
    [Console]::Error.WriteLine("build-release.ps1: $failure")
    exit 1
}
Write-Host ''
Write-Host ('Built {0} in {1:N1} min.' -f $final, $total.Elapsed.TotalMinutes) -ForegroundColor Green
Write-Host "To install it: Doc 11, 11.6 the first time, 11.11 for an upgrade. Then tradingd.exe --version in C:\Program Files\Trading must name commit $commit."
exit 0
