# S4 of the Windows research spike: a READ-ONLY probe of EDB's PostgreSQL
# Windows binaries zip, for the owner's Q9 decision (round 42 plan). EDB's hosts
# are not approved build hosts; nothing here becomes a pin or a release.
# Contents, licences, the VC++ runtime, and initdb, pg_ctl start, psql and
# pg_ctl stop -m fast on loopback, plus what postgres.exe does when started
# directly under the runner's administrator token. Research only.
# Needs: FRAGMENT, EDB_ZIP.
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Spike.psm1')

$ctx = @{ Work = Join-Path $env:RUNNER_TEMP 's4'; Port = 15432; DirectPort = 15433 }

Invoke-Section 'Unpack and inspect' {
    $zip = Get-Item -LiteralPath $env:EDB_ZIP
    Add-Note 'Zip size' "$($zip.Length) bytes"
    Expand-Zip $zip.FullName (Join-Path $ctx.Work 'zip')
    $ctx.Root = Get-ZipRoot (Join-Path $ctx.Work 'zip')
    $ctx.Bin = Join-Path $ctx.Root 'bin'
    Write-Block 'Top-level folders and their unpacked size' @(Get-ChildItem -LiteralPath $ctx.Root | ForEach-Object {
            $size = if ($_.PSIsContainer) { (Get-ChildItem -LiteralPath $_.FullName -Recurse -File | Measure-Object Length -Sum).Sum } else { $_.Length }
            "$($_.Name): $size bytes"
        })
    foreach ($extra in @('pgAdmin 4', 'StackBuilder', 'symbols')) {
        Add-Note "Folder '$extra'" ([string](Test-Path -LiteralPath (Join-Path $ctx.Root $extra)))
    }
    Write-Block 'bin\*.dll' @(Get-ChildItem -LiteralPath $ctx.Bin -Filter '*.dll' | ForEach-Object Name)
    Write-Block 'Licence and notice files' @(Get-ChildItem -LiteralPath $ctx.Root -Recurse -File |
            Where-Object Name -Match '(licen[cs]e|copying|notice|copyright)' |
            ForEach-Object { $_.FullName.Substring($ctx.Root.Length + 1) }) -Max 80
    Write-Block 'postgres.exe imports' (Get-Imports (Join-Path $ctx.Bin 'postgres.exe'))
    $vc = @(Get-ChildItem -LiteralPath $ctx.Bin -File | Where-Object Name -Match '^(vcruntime|msvcp).*\.dll$' | ForEach-Object Name)
    Add-Note 'VC++ runtime DLLs in bin\' ($(if ($vc) { $vc -join ', ' } else { 'none' }))
    Invoke-Recorded 'postgres -V' (Join-Path $ctx.Bin 'postgres.exe') @('-V') | Out-Null
}

Invoke-Section 'initdb, pg_ctl start, psql, pg_ctl stop -m fast' {
    if (-not (Test-PortFree $ctx.Port)) { throw "port $($ctx.Port) is busy" }
    $ctx.Data = Join-Path $ctx.Work 'data'
    $init = Invoke-Recorded 'initdb' (Join-Path $ctx.Bin 'initdb.exe') @('-D', $ctx.Data, '-U', 'postgres', '-A', 'trust',
        '-E', 'UTF8', '--no-locale') -TimeoutSec 300 -Max 25
    Add-Check 'initdb succeeds under the runner account' ($init.Code -eq 0)
    $pgctl = Join-Path $ctx.Bin 'pg_ctl.exe'
    $log = Join-Path $ctx.Work 'postgres.log'
    $start = Invoke-Recorded 'pg_ctl start' $pgctl @('start', '-D', $ctx.Data, '-o', "-p $($ctx.Port) -h 127.0.0.1",
        '-l', $log, '-w', '-t', '60') -TimeoutSec 90 -Max 15
    Add-Check "pg_ctl start on 127.0.0.1:$($ctx.Port)" ($start.Code -eq 0)
    $q = Invoke-Recorded 'psql select 1' (Join-Path $ctx.Bin 'psql.exe') @('-h', '127.0.0.1', '-p', "$($ctx.Port)", '-U', 'postgres',
        '-w', '-X', '-A', '-t', '-c', 'select 1') -TimeoutSec 30 -Max 10
    Add-Check 'psql connects and gets 1' (($q.Code -eq 0) -and ($q.Output -contains '1'))
    $stop = Invoke-Recorded 'pg_ctl stop -m fast' $pgctl @('stop', '-D', $ctx.Data, '-m', 'fast', '-w', '-t', '60') -TimeoutSec 90 -Max 10
    Add-Check 'pg_ctl stop -m fast stops it' ($stop.Code -eq 0)
    Write-Block 'postgres.log' @(Get-Content -LiteralPath $log -ErrorAction SilentlyContinue) -Max 25
}

Invoke-Section 'postgres.exe started directly under the administrator token' {
    if (-not $ctx.Data) { throw 'no data folder' }
    $log = Join-Path $ctx.Work 'direct.log'
    $p = [SpikeNative]::StartLogged((Join-Path $ctx.Bin 'postgres.exe'), @('-D', $ctx.Data, '-p', "$($ctx.DirectPort)", '-h', '127.0.0.1'),
        $ctx.Work, $log)
    if ($p.WaitForExit(15000)) {
        Add-Note 'Result' "postgres.exe exited by itself with code $($p.ExitCode)"
    } else {
        Add-Note 'Result' 'postgres.exe ran under the administrator token; stopping it with pg_ctl stop -m fast'
        Invoke-Recorded 'pg_ctl stop -m fast' (Join-Path $ctx.Bin 'pg_ctl.exe') @('stop', '-D', $ctx.Data, '-m', 'fast', '-w', '-t', '60') -TimeoutSec 90 -Max 10 | Out-Null
        Add-Check 'It stopped' ($p.WaitForExit(30000))
    }
    Write-Block 'postgres.exe output' @(Get-Content -LiteralPath $log -ErrorAction SilentlyContinue) -Max 20
}

Invoke-Section 'initdb into a non-ASCII folder outside the ANSI code page' {
    $data = Join-Path $ctx.Work "data-$(Get-SpikeName wide)"
    $init = Invoke-Recorded 'initdb' (Join-Path $ctx.Bin 'initdb.exe') @('-D', $data, '-U', 'postgres', '-A', 'trust',
        '-E', 'UTF8', '--no-locale') -TimeoutSec 300 -Max 15
    Add-Check 'initdb succeeds' ($init.Code -eq 0)
    Add-Note 'Code pages' (Get-CodePages)
}

exit (Complete-Fragment)
