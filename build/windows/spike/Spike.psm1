# Helpers for the Windows research spike (.github/workflows/windows-spike.yml).
# Research only: nothing here is shipped or used by a release. Each probe writes
# Markdown to $env:FRAGMENT; a probe fails only when the probe itself breaks,
# never because the answer to its question is "no".
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

Add-Type -Path (Join-Path $PSScriptRoot 'SpikeNative.cs') -IgnoreWarnings
Add-Type -AssemblyName System.IO.Compression.FileSystem

$script:Errors = 0

function Start-Fragment {
    param([Parameter(Mandatory)][string]$Id, [Parameter(Mandatory)][string]$Title)
    $dir = Join-Path $env:RUNNER_TEMP 'findings'
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $file = Join-Path $dir "$Id.md"
    Set-Content -LiteralPath $file -Value "## $Title`n" -Encoding utf8NoBOM
    "FRAGMENT=$file" | Out-File -FilePath $env:GITHUB_ENV -Append -Encoding utf8NoBOM
}

function Write-Finding {
    param([string]$Text = '')
    Add-Content -LiteralPath $env:FRAGMENT -Value $Text -Encoding utf8NoBOM
}

function Write-Block {
    param([Parameter(Mandatory)][string]$Title, [AllowEmptyCollection()][string[]]$Lines = @(), [int]$Max = 60)
    $body = @($Lines | Where-Object { $null -ne $_ } | ForEach-Object { $_.TrimEnd() })
    if ($body.Count -gt $Max) {
        $cut = $body.Count - $Max
        $body = @("... ($cut earlier lines cut)") + $body[($body.Count - $Max)..($body.Count - 1)]
    }
    Write-Finding ''
    Write-Finding "${Title}:"
    Write-Finding ''
    Write-Finding '```text'
    foreach ($line in $body) { Write-Finding $line }
    Write-Finding '```'
    Write-Finding ''
}

# A recorded answer. FAIL means the expected behaviour did not happen; the job
# still passes, because that is a finding, not a broken probe.
function Add-Check {
    param([Parameter(Mandatory)][string]$Question, [Parameter(Mandatory)][bool]$Pass, [string]$Detail = '')
    $mark = if ($Pass) { 'PASS' } else { 'FAIL' }
    $line = "- **$mark** $Question"
    if ($Detail) { $line += ": $Detail" }
    Write-Finding $line
}

function Add-Note {
    param([Parameter(Mandatory)][string]$Question, [Parameter(Mandatory)][AllowEmptyString()][string]$Answer)
    Write-Finding "- **NOTE** ${Question}: $Answer"
}

# Runs one section; an exception is recorded as a broken probe and the next
# section still runs. Sections share state through a hashtable, because a
# script block's own variables do not outlive it.
function Invoke-Section {
    param([Parameter(Mandatory)][string]$Name, [Parameter(Mandatory)][scriptblock]$Body)
    Write-Finding ''
    Write-Finding "### $Name"
    Write-Finding ''
    try {
        & $Body
    } catch {
        $script:Errors++
        $where = $_.InvocationInfo.ScriptLineNumber
        Write-Finding "- **ERROR** the probe itself failed (line $where): $($_.Exception.Message)"
        Write-Host "::error::${Name}: $($_.Exception.Message)"
    }
}

function Complete-Fragment {
    if ($script:Errors -gt 0) { return 1 }
    return 0
}

function Format-Command {
    param([string]$Exe, [string[]]$Arguments = @())
    $parts = @(Split-Path -Leaf $Exe) + @($Arguments | ForEach-Object { [SpikeNative]::Quote($_) })
    $parts -join ' '
}

# Runs a tool to its end; returns Code, TimedOut and Output (lines).
function Invoke-Tool {
    param(
        [Parameter(Mandatory)][string]$Exe,
        [string[]]$Arguments = @(),
        [int]$TimeoutSec = 120,
        [string]$WorkingDirectory = $env:RUNNER_TEMP
    )
    $r = [SpikeNative]::Run($Exe, [string[]]$Arguments, $WorkingDirectory, $TimeoutSec * 1000)
    [pscustomobject]@{
        Command  = Format-Command $Exe $Arguments
        Code     = $r.Code
        TimedOut = $r.TimedOut
        Output   = @($r.Output -split "`r?`n" | Where-Object { $_ -ne '' })
    }
}

# As Invoke-Tool, and writes the command, its output and exit code as a block.
function Invoke-Recorded {
    param(
        [Parameter(Mandatory)][string]$Title,
        [Parameter(Mandatory)][string]$Exe,
        [string[]]$Arguments = @(),
        [int]$TimeoutSec = 120,
        [string]$WorkingDirectory = $env:RUNNER_TEMP,
        [int]$Max = 40
    )
    $r = Invoke-Tool -Exe $Exe -Arguments $Arguments -TimeoutSec $TimeoutSec -WorkingDirectory $WorkingDirectory
    $tail = if ($r.TimedOut) { "(timed out after $TimeoutSec s; stopped)" } else { "(exit $($r.Code))" }
    Write-Block $Title (@("> $($r.Command)") + $r.Output + @($tail)) -Max $Max
    $r
}

function Expand-Zip {
    param([Parameter(Mandatory)][string]$Zip, [Parameter(Mandatory)][string]$Destination)
    New-Item -ItemType Directory -Force -Path $Destination | Out-Null
    # .NET refuses entries that would land outside the destination.
    [System.IO.Compression.ZipFile]::ExtractToDirectory($Zip, $Destination)
}

# The only folder a zip unpacked into, or the destination itself.
function Get-ZipRoot {
    param([Parameter(Mandatory)][string]$Destination)
    $items = @(Get-ChildItem -LiteralPath $Destination -Force)
    if ($items.Count -eq 1 -and $items[0].PSIsContainer) { return $items[0].FullName }
    $Destination
}

function Find-Dumpbin {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere)) { return $null }
    $vs = & $vswhere -latest -products * -property installationPath
    if (-not $vs) { return $null }
    $found = @(Get-ChildItem -Path (Join-Path $vs 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe') -ErrorAction SilentlyContinue)
    if ($found.Count -eq 0) { return $null }
    $found[-1].FullName
}

# The DLLs a PE file imports, by name.
function Get-Imports {
    param([Parameter(Mandatory)][string]$Path)
    $dumpbin = Find-Dumpbin
    if (-not $dumpbin) { return @('(dumpbin not found on this runner)') }
    $r = Invoke-Tool -Exe $dumpbin -Arguments @('/nologo', '/dependents', $Path)
    @($r.Output | Where-Object { $_ -match '^\s+\S+\.dll\s*$' } | ForEach-Object { $_.Trim() })
}

function Find-OpenSsl {
    foreach ($p in @("$env:ProgramFiles\Git\mingw64\bin\openssl.exe", "$env:ProgramFiles\Git\usr\bin\openssl.exe")) {
        if (Test-Path -LiteralPath $p) { return $p }
    }
    (Get-Command openssl.exe -ErrorAction Stop).Source
}

# Windows' own curl (Schannel), never Git's.
function Get-SystemCurl { Join-Path $env:SystemRoot 'System32\curl.exe' }

function Test-PortFree {
    param([Parameter(Mandatory)][int]$Port)
    -not (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue)
}

function Wait-Port {
    param([Parameter(Mandatory)][int]$Port, [int]$TimeoutSec = 60)
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $client = [System.Net.Sockets.TcpClient]::new()
        try {
            $client.Connect([System.Net.IPAddress]::Loopback, $Port)
            return $true
        } catch {
            Start-Sleep -Milliseconds 500
        } finally {
            $client.Dispose()
        }
    }
    $false
}

# Folder names built from code points, so no file encoding can change them:
# 'cp' is inside Windows-1252 (the usual ANSI code page), 'wide' is outside it.
function Get-SpikeName {
    param([Parameter(Mandatory)][ValidateSet('cp', 'wide')][string]$Kind)
    if ($Kind -eq 'cp') { return 'ck-' + [char]0x00E9 + 't' + [char]0x00E9 }
    'ck-' + [string]::new([char[]]@(0x30C7, 0x30FC, 0x30BF))
}

function Get-CodePages {
    $cp = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\Nls\CodePage'
    "ACP $($cp.ACP), OEMCP $($cp.OEMCP)"
}

function Get-ProcessesNamed {
    param([Parameter(Mandatory)][string]$Name)
    @(Get-CimInstance Win32_Process -Filter "Name='$Name'" | Select-Object ProcessId, ParentProcessId, ExecutablePath)
}

Export-ModuleMember -Function *
