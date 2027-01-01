# S2 of the Windows research spike: the official Nginx zip serving a PHP page
# through a php-cgi pool held in a Job, from prefixes with a space and with
# non-ASCII names, plus an HTTPS block when the SSL module is in. Research only.
# Needs: FRAGMENT, NGINX_ZIP, PHP_ZIP (8.5).
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Spike.psm1')

# Each Nginx run gets its own two ports, so no closing socket can block the next run.
$ctx = @{ Work = Join-Path $env:RUNNER_TEMP 's2'; HttpPort = 18078; HttpsPort = 18079; CgiPort = 19001; Ssl = $false }

$serverTemplate = @'
    server {
        listen 127.0.0.1:@PORT@@SSL@;
@TLS@        root html;
        location ~ \.php$ {
            fastcgi_pass 127.0.0.1:@CGI@;
            fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;
            include fastcgi_params;
        }
    }
'@

function Get-NginxConf {
    $server = $serverTemplate -replace '@CGI@', $ctx.CgiPort
    $servers = $server -replace '@PORT@', $ctx.HttpPort -replace '@SSL@', '' -replace '@TLS@', ''
    if ($ctx.Ssl) {
        $tls = "        ssl_certificate `"$($ctx.Cert -replace '\\', '/')`";`n        ssl_certificate_key `"$($ctx.Key -replace '\\', '/')`";`n"
        $servers += "`n" + ($server -replace '@PORT@', $ctx.HttpsPort -replace '@SSL@', ' ssl' -replace '@TLS@', $tls)
    }
    @"
worker_processes 1;
error_log logs/error.log info;
pid logs/nginx.pid;
events { worker_connections 64; }
http {
    include mime.types;
    default_type application/octet-stream;
    access_log logs/access.log;
$servers
}
"@
}

function Test-NginxPrefix {
    param([hashtable]$Case, [string]$Mode)
    $ctx.HttpPort += 2
    $ctx.HttpsPort += 2
    foreach ($port in @($ctx.HttpPort, $ctx.HttpsPort)) {
        if (-not (Test-PortFree $port)) { throw "port $port is busy" }
    }
    $prefix = Join-Path (Join-Path $ctx.Work $Case.Dir) "nginx-$($Mode -replace '\W', '')"
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $prefix) | Out-Null
    Copy-Item -LiteralPath $ctx.Src -Destination $prefix -Recurse
    Set-Content -LiteralPath (Join-Path $prefix 'html\index.html') -Value 'ck-spike-static' -Encoding utf8NoBOM
    Set-Content -LiteralPath (Join-Path $prefix 'html\index.php') -Encoding utf8NoBOM -Value (
        '<?php echo "ck-spike-php ", PHP_VERSION, " memory_limit=", ini_get("memory_limit"), " pid ", getmypid(), " ", PHP_BINARY, " ", __FILE__;')
    Set-Content -LiteralPath (Join-Path $prefix 'conf\ck-spike.conf') -Value (Get-NginxConf) -Encoding utf8NoBOM
    $exe = Join-Path $prefix 'nginx.exe'
    $nginxArgs = @('-c', 'conf/ck-spike.conf')
    if ($Mode -eq 'the -p prefix option') { $nginxArgs = @('-p', (($prefix -replace '\\', '/') + '/')) + $nginxArgs }
    Add-Note 'Prefix' $prefix
    Invoke-Recorded 'nginx -t' $exe ($nginxArgs + @('-t')) -WorkingDirectory $prefix | Out-Null
    $log = Join-Path $ctx.Work "nginx-$([guid]::NewGuid().ToString('N')).log"
    $p = [SpikeNative]::StartLogged($exe, $nginxArgs, $prefix, $log)
    try {
        $up = Wait-Port $ctx.HttpPort 20
        Add-Check 'Nginx starts and listens' $up
        if ($up) {
            $curl = Get-SystemCurl
            $static = Invoke-Tool $curl @('-sS', "http://127.0.0.1:$($ctx.HttpPort)/index.html")
            Add-Check 'Static page' ($static.Output -contains 'ck-spike-static') ($static.Output -join ' ')
            $php = Invoke-Tool $curl @('-sS', "http://127.0.0.1:$($ctx.HttpPort)/index.php")
            Add-Check 'PHP page through php-cgi' (($php.Output -join ' ') -match 'ck-spike-php') ($php.Output -join ' ')
            Add-Check "The pool's children got the parent's -d memory_limit=77M" (($php.Output -join ' ') -match 'memory_limit=77M')
            if ($ctx.Ssl) {
                $tls = Invoke-Tool $curl @('-sS', '-k', "https://127.0.0.1:$($ctx.HttpsPort)/index.php")
                Add-Check 'PHP page over HTTPS (self-signed, curl -k)' (($tls.Output -join ' ') -match 'ck-spike-php') ($tls.Output -join ' ')
            }
        }
    } finally {
        Invoke-Recorded 'nginx -s quit' $exe ($nginxArgs + @('-s', 'quit')) -WorkingDirectory $prefix | Out-Null
        $exited = $p.WaitForExit(20000)
        Add-Check 'nginx -s quit ends the master within 20 s' $exited
        Start-Sleep -Seconds 1
        $left = Get-ProcessesNamed 'nginx.exe'
        Add-Check 'No nginx.exe left' ($left.Count -eq 0) (($left | ForEach-Object ProcessId) -join ' ')
        foreach ($l in $left) { Stop-Process -Id $l.ProcessId -Force -ErrorAction SilentlyContinue }
        $logs = @(Get-Content -LiteralPath $log -ErrorAction SilentlyContinue) +
            @(Get-Content -LiteralPath (Join-Path $prefix 'logs\error.log') -ErrorAction SilentlyContinue)
        Write-Block 'Nginx output and error.log' $logs -Max 25
    }
}

Invoke-Section 'Unpack and nginx -V' {
    Expand-Zip $env:NGINX_ZIP (Join-Path $ctx.Work 'nginx-zip')
    $ctx.Src = Get-ZipRoot (Join-Path $ctx.Work 'nginx-zip')
    Write-Block 'Zip root' @(Get-ChildItem -LiteralPath $ctx.Src | ForEach-Object Name)
    $r = Invoke-Recorded 'nginx -V' (Join-Path $ctx.Src 'nginx.exe') @('-V') -WorkingDirectory $ctx.Src
    $ctx.Ssl = @($r.Output -match '--with-http_ssl_module').Count -gt 0
    Add-Note 'Built with --with-http_ssl_module' ([string]$ctx.Ssl)
    Write-Block 'nginx.exe imports' (Get-Imports (Join-Path $ctx.Src 'nginx.exe'))
    Add-Note 'Code pages' (Get-CodePages)
}

Invoke-Section 'A self-signed certificate for the HTTPS block' {
    if (-not $ctx.Ssl) { Add-Note 'Skipped' 'the zip has no SSL module'; return }
    $dir = New-Item -ItemType Directory -Force -Path (Join-Path $ctx.Work 'tls')
    $ctx.Cert = Join-Path $dir 'cert.pem'
    $ctx.Key = Join-Path $dir 'key.pem'
    $r = Invoke-Recorded 'openssl req' (Find-OpenSsl) @('req', '-x509', '-config', (Join-Path $PSScriptRoot 'ca.cnf'),
        '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes', '-keyout', $ctx.Key, '-out', $ctx.Cert,
        '-days', '2', '-subj', '/CN=localhost')
    if ($r.Code -ne 0) {
        $ctx.Ssl = $false
        throw 'openssl could not make the certificate; the HTTPS block is left out'
    }
}

Invoke-Section 'php-cgi pool in a Job (PHP_FCGI_CHILDREN=4, PHP_FCGI_MAX_REQUESTS=0)' {
    if (-not (Test-PortFree $ctx.CgiPort)) { throw "port $($ctx.CgiPort) is busy" }
    # A folder with a space: the pool re-runs php-cgi for each child, so its command line must survive that.
    $php = Join-Path $ctx.Work 'php with space'
    Expand-Zip $env:PHP_ZIP $php
    $env:PHP_FCGI_CHILDREN = '4'
    $env:PHP_FCGI_MAX_REQUESTS = '0'
    $cgi = Join-Path $php 'php-cgi.exe'
    $ctx.Job = [SpikeNative]::StartInJob($cgi, @('-n', '-d', 'cgi.force_redirect=0', '-d', 'memory_limit=77M',
            '-b', "127.0.0.1:$($ctx.CgiPort)"), $ctx.Work)
    Add-Check 'php-cgi listens' (Wait-Port $ctx.CgiPort 30)
    Start-Sleep -Seconds 2
    Write-Block 'php-cgi processes' @(Get-ProcessesNamed 'php-cgi.exe' | ForEach-Object {
            "pid $($_.ProcessId), parent $($_.ParentProcessId), in our Job: $([SpikeNative]::InJob($ctx.Job, $_.ProcessId))" })
    Add-Note 'Processes in the Job' "$([SpikeNative]::ActiveProcesses($ctx.Job)) (1 parent and 4 children if the pool works)"
}

$cases = @(
    @{ Name = 'a folder with a space'; Dir = 'ck dev space' },
    @{ Name = 'a non-ASCII folder inside the ANSI code page'; Dir = (Get-SpikeName cp) },
    @{ Name = 'a non-ASCII folder outside the ANSI code page'; Dir = (Get-SpikeName wide) }
)
foreach ($case in $cases) {
    foreach ($mode in @('the -p prefix option', 'its folder as the working directory')) {
        Invoke-Section "Nginx in $($case.Name), started with $mode" { Test-NginxPrefix $case $mode }
    }
}

Invoke-Section 'Stop php-cgi by ending its Job' {
    if (-not $ctx.Job) { throw 'php-cgi never started' }
    Write-Block 'php-cgi processes after the requests' @(Get-ProcessesNamed 'php-cgi.exe' | ForEach-Object { "pid $($_.ProcessId), parent $($_.ParentProcessId)" })
    [SpikeNative]::Terminate($ctx.Job)
    $deadline = (Get-Date).AddSeconds(10)
    while ([SpikeNative]::ActiveProcesses($ctx.Job) -gt 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    Add-Check 'The Job has no process left' ([SpikeNative]::ActiveProcesses($ctx.Job) -eq 0)
    $left = Get-ProcessesNamed 'php-cgi.exe'
    Add-Check 'No php-cgi.exe left on the runner' ($left.Count -eq 0) (($left | ForEach-Object ProcessId) -join ' ')
}

exit (Complete-Fragment)
