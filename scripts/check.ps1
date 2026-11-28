<#
.SYNOPSIS
Runs every check on this PC, in order, and stops at the first failure (Doc 14, 14.8; Stage 5, B10).

.DESCRIPTION
 1. format         cargo fmt --all --check
 2. clippy         cargo clippy --workspace --all-targets --locked -- -D warnings
 3. tests          cargo test --workspace --locked -- --include-ignored. The SQL Server tests sign in with your
                   Windows login, unless TRADING_TEST_SQL_LOGIN says otherwise (crates/store/tests/sqlserver.rs)
 4. types          the tests rewrite ui\src\api\types.gen.ts from the Rust API types; it must still match the
                   committed file, and they must not add files to ui\src\api (Doc 14, 14.6)
 5. ui install     npm ci, in ui\
 6. ui types       npm run typecheck
 7. ui tests       npm test (Vitest)
 8. ui build       npm run build, which writes ui\dist
 9. database       db\tests\run_db_tests.ps1, the database-level suites (Doc 13, 13.4)
10. browser        the Playwright tests in ui\e2e, in Google Chrome and Microsoft Edge (Stage 5, B41). They build the
                   dashboard and serve it with crates\api\examples\e2e.rs on 127.0.0.1:18740 to 18760, beside an
                   installed tradingd on 8740, with a test password and PIN made up for the run

Written in a Linux container without PowerShell, where steps 1 to 8 ran as plain commands and step 10 ran in
Chromium only: the script itself needs testing on your PC.

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\check.ps1
#>
#Requires -Version 5.1
[CmdletBinding()]
param()
Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot
$Ui = Join-Path $Root 'ui'
$DbRunner = Join-Path (Join-Path (Join-Path $Root 'db') 'tests') 'run_db_tests.ps1'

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

# Files under ui\src\api that Git doesn't track.
function Get-UntrackedApiFiles([string]$Git) {
    $r = Invoke-Native -Exe $Git -Arguments @('ls-files', '--others', '--exclude-standard', '--', 'ui/src/api') -Dir $Root -Capture
    if ($r.Code -ne 0) { throw "git ls-files failed: $($r.Output -join ' ')" }
    return @($r.Output | Where-Object { $_ })
}

$results = New-Object System.Collections.Generic.List[object]
$failure = $null
$savedLogin = $env:TRADING_TEST_SQL_LOGIN
$savedEncoding = [Console]::OutputEncoding
$total = [System.Diagnostics.Stopwatch]::StartNew()
try {
    # Cargo, rustc, npm and Vitest write UTF-8. A window without a console, such as the ISE, can't change it.
    try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { Write-Verbose 'kept the output encoding' }
    $cargo = Find-Tool 'cargo.exe' 'install Rust with rustup (Stage 5, B01), then open a new window'
    $git = Find-Tool 'git.exe' 'install Git for Windows (Stage 5, B01)'
    $npm = Find-Tool 'npm.cmd' 'install Node.js (Stage 5, B01), then open a new window'
    $npx = Find-Tool 'npx.cmd' 'install Node.js (Stage 5, B01), then open a new window'
    $shell = (Get-Process -Id $PID).Path
    if (-not $env:TRADING_TEST_SQL_LOGIN) { $env:TRADING_TEST_SQL_LOGIN = 'windows' }
    $untrackedBefore = @()

    $steps = @(
        @{ Name = 'format'; Exe = $cargo; Args = @('fmt', '--all', '--check'); Dir = $Root },
        @{ Name = 'clippy'; Exe = $cargo; Args = @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings'); Dir = $Root },
        @{ Name = 'tests'; Exe = $cargo; Args = @('test', '--workspace', '--locked', '--', '--include-ignored'); Dir = $Root },
        @{ Name = 'types'; Exe = $null },
        @{ Name = 'ui install'; Exe = $npm; Args = @('ci'); Dir = $Ui },
        @{ Name = 'ui types'; Exe = $npm; Args = @('run', 'typecheck'); Dir = $Ui },
        @{ Name = 'ui tests'; Exe = $npm; Args = @('test'); Dir = $Ui },
        @{ Name = 'ui build'; Exe = $npm; Args = @('run', 'build'); Dir = $Ui },
        @{ Name = 'database'; Exe = $shell; Args = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $DbRunner); Dir = $Root },
        @{ Name = 'browser'; Exe = $npx; Args = @('playwright', 'test', '--project=chrome', '--project=msedge'); Dir = $Ui }
    )
    $number = 0
    foreach ($step in $steps) {
        $number++
        Write-Host ''
        Write-Host ('== {0}/{1} {2}' -f $number, $steps.Count, $step.Name) -ForegroundColor Cyan
        $clock = [System.Diagnostics.Stopwatch]::StartNew()
        if ($step.Name -eq 'tests') { $untrackedBefore = Get-UntrackedApiFiles $git }
        if ($null -ne $step.Exe) {
            $r = Invoke-Native -Exe $step.Exe -Arguments $step.Args -Dir $step.Dir
            if ($r.Code -ne 0) { throw "$($step.Name) failed (exit code $($r.Code))" }
        } else {
            $r = Invoke-Native -Exe $git -Arguments @('diff', '--exit-code', '--stat', '--', 'ui/src/api/types.gen.ts') -Dir $Root
            if ($r.Code -ne 0) {
                throw 'types failed: ui\src\api\types.gen.ts differs from the committed file. If the tests rewrote it, a Rust API type changed: check the change with git diff ui/src/api, and commit it with the Rust change (Doc 14, 14.6)'
            }
            $added = @(Get-UntrackedApiFiles $git | Where-Object { $untrackedBefore -notcontains $_ })
            if ($added.Count -gt 0) {
                throw "types failed: the tests wrote new files in ui\src\api ($($added -join ', ')). Give each API type export_to = `"types.gen.ts`" (Doc 14, 14.6)"
            }
            Write-Host 'ui\src\api\types.gen.ts matches the committed file, and the tests added no files there'
        }
        $results.Add([pscustomobject]@{ Step = $step.Name; Seconds = [math]::Round($clock.Elapsed.TotalSeconds) })
    }
} catch {
    $failure = $_.Exception.Message
} finally {
    $env:TRADING_TEST_SQL_LOGIN = $savedLogin
    try { [Console]::OutputEncoding = $savedEncoding } catch { Write-Verbose 'kept the output encoding' }
}

Write-Host ''
foreach ($x in $results) { Write-Host ('passed  {0,-11} {1,5} s' -f $x.Step, $x.Seconds) }
if ($failure) {
    [Console]::Error.WriteLine("check.ps1: $failure")
    exit 1
}
Write-Host ('check.ps1: all {0} steps passed in {1:N1} min' -f $results.Count, $total.Elapsed.TotalMinutes) -ForegroundColor Green
exit 0
