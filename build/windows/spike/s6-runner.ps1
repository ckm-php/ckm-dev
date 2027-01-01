# S6 of the Windows research spike: what the windows-2025 runner is, so the
# other probes can be read right: the account, its elevation, UAC, code pages,
# and what is already installed that could hide a missing dependency. Read-only.
# Needs: FRAGMENT.
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Spike.psm1')

function Get-RegValue {
    param([string]$Path, [string]$Name)
    $item = Get-ItemProperty -LiteralPath $Path -ErrorAction SilentlyContinue
    if ($item -and ($item.PSObject.Properties.Name -contains $Name)) { return [string]$item.$Name }
    '(not set)'
}

Invoke-Section 'Account and elevation' {
    $id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    $admin = ([System.Security.Principal.WindowsPrincipal]$id).IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
    Add-Note 'User' "$($id.Name) ($($id.User.Value))"
    Add-Note 'Elevated (in the Administrators role now)' ([string]$admin)
    $groups = (Invoke-Tool 'whoami.exe' @('/groups', '/fo', 'csv')).Output
    Write-Block 'whoami /groups' $groups -Max 40
    Add-Note 'Integrity level' (($groups | Where-Object { $_ -match 'Mandatory Label' }) -join ' ')
    Write-Block 'whoami /priv' (Invoke-Tool 'whoami.exe' @('/priv', '/fo', 'csv')).Output -Max 40
}

Invoke-Section 'UAC' {
    $key = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
    foreach ($name in @('EnableLUA', 'ConsentPromptBehaviorAdmin', 'PromptOnSecureDesktop', 'FilterAdministratorToken')) {
        Add-Note $name (Get-RegValue $key $name)
    }
}

Invoke-Section 'System' {
    $os = Get-CimInstance Win32_OperatingSystem
    Add-Note 'Windows' "$($os.Caption) $($os.Version) build $($os.BuildNumber)"
    Add-Note 'Runner image' "$env:ImageOS $env:ImageVersion"
    Add-Note 'Code pages' (Get-CodePages)
    Add-Note 'Long paths enabled' (Get-RegValue 'HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem' 'LongPathsEnabled')
    Add-Note 'PowerShell' "$($PSVersionTable.PSVersion)"
    Add-Note 'VC++ 2015-2022 x64 runtime' (Get-RegValue 'HKLM:\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64' 'Version')
    Add-Note 'WebView2 runtime' (Get-RegValue 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' 'pv')
    # The folder Tauri's bundleVCRuntime copies from (see S5): the newest VC\Redist\MSVC version.
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $vs = if (Test-Path -LiteralPath $vswhere) { & $vswhere -latest -products * -property installationPath } else { $null }
    $crt = if ($vs) { @(Get-ChildItem -Path (Join-Path $vs 'VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\*.dll') -ErrorAction SilentlyContinue) } else { @() }
    Write-Block 'VC++ redistributable DLLs in Visual Studio (what bundleVCRuntime would ship)' @($crt | ForEach-Object { "$($_.FullName) ($($_.Length) bytes)" })
    Add-Note 'Temp folder' "$env:RUNNER_TEMP (drive free: $([int]((Get-PSDrive ($env:RUNNER_TEMP.Substring(0, 1))).Free / 1GB)) GB)"
}

Invoke-Section 'Already installed: services, commands on PATH, ports' {
    Write-Block 'Services (MySQL, PostgreSQL, nginx, W3SVC)' @(Get-Service -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match 'mysql|postgres|nginx|w3svc' } | ForEach-Object { "$($_.Name): $($_.Status), $($_.StartType)" })
    Write-Block 'php, mysql, psql, nginx, openssl, gpg, gpgv on PATH' @(foreach ($c in @('php', 'mysql', 'psql', 'nginx', 'openssl', 'gpg', 'gpgv')) {
            $found = @(Get-Command "$c.exe" -All -ErrorAction SilentlyContinue | ForEach-Object Source)
            "${c}: $(if ($found) { $found -join '; ' } else { 'not found' })"
        })
    Write-Block 'Listening on 3306, 5432, 33060, 80, 443' @(Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue |
            Where-Object LocalPort -In 3306, 5432, 33060, 80, 443 | ForEach-Object { "$($_.LocalAddress):$($_.LocalPort) pid $($_.OwningProcess)" })
}

exit (Complete-Fragment)
