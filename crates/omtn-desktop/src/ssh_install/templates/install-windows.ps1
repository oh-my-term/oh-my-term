# Oh My Term - SSH-install channel A for Windows targets (gitea oh-my-term#5).
# Sent as `powershell -NoProfile -ExecutionPolicy Bypass -EncodedCommand
# <UTF16LE base64 of this script>` - base64 avoids every quoting hazard, so
# the script body below is free to use normal PowerShell syntax.
# SECRET-FREE, same stage protocol as the POSIX channel A:
#   OMT:STAGE <name> ok | fail
# Slots (charset-validated by script.rs):
#   <TASK_DIR>  staging dir under $env:USERPROFILE\.omt (SFTP target)
#   <PKG_NAME>  omtc-windows-<arch>-v<version>.exe.gz
#   <PKG_SHA256>  64-hex sha256
#   <OMTC_VERSION>  version string (display only)
$ErrorActionPreference = 'Stop'

function Stage([string]$name, [string]$result) {
    Write-Output "OMT:STAGE $name $result"
}
function Note([string]$text) {
    Write-Output "[omt-ssh-install] $text"
}

$taskDir = '@@TASK_DIR@@'
$pkgName = '@@PKG_NAME@@'
$pkgSha256 = '@@PKG_SHA256@@'
$installDir = Join-Path $env:USERPROFILE '.omt'
$client = Join-Path $installDir 'omtc.exe'

try {
    $pkgPath = Join-Path $taskDir $pkgName
    if (-not (Test-Path $pkgPath)) { Note 'package not found on target'; Stage 'package-verify' 'fail'; exit 1 }
    $got = (Get-FileHash -Algorithm SHA256 -Path $pkgPath).Hash.ToLower()
    if ($got -ne $pkgSha256) { Note 'package hash mismatch'; Stage 'package-verify' 'fail'; exit 1 }
    Stage 'package-verify' 'ok'

    New-Item -ItemType Directory -Force -Path $installDir | Out-Null
    $newPath = Join-Path $taskDir 'omtc.incoming.exe'
    $inStream = [System.IO.File]::OpenRead($pkgPath)
    try {
        $gz = New-Object System.IO.Compression.GZipStream($inStream, [System.IO.Compression.CompressionMode]::Decompress)
        $outStream = [System.IO.File]::Create($newPath)
        try { $gz.CopyTo($outStream) } finally { $outStream.Dispose() }
        $gz.Dispose()
    } finally { $inStream.Dispose() }

    Copy-Item -Force -Path $newPath -Destination ($client + '.new')
    Move-Item -Force -Path ($client + '.new') -Destination $client
    Remove-Item -Force -Path $newPath
    Stage 'binary-install' 'ok'
    Note "installed $client (@@OMTC_VERSION@@)"
    Stage 'channel-a' 'done'
    exit 0
} catch {
    Note $_.Exception.Message
    Stage 'channel-a' 'fail'
    exit 1
}
