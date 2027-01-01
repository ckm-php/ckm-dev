# S8 of the Windows research spike: does Windows enforce the local CA's name
# constraints from the machine Root store? A throwaway CA with the ck-certs
# profile (ca.cnf) signs a site.test, an example.com and a 127.0.0.1 leaf;
# each is served by `openssl s_server` and checked by Windows' own curl
# (Schannel) and .NET's SslStream and X509Chain (CryptoAPI). The CA is in
# LocalMachine\Root only between the two control runs, on this throwaway runner;
# the workflow's cleanup step removes it again if this script dies.
# Needs: FRAGMENT, GITHUB_ENV, GITHUB_RUN_ID.
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Spike.psm1')

$ctx = @{ Work = Join-Path $env:RUNNER_TEMP 's8'; Servers = @() }
$cnf = Join-Path $PSScriptRoot 'ca.cnf'
$leaves = @(
    @{ Id = 'test'; Host = 'site.test'; Port = 18443; Ext = 'leaf_test' },
    @{ Id = 'com'; Host = 'example.com'; Port = 18444; Ext = 'leaf_com' },
    @{ Id = 'ip'; Host = '127.0.0.1'; Port = 18445; Ext = 'leaf_ip' }
)

function Invoke-OpenSsl {
    param([string[]]$Arguments)
    $r = Invoke-Tool $ctx.OpenSsl $Arguments -WorkingDirectory $ctx.Work
    if ($r.Code -ne 0) { throw "openssl $($Arguments[0]) failed: $($r.Output -join ' ')" }
}

# Windows' curl (Schannel) and .NET's SslStream against one leaf's server.
function Test-Leaf {
    param([hashtable]$Leaf, [string]$When)
    $url = "https://$($Leaf.Host):$($Leaf.Port)/"
    $curlArgs = @('-sS', '-o', 'NUL', '-w', '%{http_code}', '--ssl-no-revoke')
    if ($Leaf.Id -ne 'ip') { $curlArgs += @('--resolve', "$($Leaf.Host):$($Leaf.Port):127.0.0.1") }
    $curl = Invoke-Recorded "curl.exe $($Leaf.Host) ($When)" (Get-SystemCurl) ($curlArgs + @($url)) -Max 10
    $tls = [SpikeNative]::TlsProbe($Leaf.Host, $Leaf.Port)
    Write-Block ".NET SslStream $($Leaf.Host) ($When)" @($tls -split "`r?`n")
    [pscustomobject]@{
        CurlOk = ($curl.Code -eq 0) -and ($curl.Output -contains '200')
        CurlText = ($curl.Output -join ' ')
        DotnetOk = $tls -match 'policy errors: None'
        NameConstraint = $tls -match 'NameConstraint'
    }
}

Invoke-Section 'Tools' {
    $ctx.OpenSsl = Find-OpenSsl
    New-Item -ItemType Directory -Force -Path $ctx.Work | Out-Null
    Invoke-Recorded 'openssl version' $ctx.OpenSsl @('version') | Out-Null
    Invoke-Recorded 'Windows curl (expect Schannel)' (Get-SystemCurl) @('-V') | Out-Null
}

Invoke-Section 'A throwaway CA with the ck-certs profile and three leaves' {
    $ca = Join-Path $ctx.Work 'ca.crt'
    Invoke-OpenSsl @('req', '-x509', '-config', $cnf, '-extensions', 'ca_ext', '-newkey', 'ec', '-pkeyopt',
        'ec_paramgen_curve:P-256', '-nodes', '-keyout', (Join-Path $ctx.Work 'ca.key'), '-out', $ca,
        '-days', '3653', '-sha256', '-subj', "/CN=CK Dev Spike CA $env:GITHUB_RUN_ID")
    $dump = Invoke-Tool $ctx.OpenSsl @('x509', '-in', $ca, '-noout', '-text')
    Write-Block 'The CA' $dump.Output -Max 45
    foreach ($leaf in $leaves) {
        $leaf.Crt = Join-Path $ctx.Work "$($leaf.Id).crt"
        $leaf.Key = Join-Path $ctx.Work "$($leaf.Id).key"
        $csr = Join-Path $ctx.Work "$($leaf.Id).csr"
        Invoke-OpenSsl @('req', '-new', '-config', $cnf, '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256',
            '-nodes', '-keyout', $leaf.Key, '-out', $csr, '-subj', "/CN=$($leaf.Host)")
        Invoke-OpenSsl @('x509', '-req', '-in', $csr, '-CA', $ca, '-CAkey', (Join-Path $ctx.Work 'ca.key'),
            '-set_serial', "$(Get-Random -Minimum 1000 -Maximum 2147483647)", '-days', '731', '-sha256',
            '-extfile', $cnf, '-extensions', $leaf.Ext, '-out', $leaf.Crt)
        $text = (Invoke-Tool $ctx.OpenSsl @('x509', '-in', $leaf.Crt, '-noout', '-ext',
                'basicConstraints,keyUsage,extendedKeyUsage,subjectAltName,nameConstraints')).Output
        Write-Block "Leaf $($leaf.Host): extensions" $text
    }
    $ctx.Ca = [System.Security.Cryptography.X509Certificates.X509Certificate2]::CreateFromPem([System.IO.File]::ReadAllText($ca))
}

Invoke-Section 'Listeners (openssl s_server, one port per leaf)' {
    foreach ($leaf in $leaves) {
        if (-not (Test-PortFree $leaf.Port)) { throw "port $($leaf.Port) is busy" }
        $log = Join-Path $ctx.Work "s_server-$($leaf.Id).log"
        $ctx.Servers += [SpikeNative]::StartLogged($ctx.OpenSsl, @('s_server', '-accept', "127.0.0.1:$($leaf.Port)",
                '-cert', $leaf.Crt, '-key', $leaf.Key, '-www'), $ctx.Work, $log)
        Add-Check "s_server for $($leaf.Host) listens on $($leaf.Port)" (Wait-Port $leaf.Port 20)
    }
}

try {
    Invoke-Section 'Control: before the CA is trusted' {
        $r = Test-Leaf $leaves[0] 'CA not trusted'
        Add-Check 'site.test is refused while the CA is not trusted' (-not $r.CurlOk -and -not $r.DotnetOk) $r.CurlText
    }

    Invoke-Section 'Trust the CA in LocalMachine\Root' {
        # Recorded first, so the workflow's cleanup finds it even if this step dies.
        "CA_THUMBPRINT=$($ctx.Ca.Thumbprint)" | Out-File -FilePath $env:GITHUB_ENV -Append -Encoding utf8NoBOM
        $store = [System.Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
        $store.Open('ReadWrite')
        try { $store.Add($ctx.Ca) } finally { $store.Close() }
        $ctx.Trusted = $true
        Add-Note 'Imported' "thumbprint $($ctx.Ca.Thumbprint)"
    }

    Invoke-Section 'With the CA trusted' {
        $r = Test-Leaf $leaves[0] 'CA trusted'
        Add-Check 'site.test is accepted by curl.exe (Schannel)' $r.CurlOk $r.CurlText
        Add-Check 'site.test is accepted by .NET SslStream' $r.DotnetOk
        $noRevoke = Invoke-Recorded 'curl.exe site.test without --ssl-no-revoke' (Get-SystemCurl) @('-sS', '-o', 'NUL',
            '-w', '%{http_code}', '--resolve', "site.test:$($leaves[0].Port):127.0.0.1", "https://site.test:$($leaves[0].Port)/") -Max 10
        Add-Note 'Without --ssl-no-revoke' "exit $($noRevoke.Code): $($noRevoke.Output -join ' ')"
        foreach ($leaf in $leaves[1..2]) {
            $r = Test-Leaf $leaf 'CA trusted'
            Add-Check "$($leaf.Host) is refused by curl.exe (Schannel)" (-not $r.CurlOk) $r.CurlText
            Add-Check "$($leaf.Host) is refused by .NET for a name constraint, not another reason" ((-not $r.DotnetOk) -and $r.NameConstraint)
        }
        try {
            $w = Invoke-WebRequest -Uri "https://127.0.0.1:$($leaves[2].Port)/" -UseBasicParsing -TimeoutSec 20
            Add-Check 'Invoke-WebRequest refuses the 127.0.0.1 leaf' $false "status $($w.StatusCode)"
        } catch {
            Add-Check 'Invoke-WebRequest refuses the 127.0.0.1 leaf' $true $_.Exception.Message
        }
        Add-Note 'Invoke-WebRequest for site.test and example.com' 'not run: the runner has no hosts entry for them and the spike never edits the hosts file; the SslStream probe above is the PowerShell leg'
        foreach ($leaf in $leaves) {
            Write-Block "X509Chain for the $($leaf.Host) leaf" @([SpikeNative]::ChainProbe($leaf.Crt) -split "`r?`n")
        }
        Invoke-Recorded 'certutil -verify example.com' (Join-Path $env:SystemRoot 'System32\certutil.exe') @('-verify', $leaves[1].Crt) -Max 30 | Out-Null
    }
} finally {
    Invoke-Section 'Remove the CA and check again' {
        if ($ctx.Ca) {
            $store = [System.Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
            $store.Open('ReadWrite')
            try {
                foreach ($c in @($store.Certificates.Find('FindByThumbprint', $ctx.Ca.Thumbprint, $false))) { $store.Remove($c) }
                $left = @($store.Certificates.Find('FindByThumbprint', $ctx.Ca.Thumbprint, $false)).Count
            } finally { $store.Close() }
            Add-Check 'The CA is gone from LocalMachine\Root' ($left -eq 0)
            if ($ctx.Trusted) {
                $r = Test-Leaf $leaves[0] 'CA removed'
                Add-Check 'site.test is refused again after the removal' (-not $r.CurlOk -and -not $r.DotnetOk) $r.CurlText
            }
        }
    }
    foreach ($p in $ctx.Servers) {
        if (-not $p.HasExited) { $p.Kill($true) }
    }
}

exit (Complete-Fragment)
