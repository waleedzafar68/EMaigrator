# Writes deploy\.env with new secrets, for "docker compose -f deploy/docker-compose.yml up -d". Never changes a file
# that is there. With a domain, the stack answers on https with a certificate for it.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\setup.ps1 [-Domain mail.example.com]
# For Windows PowerShell 5.1 and later. Only ASCII in this file: 5.1 reads it in the code page of the computer.
param([string]$Domain)
$ErrorActionPreference = 'Stop'

function Stop-Setup([int]$Code, [string]$Text) {
    [Console]::Error.WriteLine($Text)
    exit $Code
}

# As in setup.sh: letters, digits, "-" and dots, and no address such as 192.0.2.7: Caddy gets no public certificate for it here.
$label = '[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?'
$wrongDomain = $PSBoundParameters.ContainsKey('Domain') -and $Domain -cne 'localhost' -and
    $Domain -cnotmatch "\A($label\.)+(?=[A-Za-z])$label\z"
if ($args.Count -gt 0 -or $wrongDomain) {
    Stop-Setup 2 'Usage: powershell -ExecutionPolicy Bypass -File scripts\setup.ps1 [-Domain mail.example.com]'
}

$root = Split-Path $PSScriptRoot -Parent
$path = Join-Path $root 'deploy/.env'
$https = @()
if ($Domain) {
    $https = 'COMPOSE_PROFILES=https', "DOMAIN=$Domain", "WEB_ORIGIN=https://$Domain", 'TRUSTED_PROXIES=172.16.0.0/12,192.168.0.0/16'
}

$random = [Security.Cryptography.RandomNumberGenerator]::Create()
$key = New-Object byte[] 32
$random.GetBytes($key)
$password = New-Object byte[] 32
$random.GetBytes($password)
$version = (Select-String -LiteralPath (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.*)"$')[0].Matches[0].Groups[1].Value

$lines = @(
    "POSTGRES_PASSWORD=$(-join ($password | ForEach-Object { $_.ToString('x2') }))"
    "SECRET_MASTER_KEY=$([Convert]::ToBase64String($key))"
    "EMAIGRATOR_VERSION=$version"
) + $https
# Without a byte order mark, or Compose misreads the first name.
$bytes = (New-Object Text.UTF8Encoding $false).GetBytes(($lines -join "`n") + "`n")

try {
    # Fails when the file is there.
    $file = [IO.File]::Open($path, 'CreateNew', 'Write')
    try {
        # Still empty. On Windows the file has the rights of its folder.
        if ($IsLinux -or $IsMacOS) { chmod 600 $path }
        $file.Write($bytes, 0, $bytes.Length)
    } finally {
        $file.Dispose()
    }
} catch {
    if ((Test-Path -LiteralPath $path) -and (Get-Item -LiteralPath $path -Force).Length -gt 0) {
        # As in setup.sh: every form of the line that Compose reads. What this user cannot read is not called old.
        $line = '^[^#A-Za-z0-9_]*(export\s+)?EMAIGRATOR_VERSION\s*[=:]'
        $old = $false
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            try { $old = -not (Select-String -LiteralPath $path -Pattern $line -CaseSensitive -Quiet) } catch { }
        }
        if ($old) {
            Stop-Setup 1 'deploy/.env is from v0.1.0. Rename it to deploy/.env.v0.1.0 (if that name is taken, use another), keep it, and run this again.'
        }
        $noValue = @()
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            try {
                $content = @(Get-Content -LiteralPath $path)
                foreach ($name in 'POSTGRES_PASSWORD', 'SECRET_MASTER_KEY') {
                    # As in setup.sh: the last such line counts, and quotes with nothing in them are no value.
                    $last = @($content -cmatch "^[^#A-Za-z0-9_]*(export\s+)?$name\s*[=:]") | Select-Object -Last 1
                    if (("$last" -creplace '^[^=:]*[=:]', '').Trim() -cmatch '\A((''''|"")(\s+#.*)?)?\z') {
                        $noValue += "But $name has no value in it. Put that line back from your copy. If this installation never ran, move the file away and run this again."
                    }
                }
            } catch { }
        }
        if ($noValue) {
            $text = @('deploy/.env already exists and was not changed.') + $noValue
        } else {
            $text = @('deploy/.env already exists and was not changed. It holds the key and the password of this installation: with a new file the program cannot open its database.')
        }
        if ($Domain) {
            $text += 'For an update, change EMAIGRATOR_VERSION in it. For https, add these lines to it:'
            $text += $https
        } else {
            $text += 'For an update, change EMAIGRATOR_VERSION in it.'
        }
        $text += 'Then run: docker compose -f deploy/docker-compose.yml up -d --wait'
        $text += 'Move it away only for a new, empty installation, and keep it. In this folder, give the new one another COMPOSE_PROJECT_NAME in deploy/.env.'
        Stop-Setup 1 ($text -join "`n")
    }
    Stop-Setup 1 "deploy/.env could not be written. Delete the file if it is empty. $($_.Exception.Message)"
}

'deploy/.env is written. Keep a copy of it somewhere else, because without the key stored passwords cannot be read.'
if ($env:OS -eq 'Windows_NT') {
    'Other accounts of this computer may be able to read deploy/.env: it has the rights of its folder.'
}
'In the folder of EMaigrator:'
'Start:  docker compose -f deploy/docker-compose.yml up -d --wait'
'Then:   docker compose -f deploy/docker-compose.yml logs emaigrator   (the "Setup link" for the first account, or the reason why it does not start)'
'If a port was in use: free it (for the web page you can also change WEB_PORT), run docker compose -f deploy/docker-compose.yml down, then Start again.'
# -match: a name in capital letters is the same name.
if ($Domain -match '\A(.*\.)?localhost\z') {
    "The browser warns about https://$Domain, because Caddy makes that certificate itself."
} elseif ($Domain -match '\.(local|internal|home\.arpa)\z') {
    "$Domain must lead to this server in your network. The browser warns about https://$Domain, because Caddy makes that certificate itself."
} elseif ($Domain) {
    "https needs a public DNS record of $Domain for this server and its ports 80 and 443 open. What Caddy says: docker compose -f deploy/docker-compose.yml logs caddy"
}
