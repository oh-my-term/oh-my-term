# Oh My Term - SSH-install channel B for Windows targets (gitea oh-my-term#5).
# Also delivered via -EncodedCommand on a SECOND exec channel. Stdin of the
# powershell process carries the registration credentials as one JSON line,
# consumed by `omtc register --stdin-creds` only (EncodedCommand scripts
# never read stdin).
# Slots: <DEVICE_NAME> / <AUTHORIZED_PUBKEY> / <TASK_DIR>
$ErrorActionPreference = 'Stop'

function Stage([string]$name, [string]$result) {
    Write-Output "OMT:STAGE $name $result"
}
function Note([string]$text) {
    Write-Output "[omt-ssh-install] $text"
}

$omtc = Join-Path $env:USERPROFILE '.omt\omtc.exe'
$skipRegister = '@@SKIP_REGISTER@@' -eq '1'
if ('@@INSECURE_TLS@@' -eq '1') {
    $env:DANGER_ACCEPT_INVALID_CERTS = '1'
    $env:OMT_INTERNAL_DOMAINS = '@@INTERNAL_DOMAIN@@'
}

# Run one omtc subcommand, mirror its output, and report the REAL exit
# code. `if (& ...)` converts stdout to a bool (any output = true) and
# swallows the lines — including the Device Fingerprint we need upstream
# (codex review P2).
function RunOmtc {
    $out = & $omtc @args 2>&1
    $out | ForEach-Object { Write-Output $_ }
    return $LASTEXITCODE
}

try {
    if ($skipRegister) {
        Stage 'register' 'skipped'
    } elseif ((RunOmtc register --stdin-creds --name '@@DEVICE_NAME@@' --yes) -eq 0) {
        Stage 'register' 'ok'
    } else {
        Note 'omtc register failed'
        Stage 'register' 'fail'
        exit 1
    }

    if ((RunOmtc init --bootstrap-only) -eq 0) {
        Stage 'bootstrap' 'ok'
    } else {
        Note 'omtc init failed'
        Stage 'bootstrap' 'fail'
        exit 1
    }

    if ((RunOmtc autostart enable) -eq 0) {
        Stage 'autostart' 'ok'
    } else {
        Note 'autostart enable failed (non-fatal)'
        Stage 'autostart' 'partial'
    }

    $pubkey = '@@AUTHORIZED_PUBKEY@@'
    $sshDir = Join-Path $env:USERPROFILE '.ssh'
    $authKeys = Join-Path $sshDir 'authorized_keys'
    New-Item -ItemType Directory -Force -Path $sshDir | Out-Null
    if (-not (Test-Path $authKeys)) { New-Item -ItemType File -Path $authKeys | Out-Null }
    $existing = Get-Content -Raw -LiteralPath $authKeys -ErrorAction SilentlyContinue
    if (-not $existing -or ($existing -split "`n" -notcontains $pubkey)) {
        Add-Content -Path $authKeys -Value $pubkey
        Note 'authorized key deployed'
    } else {
        Note 'authorized key already present'
    }
    Stage 'authorized-key' 'ok'

    Remove-Item -Recurse -Force -Path '@@TASK_DIR@@' -ErrorAction SilentlyContinue
    Stage 'channel-b' 'done'
    exit 0
} catch {
    Note $_.Exception.Message
    Stage 'channel-b' 'fail'
    exit 1
}
