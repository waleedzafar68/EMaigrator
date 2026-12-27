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

$wrongDomain = $PSBoundParameters.ContainsKey('Domain') -and $Domain -notmatch '\A[A-Za-z0-9][A-Za-z0-9.-]*\z'
if ($args.Count -gt 0 -or $wrongDomain) {
    Stop-Setup 2 'Usage: powershell -ExecutionPolicy Bypass -File scripts\setup.ps1 [-Domain mail.example.com]'
}

$root = Split-Path $PSScriptRoot -Parent
$path = Join-Path $root 'deploy/.env'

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
)
if ($Domain) {
    $lines += 'COMPOSE_PROFILES=https', "DOMAIN=$Domain", "WEB_ORIGIN=https://$Domain", 'TRUSTED_PROXIES=172.16.0.0/12,192.168.0.0/16'
}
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
        Stop-Setup 1 'deploy/.env already exists and was not changed. Move it away first to make a new one.'
    }
    Stop-Setup 1 "deploy/.env could not be written. Delete the file if it is empty. $($_.Exception.Message)"
}
'deploy/.env is written. Keep a copy of it somewhere else, because without the key stored passwords cannot be read.'
