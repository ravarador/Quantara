<#
.SYNOPSIS
Checks the tradingd service's settings against Doc 11, 11.7 (Stage 5, B44): the quoted path, delayed-auto start, the
NT SERVICE\tradingd account, its own SID, and the recovery settings. With -Apply, sets what differs first.

.DESCRIPTION
Reads, with sc.exe (never PowerShell's "sc", which is Set-Content):
    sc.exe qc tradingd            BINARY_PATH_NAME "C:\Program Files\Trading\tradingd.exe" (with the quotes),
                                  START_TYPE AUTO_START (DELAYED), SERVICE_START_NAME NT SERVICE\tradingd
    sc.exe qsidtype tradingd      SERVICE_SID_TYPE UNRESTRICTED
    sc.exe qfailure tradingd      RESET_PERIOD 86400 seconds; RESTART after 10000 ms, then after 60000 ms, then nothing
    sc.exe qfailureflag tradingd  FAILURE_ACTIONS_ON_NONCRASH_FAILURES TRUE (a stop with an error code counts too)
and prints each setting as ok or wrong. Exits 0 only when every one is ok.

With -Apply (an elevated PowerShell), runs Doc 11, 11.7's commands for the settings that are wrong, creating the
service if it doesn't exist, then checks again. Nothing is changed while every setting is already right, and the
service is never started, stopped or restarted.

Written in a Linux container without PowerShell: what sc.exe prints is taken from Microsoft's sc.exe pages and from
the output on your PC on 27 Nov 2026 (check 3). The script itself needs testing on your PC; if a setting you know is
right shows as wrong, send the output, which includes what sc.exe printed.

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\service-settings.ps1

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\service-settings.ps1 -Apply
#>
#Requires -Version 5.1
[CmdletBinding()]
param([switch]$Apply)
Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

$Name = 'tradingd'
$Exe = 'C:\Program Files\Trading\tradingd.exe'
$Account = 'NT SERVICE\tradingd'
$DisplayName = 'Trading platform'
$Description = 'Trading engine, risk checks, AI calls and the dashboard on 127.0.0.1:8740'
# sc.exe's "service does not exist" exit code.
$NoSuchService = 1060

# Runs sc.exe with `$CommandLine` exactly as written, as Doc 11 types it into a Command Prompt, and returns its exit code
# and the lines it printed. ProcessStartInfo.Arguments hands the line to sc.exe untouched, so the quotes inside
# binPath= arrive the same in Windows PowerShell 5.1 and PowerShell 7, whose own quoting of native arguments differs.
function Invoke-Sc([string]$CommandLine) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = Join-Path $env:SystemRoot 'System32\sc.exe'
    $psi.Arguments = $CommandLine
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEnd() + $p.StandardError.ReadToEnd()
    $p.WaitForExit()
    $lines = @($out -split "`r?`n" | Where-Object { $_.Trim() -ne '' })
    return [pscustomobject]@{ Code = $p.ExitCode; Lines = $lines }
}

# The value after "KEY :" on the line that starts with KEY, or $null.
function Get-Field([string[]]$Lines, [string]$Key) {
    foreach ($l in $Lines) {
        if ($l -match "^\s*$([regex]::Escape($Key))\s*:\s*(.*?)\s*$") { return $Matches[1] }
    }
    return $null
}

# Each setting: what Doc 11 wants, what sc.exe says, and the command that sets it.
function Get-Settings {
    $qc = Invoke-Sc "qc $Name"
    if ($qc.Code -eq $NoSuchService) { return $null }
    if ($qc.Code -ne 0) { throw "sc.exe qc $Name failed (exit code $($qc.Code)): $($qc.Lines -join ' ')" }
    $sid = Invoke-Sc "qsidtype $Name"
    $fail = Invoke-Sc "qfailure $Name"
    $flag = Invoke-Sc "qfailureflag $Name"

    $path = Get-Field $qc.Lines 'BINARY_PATH_NAME'
    $start = Get-Field $qc.Lines 'START_TYPE'
    $who = Get-Field $qc.Lines 'SERVICE_START_NAME'
    $sidType = Get-Field $sid.Lines 'SERVICE_SID_TYPE'
    $reset = Get-Field $fail.Lines 'RESET_PERIOD (in seconds)'
    # "RESTART -- Delay = 10000 milliseconds." for each action, in order; a third action of none prints nothing.
    $restarts = @($fail.Lines | Where-Object { $_ -match 'RESTART\s+--\s+Delay\s*=\s*(\d+)' } | ForEach-Object {
            [void]($_ -match 'Delay\s*=\s*(\d+)'); $Matches[1]
        })
    $others = @($fail.Lines | Where-Object { $_ -match '(REBOOT|RUN PROCESS)\s+--' })
    $nonCrash = Get-Field $flag.Lines 'FAILURE_ACTIONS_ON_NONCRASH_FAILURES'

    return @(
        [pscustomobject]@{
            What = 'The path, in quotes'; Ok = ($path -ceq "`"$Exe`""); Seen = $path
            Fix = "config $Name binPath= `"\`"$Exe\`"`""
        },
        [pscustomobject]@{
            What = 'Delayed automatic start'; Ok = ($start -match '^\d+\s+AUTO_START\s+\(DELAYED\)$'); Seen = $start
            Fix = "config $Name start= delayed-auto"
        },
        [pscustomobject]@{
            What = "The account $Account"; Ok = ($who -eq $Account); Seen = $who
            Fix = "config $Name obj= `"$Account`""
        },
        [pscustomobject]@{
            What = 'Its own SID (unrestricted)'; Ok = ($sid.Code -eq 0 -and $sidType -eq 'UNRESTRICTED'); Seen = $sidType
            Fix = "sidtype $Name unrestricted"
        },
        [pscustomobject]@{
            What = 'Recovery: restart after 10 s, then 60 s, then nothing until a day has passed'
            Ok = ($fail.Code -eq 0 -and $reset -eq '86400' -and ($restarts -join ',') -eq '10000,60000' -and $others.Count -eq 0)
            Seen = "reset $reset s, restarts after $($restarts -join ', ') ms$(if ($others.Count) { ", and $($others -join '; ')" })"
            Fix = "failure $Name reset= 86400 actions= restart/10000/restart/60000/`"`"/0"
        },
        [pscustomobject]@{
            What = 'A stop with an error code counts as a failure'; Ok = ($flag.Code -eq 0 -and $nonCrash -eq 'TRUE'); Seen = $nonCrash
            Fix = "failureflag $Name 1"
        }
    ) | Add-Member -NotePropertyName Raw -NotePropertyValue (@($qc.Lines) + $sid.Lines + $fail.Lines + $flag.Lines) -PassThru
}

function Test-Elevated {
    $me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    return $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Write-Settings($Settings) {
    foreach ($s in $Settings) {
        if ($s.Ok) { Write-Host "  ok     $($s.What)" -ForegroundColor Green }
        else { Write-Host "  wrong  $($s.What): sc.exe says '$($s.Seen)'" -ForegroundColor Red }
    }
}

try {
    $settings = Get-Settings
    if ($Apply) {
        if (-not (Test-Elevated)) { throw 'Run -Apply in an elevated PowerShell (Run as administrator).' }
        $created = $false
        if ($null -eq $settings) {
            if (-not (Test-Path -LiteralPath $Exe)) { throw "$Exe isn't there: copy the release first (Doc 11, 11.7)" }
            Write-Host "Creating the $Name service" -ForegroundColor Cyan
            $r = Invoke-Sc "create $Name binPath= `"\`"$Exe\`"`" start= delayed-auto obj= `"$Account`" displayname= `"$DisplayName`""
            $r.Lines | Out-Host
            if ($r.Code -ne 0) {
                throw "sc.exe create failed (exit code $($r.Code)). Doc 11, 11.7 says what to do if the account is refused."
            }
            $created = $true
            $settings = Get-Settings
        }
        $wrong = @($settings | Where-Object { -not $_.Ok })
        foreach ($s in $wrong) {
            Write-Host "Setting: $($s.What)" -ForegroundColor Cyan
            $r = Invoke-Sc $s.Fix
            $r.Lines | Out-Host
            if ($r.Code -ne 0) { throw "sc.exe $($s.Fix) failed (exit code $($r.Code))" }
        }
        if ($created) {
            $r = Invoke-Sc "description $Name `"$Description`""
            if ($r.Code -ne 0) { throw "sc.exe description failed (exit code $($r.Code))" }
        }
        $settings = Get-Settings
    }
    if ($null -eq $settings) {
        Write-Host "The $Name service doesn't exist. Run this again with -Apply, in an elevated PowerShell." -ForegroundColor Red
        exit 1
    }
    Write-Host "The $Name service (Doc 11, 11.7):"
    Write-Settings $settings
    if (@($settings | Where-Object { -not $_.Ok }).Count -gt 0) {
        Write-Host ''
        Write-Host 'What sc.exe printed:'
        $settings[0].Raw | Out-Host
        Write-Host 'Some settings are wrong. -Apply, in an elevated PowerShell, sets them.' -ForegroundColor Red
        exit 1
    }
    Write-Host 'Every setting is as Doc 11, 11.7 says.' -ForegroundColor Green
    exit 0
}
catch {
    Write-Host "service-settings.ps1: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
