# S3 of the Windows research spike: the official MySQL 8.4 winx64 zip. One-time
# initialisation, a start on loopback, a client connection and a graceful stop,
# for data folders with a space and with non-ASCII names and for an install
# folder with a non-ASCII name. A database is never force-killed here: one that
# does not stop is recorded and left to the runner's teardown. Research only.
# Needs: FRAGMENT, MYSQL_ZIP.
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Spike.psm1')

$ctx = @{ Work = Join-Path $env:RUNNER_TEMP 's3'; Port = 13306 }

function Test-MySql {
    param([string]$Base, [string]$Data)
    Add-Note 'basedir' $Base
    Add-Note 'datadir' $Data
    $mysqld = Join-Path $Base 'bin\mysqld.exe'
    $init = Invoke-Recorded 'mysqld --initialize-insecure' $mysqld @('--no-defaults', '--initialize-insecure', '--console',
        "--basedir=$Base", "--datadir=$Data") -TimeoutSec 600 -Max 25
    Add-Check 'Initialises' (($init.Code -eq 0) -and -not $init.TimedOut)
    if ($init.Code -ne 0) { return }

    $port = $ctx.Port
    $ctx.Port++
    if (-not (Test-PortFree $port)) { throw "port $port is busy" }
    $log = Join-Path $ctx.Work "mysqld-$port.log"
    $p = [SpikeNative]::StartLogged($mysqld, @('--no-defaults', '--console', "--basedir=$Base", "--datadir=$Data",
            "--port=$port", '--bind-address=127.0.0.1', '--mysqlx=OFF'), $ctx.Work, $log)
    $admin = Join-Path $Base 'bin\mysqladmin.exe'
    $client = @('--no-defaults', '-h', '127.0.0.1', '-P', "$port", '-u', 'root')
    $alive = $false
    $deadline = (Get-Date).AddSeconds(90)
    while (-not $alive -and -not $p.HasExited -and (Get-Date) -lt $deadline) {
        Start-Sleep -Seconds 2
        $alive = (Invoke-Tool $admin ($client + @('ping')) -TimeoutSec 10).Code -eq 0
    }
    Add-Check "Starts on 127.0.0.1:$port" $alive
    if ($alive) {
        $q = Invoke-Recorded 'mysql' (Join-Path $Base 'bin\mysql.exe') ($client + @('-N', '-e',
                'SELECT VERSION(), @@datadir, @@character_set_server, @@lower_case_table_names')) -Max 10
        Add-Check 'A client connects over TCP' ($q.Code -eq 0)
        $started = Get-Date
        Invoke-Recorded 'mysqladmin shutdown' $admin ($client + @('shutdown')) -Max 10 | Out-Null
        $stopped = $p.WaitForExit(120000)
        $seconds = [int]((Get-Date) - $started).TotalSeconds
        $clean = @(Get-Content -LiteralPath $log -ErrorAction SilentlyContinue | Where-Object { $_ -match 'Shutdown complete' }).Count -gt 0
        Add-Check 'mysqladmin shutdown stops it gracefully' ($stopped -and $clean) "exited: $stopped after $seconds s, exit code $(if ($stopped) { $p.ExitCode } else { 'n/a' }), 'Shutdown complete' logged: $clean"
    }
    Write-Block 'mysqld output' @(Get-Content -LiteralPath $log -ErrorAction SilentlyContinue) -Max 25
}

Invoke-Section 'Unpack and inspect' {
    $zip = Get-Item -LiteralPath $env:MYSQL_ZIP
    Add-Note 'Zip size' "$($zip.Length) bytes"
    Expand-Zip $zip.FullName (Join-Path $ctx.Work 'zip')
    $ctx.Base = Get-ZipRoot (Join-Path $ctx.Work 'zip')
    $bytes = (Get-ChildItem -LiteralPath $ctx.Base -Recurse -File | Measure-Object Length -Sum).Sum
    Add-Note 'Unpacked size' "$bytes bytes"
    Write-Block 'Top-level folders' @(Get-ChildItem -LiteralPath $ctx.Base | ForEach-Object Name)
    Write-Block 'bin\*.dll' @(Get-ChildItem -LiteralPath (Join-Path $ctx.Base 'bin') -Filter '*.dll' | ForEach-Object Name)
    Write-Block 'mysqld.exe imports' (Get-Imports (Join-Path $ctx.Base 'bin\mysqld.exe'))
    $vc = @(Get-ChildItem -LiteralPath $ctx.Base -Recurse -File | Where-Object Name -Match '^(vcruntime|msvcp).*\.dll$' | ForEach-Object Name)
    Add-Note 'VC++ runtime DLLs shipped in the zip' ($(if ($vc) { ($vc | Sort-Object -Unique) -join ', ' } else { 'none (needs the VC++ runtime on the PC)' }))
    Add-Note 'Code pages' (Get-CodePages)
    Invoke-Recorded 'mysqld --version' (Join-Path $ctx.Base 'bin\mysqld.exe') @('--no-defaults', '--version') | Out-Null
}

Invoke-Section 'A data folder with a space' {
    Test-MySql $ctx.Base (Join-Path $ctx.Work 'my data')
}
Invoke-Section 'A non-ASCII data folder inside the ANSI code page' {
    Test-MySql $ctx.Base (Join-Path $ctx.Work "data-$(Get-SpikeName cp)")
}
Invoke-Section 'A non-ASCII data folder outside the ANSI code page' {
    Test-MySql $ctx.Base (Join-Path $ctx.Work "data-$(Get-SpikeName wide)")
}
Invoke-Section 'A non-ASCII install folder outside the ANSI code page' {
    $dir = New-Item -ItemType Directory -Force -Path (Join-Path $ctx.Work (Get-SpikeName wide))
    $base = Join-Path $dir 'mysql'
    # A rename on the same volume: the earlier cases are done with this copy.
    Move-Item -LiteralPath $ctx.Base -Destination $base
    Test-MySql $base (Join-Path $ctx.Work 'data-plain')
}

exit (Complete-Fragment)
