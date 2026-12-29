param(
    [string]$Destination = 'target/zap-windows-php'
)

$ErrorActionPreference = 'Stop'
$phpUrl = 'https://downloads.php.net/~windows/releases/archives/php-8.6.1-nts-Win32-vs18-x64.zip'
$expected = '48dc7691fd204713785e348f1556abf799524ef53694d5b237de388342dbe397'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$package = New-Item -ItemType Directory -Path $Destination
$php = Join-Path $package.FullName 'php'
$archive = Join-Path $package.FullName 'php.zip'
Invoke-WebRequest -UseBasicParsing -Uri $phpUrl -OutFile $archive -TimeoutSec 180
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash -ne $expected) {
    throw 'PHP archive checksum mismatch'
}
Expand-Archive -LiteralPath $archive -DestinationPath $php
Remove-Item -LiteralPath $archive
Copy-Item (Join-Path $PSScriptRoot 'php.ini') -Destination $php
Copy-Item (Join-Path $PSScriptRoot 'zap.toml') -Destination $package.FullName
Copy-Item (Join-Path $root 'target/release/zap-server.exe'),(Join-Path $root 'LICENSE') -Destination $package.FullName
$www = New-Item -ItemType Directory -Path (Join-Path $package.FullName 'www')
Copy-Item (Join-Path $root 'www/index.html'),(Join-Path $root 'www/probe.php') -Destination $www.FullName
Push-Location $php
try {
    $modules = & .\php-cgi.exe -c php.ini -m
    if ($LASTEXITCODE -ne 0) { throw 'PHP CGI failed to start' }
    foreach ($module in 'mysqli','curl','gd','mbstring','openssl','zip','intl','fileinfo') {
        if ($module -notin $modules) { throw "Missing PHP extension $module" }
    }
} finally {
    Pop-Location
}
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $package.FullName 'zap-server.exe')).Hash
"$hash  zap-server.exe" | Set-Content -Encoding ascii -LiteralPath (Join-Path $package.FullName 'SHA256SUMS')
Write-Output "ZAP SHA256: $hash"
