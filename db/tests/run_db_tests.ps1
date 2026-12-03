<#
.SYNOPSIS
Runs the database-level suites, T001 to T004, T007 and T008, against the throw-away TradingTest database on this PC
(Doc 13, 13.4; Stage 5, B09).

.DESCRIPTION
Recreates TradingTest, applies db\V###__name.sql in order, and runs T001 constraints, T002 plans and storage,
T004 risk limits, T008 Phase 4 tables and T003 backup and restore. Then T007 checks what db\ops\service_login.sql gives the real
NT SERVICE\tradingd login in TradingTest, and that the script refuses three wrong set-ups, shown with two stand-in
logins that are disabled and that nobody can sign in with. They are dropped at the end, even after a failure.

It signs in with your Windows login (sqlcmd -E), which must be a sysadmin, and never touches the Trading database.
T003 writes its test backups to the instance's default backup folder, never to C:\TradingBackup, and restores a
copy named TradingTestRestore; the next run replaces both.

The server-level suites, T005 and T006, change Agent jobs, the backup certificate and sa, so this runner never
runs them: they run in this project's SQL Server container (db/tests/run_db_tests.sh).

The SQL it sends between the suites is in run_db_tests_steps.sql. sqlcmd gets each script as a file in your temp
folder that starts with a :setvar line for each sqlcmd variable, followed by the script's text. That way no value
goes on sqlcmd's command line, where Windows PowerShell 5.1 breaks a quoted value that ends in a backslash, such
as a folder, and no :r line names a file, which the older sqlcmd (18.x) and the newer one from winget install
sqlcmd (go-sqlcmd 1.11) read differently when the path holds a space.

Written in a Linux container without PowerShell: the SQL, and files written the same way, ran there with
sqlcmd 18.7, and go-sqlcmd's source was read for its :setvar rules and options. The script itself, and
go-sqlcmd, need testing on your PC.

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File db\tests\run_db_tests.ps1
#>
#Requires -Version 5.1
[CmdletBinding()]
param(
    # The SQL Server instance (Doc 11, 11.5). localhost, not 127.0.0.1: on the PC, sqlcmd's Windows sign-in over TCP
    # to 127.0.0.1 fails ("Cannot generate SSPI context") while localhost works. tradingd's own driver signs in over
    # 127.0.0.1 without trouble, because it uses NTLM directly where sqlcmd negotiates.
    [string]$Server = 'localhost',
    # The throw-away test database: its name starts with TradingTest.
    [string]$Database = 'TradingTest',
    # Where T003 writes its test backups. Left out, the instance's default backup folder.
    [string]$BackupDir = '',
    # The service's login, which T007 checks (Doc 11, 11.7).
    [string]$ServiceLogin = 'NT SERVICE\tradingd',
    # Asks for T005 and T006, which this runner always refuses, saying why.
    [switch]$ServerLevel
)
Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

$Here = $PSScriptRoot
$DbDir = Split-Path -Parent $Here
$StepsSql = Join-Path $Here 'run_db_tests_steps.sql'
$ServiceLoginSql = Join-Path (Join-Path $DbDir 'ops') 'service_login.sql'
$script:Sqlcmd = $null
$script:TempDir = $null
$script:Wrappers = 0
$script:StandIns = $false

function Write-Section([string]$Title) {
    Write-Host ''
    Write-Host "== $Title" -ForegroundColor Cyan
}

# Checks that a value can go in a :setvar line as it is: printable ASCII, without a double quote.
function Assert-PlainValue([string]$What, [string]$Value) {
    if ($Value -match '[^\x20-\x7E]' -or $Value.Contains('"') -or $Value.Contains('$(')) {
        throw "$What has a character that sqlcmd can't take in a :setvar line: $Value"
    }
}

# Writes the file sqlcmd runs: one :setvar line for each variable, then the script's text.
function New-Wrapper([string]$Script, $Vars) {
    $text = [System.IO.File]::ReadAllText($Script, [System.Text.Encoding]::UTF8)
    if ($text -match '[^\x00-\x7F]') { throw "$Script holds a character that isn't ASCII; the database scripts are ASCII only" }
    $lines = New-Object System.Collections.Generic.List[string]
    if ($null -ne $Vars) {
        foreach ($name in $Vars.Keys) {
            $value = [string]$Vars[$name]
            Assert-PlainValue "the value of $name" $value
            $lines.Add(':setvar ' + $name + ' "' + $value + '"')
        }
    }
    $lines.Add($text)
    $script:Wrappers++
    $path = Join-Path $script:TempDir ('w{0:D3}.sql' -f $script:Wrappers)
    [System.IO.File]::WriteAllText($path, (($lines -join "`r`n") + "`r`n"), [System.Text.Encoding]::ASCII)
    return $path
}

# Runs one script through sqlcmd. With -Capture, returns its output instead of showing it.
function Invoke-Sql {
    param([string]$Script, $Vars = $null, [string]$Db = 'master', [string[]]$Extra = @(), [switch]$Capture)
    $wrapper = New-Wrapper $Script $Vars
    $argv = @('-S', $Server, '-E', '-C', '-b', '-I', '-d', $Db) + $Extra + @('-i', $wrapper)
    # sqlcmd may write to stderr: under 'Stop', Windows PowerShell 5.1 would turn that into an exception.
    $ErrorActionPreference = 'Continue'
    $global:LASTEXITCODE = -1
    if ($Capture) {
        $out = & $script:Sqlcmd @argv 2>&1 | ForEach-Object { "$_" }
        return [pscustomobject]@{ Code = $global:LASTEXITCODE; Output = ($out -join "`n") }
    }
    & $script:Sqlcmd @argv | Out-Host
    return [pscustomobject]@{ Code = $global:LASTEXITCODE; Output = '' }
}

function Assert-Ok($Result, [string]$What) {
    if ($Result.Code -ne 0) {
        if ($Result.Output) { Write-Host $Result.Output }
        throw "$What failed (sqlcmd exit code $($Result.Code))"
    }
}

# One step of run_db_tests_steps.sql.
function Invoke-Step([string]$Step, [switch]$Capture) {
    $vars = [ordered]@{ Step = $Step; DbName = $Database; ServiceLogin = $ServiceLogin }
    return Invoke-Sql -Script $StepsSql -Vars $vars -Extra @('-W', '-h-1') -Capture:$Capture
}

function Invoke-Suite([string]$Title, [string]$File, $Vars = $null, [string]$Db = 'master', [string[]]$Extra = @()) {
    Write-Section $Title
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    Assert-Ok (Invoke-Sql -Script (Join-Path $Here $File) -Vars $Vars -Db $Db -Extra $Extra) $Title
    Write-Host ('{0} passed in {1:N0} s' -f $Title, $clock.Elapsed.TotalSeconds) -ForegroundColor Green
}

# service_login.sql must stop with error $Number for $Login.
function Assert-Refused([int]$Number, [string]$Label, [string]$Login) {
    $vars = [ordered]@{ ServiceLogin = $Login; DbName = $Database }
    $r = Invoke-Sql -Script $ServiceLoginSql -Vars $vars -Extra @('-W') -Capture
    if ($r.Code -ne 0 -and $r.Output -match ('\bMsg ' + $Number + ',')) {
        Write-Host "PASS $Label"
        return
    }
    Write-Host $r.Output
    throw "FAIL $Label (sqlcmd exit code $($r.Code); expected Msg $Number)"
}

function Invoke-Main {
    if ($Database -notmatch '^TradingTest[A-Za-z0-9_]*$') {
        throw "the test database's name must start with TradingTest and hold only letters, digits and underscores, not $Database"
    }
    if ($ServiceLogin -notmatch '^[A-Za-z0-9_ .\\-]+$') { throw "that isn't a login name this runner takes: $ServiceLogin" }
    foreach ($f in @($StepsSql, $ServiceLoginSql)) {
        if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "missing $f" }
    }
    $found = Get-Command sqlcmd.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $found) { throw "sqlcmd isn't installed: install it with winget install sqlcmd, then open a new window (Doc 11, 11.5)" }
    $script:Sqlcmd = $found.Path
    $script:TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ('run_db_tests_' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $script:TempDir | Out-Null

    Write-Section "SQL Server at $Server"
    Write-Host "sqlcmd: $($script:Sqlcmd)"
    $r = Invoke-Step 'info' -Capture
    if ($r.Code -ne 0) {
        Write-Host $r.Output
        throw "couldn't read the instance's settings at $Server (sqlcmd exit code $($r.Code)): is SQL Server running, and can your Windows login sign in (Doc 11, 11.5)?"
    }
    $info = @{}
    foreach ($line in ($r.Output -split "`r?`n")) {
        if ($line -match '^([A-Z_]+)=(.*)$') { $info[$Matches[1]] = $Matches[2].Trim() }
    }
    foreach ($key in @('VERSION', 'SYSADMIN', 'SERVICE_LOGIN', 'TRADING_DB', 'BACKUP_PATH', 'DATA_PATH')) {
        if (-not $info.ContainsKey($key)) { Write-Host $r.Output; throw "sqlcmd's answer has no $key line" }
    }
    Write-Host "SQL Server $($info['VERSION'])"

    if ($ServerLevel) {
        $why = "T005 and T006 change Agent jobs, the backup certificate and sa, so this runner never runs them; they run in this project's SQL Server container (db/tests/run_db_tests.sh)."
        if ($info['TRADING_DB'] -eq '1') {
            $why += ' This instance also holds the Trading database, whose real backup jobs they would remove (Doc 13, 13.4).'
        }
        throw "refusing the server-level suites: $why"
    }
    if ($info['SYSADMIN'] -ne '1') { throw "your Windows login isn't a sysadmin at ${Server}: the suites create and drop databases and logins (Doc 11, 11.5)" }
    if ($info['SERVICE_LOGIN'] -ne '1') {
        throw "SQL Server has no login $ServiceLogin yet: create the tradingd service and run db\ops\service_login.sql for Trading first (Doc 11, 11.7 and 11.8). This runner won't create it, because the login would then default to the test database."
    }

    if ($BackupDir) { $backup = $BackupDir } else { $backup = $info['BACKUP_PATH'] }
    if (-not $backup) { throw "SQL Server names no default backup folder: give one with -BackupDir" }
    $backup = [System.IO.Path]::GetFullPath($backup).TrimEnd('\') + '\'
    if ($backup.StartsWith('C:\TradingBackup\', [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "T003's test backups never go to $backup, where the real backups live (Doc 11, 11.9): give another folder with -BackupDir"
    }
    if (-not $info['DATA_PATH']) { throw "SQL Server names no default data folder" }
    $data = [System.IO.Path]::GetFullPath($info['DATA_PATH']).TrimEnd('\') + '\'
    Write-Host "T003 writes its test backups to $backup and restores its copy into $data"

    Write-Section "$Database recreated, with the migrations"
    Assert-Ok (Invoke-Sql -Script (Join-Path $Here '00_recreate_test_db.sql') -Vars ([ordered]@{ DbName = $Database })) "recreating $Database"
    $migrations = @(Get-ChildItem -LiteralPath $DbDir -File | Where-Object { $_.Name -cmatch '^V\d{3}__.+\.sql$' } | Sort-Object Name)
    if ($migrations.Count -eq 0) { throw "no V###__name.sql files in $DbDir" }
    foreach ($m in $migrations) {
        Assert-Ok (Invoke-Sql -Script $m.FullName -Db $Database) "applying $($m.Name)"
        Write-Host "applied $($m.Name)"
    }

    Invoke-Suite 'T001 constraints' 'T001__constraints.sql' -Db $Database -Extra @('-W', '-s', '|')
    Invoke-Suite 'T002 plans, storage' 'T002__plans_storage.sql' -Db $Database -Extra @('-W')
    Invoke-Suite 'T004 risk limits' 'T004__risk_limits.sql' -Db $Database -Extra @('-W', '-s', '|')
    Invoke-Suite 'T008 Phase 4 tables (V003)' 'T008__phase4_tables.sql' -Db $Database -Extra @('-W', '-s', '|')
    Invoke-Suite 'T003 backup, restore' 'T003__backup_restore.sql' -Vars ([ordered]@{ DbName = $Database; BackupDir = $backup; DataDir = $data }) -Extra @('-W')

    Write-Section "T007 the service login gets app_engine and nothing more: $ServiceLogin"
    $vars = [ordered]@{ ServiceLogin = $ServiceLogin; DbName = $Database }
    foreach ($run in 1, 2) { Assert-Ok (Invoke-Sql -Script $ServiceLoginSql -Vars $vars -Extra @('-W')) "service_login.sql, run $run" }
    Invoke-Suite 'T007 service login' 'T007__service_login.sql' -Vars ([ordered]@{ DbName = $Database; ServiceLogin = $ServiceLogin }) -Extra @('-W', '-s', '|')

    Write-Section 'T007 the service login script refuses three wrong set-ups, shown with two disabled stand-in logins'
    $script:StandIns = $true
    Assert-Ok (Invoke-Step 'drop_stand_ins' -Capture) 'dropping stand-in logins left from an earlier run'
    Assert-Ok (Invoke-Step 'create_stand_ins' -Capture) 'creating the stand-in logins'
    Assert-Ok (Invoke-Sql -Script $ServiceLoginSql -Vars ([ordered]@{ ServiceLogin = 'tst_svc'; DbName = $Database }) -Extra @('-W') -Capture) 'service_login.sql for tst_svc'
    Assert-Ok (Invoke-Step 'db_owner' -Capture) 'putting tst_svc in db_owner'
    Assert-Refused 51131 'service login script refuses a user in db_owner' 'tst_svc'
    Assert-Ok (Invoke-Step 'dbcreator' -Capture) 'putting tst_svc in dbcreator'
    Assert-Refused 51130 'service login script refuses a login in a server role' 'tst_svc'
    Assert-Ok (Invoke-Step 'other_login' -Capture) 'making a user tst_svc2 without a login'
    Assert-Refused 51132 'service login script refuses a user that belongs to another login' 'tst_svc2'
    $r = Invoke-Step 'not_member' -Capture
    Assert-Ok $r 'checking that tst_svc2 stayed out of app_engine'
    Write-Host ($r.Output.Trim())
}

$failure = $null
$clock = [System.Diagnostics.Stopwatch]::StartNew()
try {
    Invoke-Main
} catch {
    $failure = $_.Exception.Message
} finally {
    if ($script:StandIns) {
        try {
            $r = Invoke-Step 'drop_stand_ins' -Capture
            if ($r.Code -ne 0) { Write-Host $r.Output; throw "sqlcmd exit code $($r.Code)" }
        } catch {
            Write-Host "WARNING couldn't drop the stand-in logins tst_svc and tst_svc2 ($($_.Exception.Message)); the next run drops them" -ForegroundColor Yellow
        }
    }
    if ($script:TempDir -and (Split-Path -Leaf $script:TempDir).StartsWith('run_db_tests_') -and (Test-Path -LiteralPath $script:TempDir)) {
        Remove-Item -LiteralPath $script:TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
if ($failure) {
    [Console]::Error.WriteLine("run_db_tests.ps1: $failure")
    exit 1
}
Write-Host ''
Write-Host ('All database-level suites passed in {0:N0} s: T001, T002, T004, T008, T003, T007 and the 4 refusal checks' -f $clock.Elapsed.TotalSeconds) -ForegroundColor Green
exit 0
