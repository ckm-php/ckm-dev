# S1 of the Windows research spike: the official PHP NTS zip for one line.
# Extensions, php -m, phpredis, mail() to a local SMTP listener and the VC++
# imports. The php-cgi pool is in S2, behind Nginx. Research only.
# Needs: FRAGMENT, PHP_LINE, PHP_ZIP, REDIS_ZIP.
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Spike.psm1')

$ctx = @{ Work = Join-Path $env:RUNNER_TEMP 's1' }
$wanted = @('pgsql', 'pdo_pgsql', 'openssl', 'curl', 'mbstring', 'intl', 'sodium', 'zip', 'gd', 'opcache',
    'mysqli', 'pdo_mysql', 'pdo_sqlite', 'sqlite3', 'fileinfo', 'exif', 'soap', 'sockets', 'xsl', 'bz2',
    'gettext', 'gmp', 'ftp', 'ldap', 'tidy')

function Write-Ini {
    param([string]$Path, [string[]]$Extensions, [string[]]$Extra = @())
    $lines = @("extension_dir=`"$($ctx.Ext -replace '\\', '/')`"")
    foreach ($e in $Extensions) {
        if ($e -eq 'opcache') { $lines += 'zend_extension=opcache' } else { $lines += "extension=$e" }
    }
    Set-Content -LiteralPath $Path -Value ($lines + $Extra) -Encoding utf8NoBOM
}

Invoke-Section 'Unpack and identify' {
    Expand-Zip $env:PHP_ZIP (Join-Path $ctx.Work 'php')
    $ctx.Root = Join-Path $ctx.Work 'php'
    $ctx.Php = Join-Path $ctx.Root 'php.exe'
    $ctx.Ext = Join-Path $ctx.Root 'ext'
    Add-Check 'php.exe and php-cgi.exe are in the zip root' ((Test-Path $ctx.Php) -and (Test-Path (Join-Path $ctx.Root 'php-cgi.exe')))
    Add-Note 'php-fpm.exe in the zip' ([string](Test-Path (Join-Path $ctx.Root 'php-fpm.exe')))
    Invoke-Recorded 'php -v' $ctx.Php @('-n', '-v') | Out-Null
    Invoke-Recorded 'php-cgi -v' (Join-Path $ctx.Root 'php-cgi.exe') @('-n', '-v') | Out-Null
    $info = Invoke-Tool $ctx.Php @('-n', '-i')
    Write-Block 'php -i (build lines)' @($info.Output | Where-Object { $_ -match '^(Thread Safety|Compiler|Architecture|PHP Extension Build|Zend Extension Build|Configure Command)' })
    Write-Block 'Zip root: programs and DLLs' @(Get-ChildItem -LiteralPath $ctx.Root -File | Where-Object Extension -In '.exe', '.dll' | ForEach-Object { "$($_.Name) ($($_.Length) bytes)" })
}

Invoke-Section 'Extensions in ext\' {
    $ctx.Dlls = @(Get-ChildItem -LiteralPath $ctx.Ext -Filter 'php_*.dll' | ForEach-Object { $_.BaseName.Substring(4) } | Sort-Object)
    Write-Block 'ext\php_*.dll' @($ctx.Dlls -join ' ')
    $missing = @($wanted | Where-Object { $_ -notin $ctx.Dlls })
    Add-Note 'Wanted extensions with no DLL' ($(if ($missing) { $missing -join ', ' } else { 'none' }))
}

Invoke-Section 'php -m with the wanted extensions' {
    $ctx.Load = @($wanted | Where-Object { $_ -in $ctx.Dlls })
    $ctx.Ini = Join-Path $ctx.Work 'wanted.ini'
    Write-Ini $ctx.Ini $ctx.Load
    $r = Invoke-Recorded 'php -m (wanted set)' $ctx.Php @('-n', '-c', $ctx.Ini, '-m') -Max 80
    $modules = @($r.Output | ForEach-Object { $_.Trim().ToLowerInvariant() })
    foreach ($e in $wanted) {
        $name = if ($e -eq 'opcache') { 'zend opcache' } else { $e }
        $how = if ($e -in $ctx.Load) { 'loaded from its DLL' } else { 'no DLL; built in?' }
        Add-Check "$e in php -m" ($name -in $modules) $how
    }
    $warnings = @($r.Output | Where-Object { $_ -match 'Warning|Unable to load|error' })
    Add-Check 'No startup warnings with the wanted set' ($warnings.Count -eq 0) ($warnings -join ' | ')
}

Invoke-Section 'php -m with every DLL in ext\' {
    $all = Join-Path $ctx.Work 'all.ini'
    Write-Ini $all $ctx.Dlls
    $r = Invoke-Tool $ctx.Php @('-n', '-c', $all, '-m')
    $warnings = @($r.Output | Where-Object { $_ -match 'Warning|Unable to load' })
    Write-Block 'Load warnings with every DLL (missing third-party libraries show here)' $warnings
}

Invoke-Section "phpredis $env:PHPREDIS_VERSION (PECL Windows build)" {
    $dir = Join-Path $ctx.Work 'redis'
    Expand-Zip $env:REDIS_ZIP $dir
    Write-Block 'phpredis zip contents' @(Get-ChildItem -LiteralPath $dir -Recurse -File | ForEach-Object { "$($_.FullName.Substring($dir.Length + 1)) ($($_.Length) bytes)" })
    $dll = @(Get-ChildItem -LiteralPath $dir -Recurse -Filter 'php_redis.dll')[0].FullName
    $ini = Join-Path $ctx.Work 'redis.ini'
    Write-Ini $ini $ctx.Load @("extension=`"$($dll -replace '\\', '/')`"")
    $ri = Invoke-Recorded 'php --ri redis' $ctx.Php @('-n', '-c', $ini, '--ri', 'redis')
    Add-Check 'phpredis loads' (($ri.Code -eq 0) -and ($ri.Output -match 'Redis Version')) ''
    $r = Invoke-Tool $ctx.Php @('-n', '-c', $ini, '-r', 'echo class_exists("Redis") ? "Redis class present" : "no Redis class";')
    Add-Check 'The Redis class exists' ($r.Output -contains 'Redis class present') ($r.Output -join ' ')
    Write-Block 'php_redis.dll imports' (Get-Imports $dll)
}

Invoke-Section 'mail() to a local SMTP listener (SMTP, smtp_port)' {
    $port = 11025
    if (-not (Test-PortFree $port)) { throw "port $port is busy" }
    $transcript = Join-Path $ctx.Work 'smtp.txt'
    $sink = [SpikeNative]::StartSmtpSink($port, $transcript)
    $code = 'var_dump(mail("to@ck.test", "CK spike", "Body line"));'
    $r = Invoke-Recorded 'php mail()' $ctx.Php @('-n', '-c', $ctx.Ini, '-d', 'SMTP=127.0.0.1', '-d', "smtp_port=$port",
        '-d', 'sendmail_from=spike@ck.test', '-r', $code) -TimeoutSec 60
    $sink.Join(10000) | Out-Null
    $lines = if (Test-Path $transcript) { @(Get-Content -LiteralPath $transcript) } else { @('(no transcript)') }
    Write-Block 'What the listener received' $lines
    Add-Check 'mail() returns true' ($r.Output -contains 'bool(true)')
    Add-Check 'The message reached the listener' (($lines -match 'Subject: CK spike').Count -gt 0)
}

Invoke-Section 'VC++ runtime' {
    foreach ($f in @('php.exe', 'php-cgi.exe', 'php8.dll')) {
        $p = Join-Path $ctx.Root $f
        if (Test-Path $p) { Write-Block "$f imports" (Get-Imports $p) }
    }
    $vc = @(Get-ChildItem -LiteralPath $ctx.Root -Recurse -File | Where-Object Name -Match '^(vcruntime|msvcp).*\.dll$' | ForEach-Object Name)
    Add-Note 'VC++ runtime DLLs shipped in the zip' ($(if ($vc) { $vc -join ', ' } else { 'none (needs the VC++ runtime on the PC)' }))
}

exit (Complete-Fragment)
