# Oh My Term - v3 setup-token installer for Windows.
#
# Invoked from the Add Device dialog after the browser downloads this file:
#   $env:OMT_SETUP_TOKEN='...'; $env:OMT_SERVER_URL='https://host';
#   $env:OMT_RELEASE_HOST='https://host/dist'; powershell -File install-v3.ps1

$ErrorActionPreference = 'Stop'

if ($PSVersionTable.PSVersion.Major -lt 6) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
}

function Die([string]$Message) {
    [Console]::Error.WriteLine("[install-v3.ps1] ERROR: $Message")
    exit 1
}

function Info([string]$Message) {
    Write-Host "[install-v3.ps1] $Message"
}

function Require-Env([string]$Name) {
    $Value = [Environment]::GetEnvironmentVariable($Name)
    if ([string]::IsNullOrWhiteSpace($Value)) {
        Die "$Name env var required"
    }
    return $Value
}

$DirectMode = ($env:OMT_DIRECT -eq '1')
if (-not $DirectMode) {
    $SetupToken = Require-Env 'OMT_SETUP_TOKEN'
    $ServerUrl = (Require-Env 'OMT_SERVER_URL').TrimEnd('/')
} else {
    $SetupToken = ''
    $ServerUrl = ''
}
$ReleaseHost = (Require-Env 'OMT_RELEASE_HOST').TrimEnd('/')
$AuthorizedPubkey = Require-Env 'OMT_AUTHORIZED_PUBKEY'
$ReleasePubkeyB64 = if ($env:OMT_RELEASE_PUBKEY_B64) { $env:OMT_RELEASE_PUBKEY_B64 } else { '@@RELEASE_PUBKEY_B64@@' }
if ([string]::IsNullOrWhiteSpace($ReleasePubkeyB64) -or $ReleasePubkeyB64.Contains('@@')) {
    Die 'OMT_RELEASE_PUBKEY_B64 is not rendered; rebuild install-v3.ps1 via make sign-release'
}

# First-install trust root: this installer and the release pubkey it embeds
# come from the same origin, so a compromised release host can replace both
# together. Print the pubkey fingerprint for out-of-band comparison before
# this key is pinned on the device (docs/deploy/release-ceremony.md).
$ReleasePubkeyFingerprint = [BitConverter]::ToString(
    [System.Security.Cryptography.SHA256]::Create().ComputeHash(
        [Convert]::FromBase64String($ReleasePubkeyB64))).Replace('-', '').ToLowerInvariant()
Info "Embedded release pubkey fingerprint (sha256): $ReleasePubkeyFingerprint"
Info "Compare this fingerprint via a trusted out-of-band channel before continuing."

$WebOptions = @{}
if ($env:OMT_INSECURE -eq '1') {
    $env:DANGER_ACCEPT_INVALID_CERTS = '1'
    if ($PSVersionTable.PSVersion.Major -ge 6) {
        $WebOptions['SkipCertificateCheck'] = $true
    } else {
        [System.Net.ServicePointManager]::ServerCertificateValidationCallback = { $true }
    }
}

function Invoke-WithRetry {
    param([Parameter(Mandatory=$true)][scriptblock]$Action, [string]$Label)
    $Attempts = 3
    for ($i = 1; $i -le $Attempts; $i++) {
        try {
            return & $Action
        } catch {
            if ($i -ge $Attempts) { throw }
            $Backoff = 2 * $i
            Info "${Label}: attempt ${i}/$Attempts failed: $($_.Exception.Message); retrying in ${Backoff}s"
            Start-Sleep -Seconds $Backoff
        }
    }
}

function Fetch-Json([string]$Url) {
    return Invoke-WithRetry -Label "GET $Url" -Action {
        return Invoke-RestMethod @WebOptions -Uri $Url
    }
}

# Invoke-WebRequest follows redirects out of the box (-MaximumRedirection
# defaults to 5), which this channel needs: the flat GitHub anchor
# releases/latest/download/<file> 302s to objects.githubusercontent.com. But
# neither Windows PowerShell 5.1 nor 7.x offers curl's --proto-redir, and a
# check that only inspects the FINAL URI misses the middle of the chain --
# .NET happily walks an https -> http hop and lands back on https, so the
# downgrade (and the plaintext round trip that decides where the content came
# from) would never be seen. The artifact/metadata fetches therefore follow
# redirects BY HAND: -MaximumRedirection 0 turns every 3xx into an error whose
# Location is inspected and policy-checked BEFORE the next hop is requested.
# Policy per hop = the SAME triple Assert-SecureReleaseHost applies to the
# initial URL (https, or http on loopback / with the explicit override),
# bounded like curl's --max-redirs 5 in install-v3.sh.
function Assert-AllowedReleaseUri([Uri]$Uri, [string]$Label) {
    if ($Uri.Scheme -eq 'https') {
        return
    }
    if ($Uri.Scheme -eq 'http') {
        $HostName = $Uri.Host.ToLowerInvariant()
        if ($HostName -eq 'localhost' -or $HostName -eq '127.0.0.1' -or $HostName -eq '::1') {
            return
        }
        if ($env:OMT_ALLOW_INSECURE_RELEASE_HOST -eq '1') {
            return
        }
    }
    Die "${Label}: refusing non-https request target $($Uri.AbsoluteUri) (https only, unless loopback or OMT_ALLOW_INSECURE_RELEASE_HOST=1)"
}

# Pull the Location header out of a 3xx failure on PowerShell 7.x: the
# redirect surfaces as an exception whose Response is a
# System.Net.Http.HttpResponseMessage. It may be nested an inner exception
# deep, so walk the chain and take the first header that resolves.
function Get-RedirectLocation($ErrorRecord, [Uri]$BaseUrl) {
    $Exc = $ErrorRecord.Exception
    for ($Depth = 0; $null -ne $Exc -and $Depth -lt 5; $Depth++) {
        $Response = $Exc.Response
        if ($null -ne $Response -and $Response.Headers.Location) {
            $Location = $Response.Headers.Location
            if (-not $Location.IsAbsoluteUri) {
                $Location = [Uri]::new($BaseUrl, $Location)
            }
            return $Location
        }
        $Exc = $Exc.InnerException
    }
    return $null
}

# One request with automatic redirect following DISABLED.
# Returns @{ redirect = <Uri> } for a 3xx (Location resolved), otherwise
# @{ content = <body string> } (Fetch-Text) or @{ file = <path> } (downloads).
function Invoke-RequestNoFollow {
    param(
        [Parameter(Mandatory=$true)][Uri]$Uri,
        [Parameter(Mandatory=$true)][string]$Label,
        [string]$OutFile
    )
    $RequestArgs = @{ Uri = $Uri.AbsoluteUri; MaximumRedirection = 0 }
    if ($OutFile) {
        # -PassThru makes -OutFile hand back the response object at all.
        $RequestArgs['OutFile'] = $OutFile
        $RequestArgs['PassThru'] = $true
    }
    if ($PSVersionTable.PSVersion.Major -lt 6) {
        # Windows PowerShell 5.1 does NOT throw on a redirect with
        # -MaximumRedirection 0: .NET hands the 3xx back as a normal response
        # and the cmdlet only writes a NON-terminating "MaximumRedirectExceeded"
        # error whose record carries no response (so the Location would be
        # unreachable from a catch). Silence that error and read the 3xx off
        # the returned response object instead. Genuine failures (4xx/5xx,
        # DNS, TLS) are terminating errors and still throw.
        $Response = Invoke-WebRequest @WebOptions -UseBasicParsing -ErrorAction SilentlyContinue @RequestArgs
        if ($null -eq $Response) {
            throw "${Label}: request returned no response"
        }
        $Status = [int]$Response.BaseResponse.StatusCode
        if ($Status -ge 300 -and $Status -lt 400) {
            $Raw = $Response.BaseResponse.Headers['Location']
            if (-not $Raw) {
                Die "${Label}: HTTP $Status redirect without a Location header"
            }
            $Location = [Uri]$Raw
            if (-not $Location.IsAbsoluteUri) {
                $Location = [Uri]::new($Uri, $Location)
            }
            return @{ redirect = $Location }
        }
        if ($OutFile) {
            return @{ file = $OutFile }
        }
        return @{ content = $Response.Content }
    }
    try {
        $Response = Invoke-WebRequest @WebOptions @RequestArgs
    } catch {
        $Location = Get-RedirectLocation $_ $Uri
        if ($null -eq $Location) { throw }  # a real failure, not a redirect
        return @{ redirect = $Location }
    }
    if ($OutFile) {
        return @{ file = $OutFile }
    }
    return @{ content = $Response.Content }
}

function Invoke-PolicyRedirect {
    param(
        [Parameter(Mandatory=$true)][string]$Url,
        [Parameter(Mandatory=$true)][string]$Label,
        [string]$OutFile
    )
    $Current = [Uri]$Url
    $MaxHops = 5
    for ($Hop = 0; $Hop -le $MaxHops; $Hop++) {
        # Every hop is checked BEFORE it is requested, the first one included.
        Assert-AllowedReleaseUri $Current $Label
        $Result = Invoke-RequestNoFollow -Uri $Current -Label $Label -OutFile $OutFile
        if ($null -eq $Result['redirect']) {
            if ($OutFile) { return }
            return $Result['content']
        }
        if ($Hop -ge $MaxHops) {
            Die "${Label}: more than $MaxHops redirects (possible redirect loop)"
        }
        Info "${Label}: redirect -> $($Result['redirect'].AbsoluteUri)"
        $Current = $Result['redirect']
    }
}

function Fetch-Text([string]$Url) {
    return Invoke-WithRetry -Label "GET $Url" -Action {
        return Invoke-PolicyRedirect -Url $Url -Label "GET $Url"
    }
}

function Download-File([string]$Url, [string]$OutFile) {
    Invoke-WithRetry -Label "GET $Url" -Action {
        Remove-Item -Force $OutFile -ErrorAction SilentlyContinue
        Invoke-PolicyRedirect -Url $Url -Label "GET $Url" -OutFile $OutFile | Out-Null
    }
    if (-not (Test-Path $OutFile)) {
        Die "downloaded file is missing: $OutFile (security software may have quarantined it -- whitelist it and rerun)"
    }
}

function Assert-SecureReleaseHost([string]$Url) {
    try {
        $Parsed = [Uri]$Url
    } catch {
        Die 'release host must be an https:// URL'
    }
    if ($Parsed.Scheme -eq 'https') {
        return
    }
    if ($Parsed.Scheme -eq 'http') {
        $HostName = $Parsed.Host.ToLowerInvariant()
        if ($HostName -eq 'localhost' -or $HostName -eq '127.0.0.1' -or $HostName -eq '::1') {
            return
        }
        if ($env:OMT_ALLOW_INSECURE_RELEASE_HOST -eq '1') {
            return
        }
    }
    Die 'release host must use https:// unless it is localhost or OMT_ALLOW_INSECURE_RELEASE_HOST=1 is set'
}

function Assert-SecureOmtsUrl([string]$Url) {
    try {
        $Parsed = [Uri]$Url
    } catch {
        Die 'OMT_SERVER_URL must be an https:// URL'
    }
    if ($Parsed.Scheme -eq 'https') {
        return
    }
    if ($Parsed.Scheme -eq 'http') {
        $HostName = $Parsed.Host.ToLowerInvariant()
        if ($HostName -eq 'localhost' -or $HostName -eq '127.0.0.1' -or $HostName -eq '::1') {
            return
        }
        if ($env:OMT_ALLOW_INSECURE_TRANSPORT -eq '1') {
            return
        }
    }
    Die 'OMT_SERVER_URL must use https:// unless it is localhost or OMT_ALLOW_INSECURE_TRANSPORT=1 is set'
}

function Require-Command([string]$Name) {
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        Die "required tool not found: $Name"
    }
}

function Get-AuthorizedPubkeyKeyId([string]$Line) {
    if ($Line -match "[`r`n`t]") {
        Die 'OMT_AUTHORIZED_PUBKEY must be a single OpenSSH public key line'
    }
    $Parts = $Line.Trim().Split([char[]]@(' '), [StringSplitOptions]::RemoveEmptyEntries)
    if ($Parts.Length -lt 2 -or $Parts[0] -cnotin @('ssh-ed25519', 'ecdsa-sha2-nistp384') -or [string]::IsNullOrWhiteSpace($Parts[1])) {
        Die 'OMT_AUTHORIZED_PUBKEY must be an Ed25519 or P-384 key'
    }
    return $Parts[0] + ' ' + $Parts[1]
}

function Get-ArtifactVersion([string]$Name) {
    # Accepts bare, .exe, .gz and .exe.gz keys (gz-only since drop-bare).
    # Both optional suffixes are their own groups -- \.gz? would only make
    # the 'z' optional and strand bare/.exe launcher names (empty version
    # silently skips the manifest version check).
    if ($Name -match '-v([0-9]+(?:\.[0-9]+){2})(?:\.exe)?(?:\.gz)?$') {
        return $Matches[1]
    }
    return ''
}

# Three-component semver compare: 1 if $A > $B, -1 if $A < $B, 0 if equal.
function Compare-SemVer([string]$A, [string]$B) {
    $Ap = $A.Split('.')
    $Bp = $B.Split('.')
    for ($i = 0; $i -lt 3; $i++) {
        $Ai = [int]$Ap[$i]
        $Bi = [int]$Bp[$i]
        if ($Ai -gt $Bi) { return 1 }
        if ($Ai -lt $Bi) { return -1 }
    }
    return 0
}

function Build-CanonicalJson($Obj) {
    if ($null -eq $Obj) {
        return 'null'
    }
    if ($Obj -is [string]) {
        $Escaped = $Obj -replace '\\', '\\' -replace '"', '\"'
        return "`"$Escaped`""
    }
    if ($Obj -is [bool]) {
        if ($Obj) { return 'true' } else { return 'false' }
    }
    if ($Obj -is [int] -or $Obj -is [long] -or $Obj -is [double] -or $Obj -is [decimal]) {
        return $Obj.ToString([System.Globalization.CultureInfo]::InvariantCulture)
    }
    if ($Obj -is [PSCustomObject]) {
        $Props = $Obj.PSObject.Properties | Sort-Object Name
        $Pairs = @()
        foreach ($P in $Props) {
            $K = $P.Name -replace '\\', '\\' -replace '"', '\"'
            $Pairs += "`"$K`":" + (Build-CanonicalJson $P.Value)
        }
        return '{' + ($Pairs -join ',') + '}'
    }
    if ($Obj -is [System.Collections.IEnumerable]) {
        $Items = @()
        foreach ($Item in $Obj) { $Items += Build-CanonicalJson $Item }
        return '[' + ($Items -join ',') + ']'
    }
    return "`"$Obj`""
}

# Pure-PowerShell Ed25519 verifier (RFC 8032 reference implementation).
# Avoids dependency on openssl >= 3.0 (-rawin flag) which is absent on many
# Windows installs (Git-for-Windows ships LibreSSL or older OpenSSL).
# All helper functions are top-level with $script: scope for PowerShell 5.x.
Add-Type -AssemblyName System.Numerics -ErrorAction SilentlyContinue

$script:ED_P = [System.Numerics.BigInteger]::Pow(2, 255) - 19
$script:ED_Q = [System.Numerics.BigInteger]::Pow(2, 252) + [System.Numerics.BigInteger]::Parse('27742317777372353535851937790883648493')

function ED-ModP([System.Numerics.BigInteger]$x) {
    $r = [System.Numerics.BigInteger]::Remainder($x, $script:ED_P)
    if ($r -lt 0) { $r = $r + $script:ED_P }
    return $r
}

function ED-ModPInv([System.Numerics.BigInteger]$x) {
    return [System.Numerics.BigInteger]::ModPow($x, $script:ED_P - 2, $script:ED_P)
}

$script:ED_D = ED-ModP (-[System.Numerics.BigInteger]121665 * (ED-ModPInv 121666))

function ED-RecoverX([System.Numerics.BigInteger]$y, [int]$sign) {
    if ($y -ge $script:ED_P) { return $null }
    $x2 = ED-ModP ((ED-ModP ($y * $y - 1)) * (ED-ModPInv (ED-ModP ($script:ED_D * $y * $y + 1))))
    if ($x2 -eq 0) { if ($sign -eq 0) { return [System.Numerics.BigInteger]::Zero } else { return $null } }
    $x = [System.Numerics.BigInteger]::ModPow($x2, ($script:ED_P + 3) / 8, $script:ED_P)
    if ((ED-ModP ($x * $x - $x2)) -ne 0) {
        $x = ED-ModP ($x * [System.Numerics.BigInteger]::ModPow(2, ($script:ED_P - 1) / 4, $script:ED_P))
    }
    if ((ED-ModP ($x * $x - $x2)) -ne 0) { return $null }
    if (($x % 2) -ne $sign) { $x = $script:ED_P - $x }
    return $x
}

$script:ED_GY = ED-ModP (4 * (ED-ModPInv 5))
$script:ED_GX = ED-RecoverX $script:ED_GY 0
$script:ED_G = [System.Numerics.BigInteger[]]@($script:ED_GX, $script:ED_GY, [System.Numerics.BigInteger]::One, (ED-ModP ($script:ED_GX * $script:ED_GY)))

function ED-PointAdd([System.Numerics.BigInteger[]]$a, [System.Numerics.BigInteger[]]$b) {
    $A_ = ED-ModP (($a[1] - $a[0]) * ($b[1] - $b[0]))
    $B_ = ED-ModP (($a[1] + $a[0]) * ($b[1] + $b[0]))
    $C_ = ED-ModP (2 * $a[3] * $b[3] * $script:ED_D)
    $Dt = ED-ModP (2 * $a[2] * $b[2])
    $E = $B_ - $A_; $F = $Dt - $C_; $Gt_ = $Dt + $C_; $Ht = $B_ + $A_
    return ,[System.Numerics.BigInteger[]]@((ED-ModP ($E * $F)), (ED-ModP ($Gt_ * $Ht)), (ED-ModP ($F * $Gt_)), (ED-ModP ($E * $Ht)))
}

function ED-PointMul([System.Numerics.BigInteger]$s, [System.Numerics.BigInteger[]]$p) {
    $q = [System.Numerics.BigInteger[]]@([System.Numerics.BigInteger]::Zero, [System.Numerics.BigInteger]::One, [System.Numerics.BigInteger]::One, [System.Numerics.BigInteger]::Zero)
    while ($s -gt 0) {
        if (($s % 2) -eq 1) { $q = ED-PointAdd $q $p }
        $p = ED-PointAdd $p $p
        $s = $s / 2
    }
    return ,$q
}

function ED-PointEqual([System.Numerics.BigInteger[]]$a, [System.Numerics.BigInteger[]]$b) {
    if ((ED-ModP ($a[0] * $b[2] - $b[0] * $a[2])) -ne 0) { return $false }
    if ((ED-ModP ($a[1] * $b[2] - $b[1] * $a[2])) -ne 0) { return $false }
    return $true
}

function ED-PointDecompress([byte[]]$s) {
    if ($s.Length -ne 32) { return $null }
    $le = [byte[]]::new(33)
    [Array]::Copy($s, 0, $le, 0, 32)
    $le[32] = 0
    $y = [System.Numerics.BigInteger]::new($le)
    $sign = [int]($y -shr 255)
    $y = $y -band (([System.Numerics.BigInteger]::One -shl 255) - 1)
    $x = ED-RecoverX $y $sign
    if ($null -eq $x) { return $null }
    return ,[System.Numerics.BigInteger[]]@($x, $y, [System.Numerics.BigInteger]::One, (ED-ModP ($x * $y)))
}

function ED-BytesToBigIntLE([byte[]]$b) {
    $padded = [byte[]]::new($b.Length + 1)
    [Array]::Copy($b, 0, $padded, 0, $b.Length)
    $padded[$b.Length] = 0
    return [System.Numerics.BigInteger]::new($padded)
}

function Ed25519-Verify([byte[]]$PubkeyBytes, [byte[]]$Message, [byte[]]$Signature) {
    $a = ED-PointDecompress $PubkeyBytes
    if ($null -eq $a) { return $false }
    $rs = [byte[]]::new(32)
    [Array]::Copy($Signature, 0, $rs, 0, 32)
    $r = ED-PointDecompress $rs
    if ($null -eq $r) { return $false }
    $sBytes = [byte[]]::new(32)
    [Array]::Copy($Signature, 32, $sBytes, 0, 32)
    $s = ED-BytesToBigIntLE $sBytes
    if ($s -ge $script:ED_Q) { return $false }
    $sha = [System.Security.Cryptography.SHA512]::Create()
    $hInput = $rs + $PubkeyBytes + $Message
    $hDigest = $sha.ComputeHash($hInput)
    $sha.Dispose()
    $h = [System.Numerics.BigInteger]::Remainder((ED-BytesToBigIntLE $hDigest), $script:ED_Q)
    if ($h -lt 0) { $h = $h + $script:ED_Q }
    $sG = ED-PointMul $s $script:ED_G
    $hA = ED-PointMul $h $a
    $rPlusHA = ED-PointAdd $r $hA
    return (ED-PointEqual $sG $rPlusHA)
}

function Verify-InlineSignature([string]$JsonText, [string]$Label) {
    $Obj = $JsonText | ConvertFrom-Json
    $SigB64 = $Obj.signature
    if ([string]::IsNullOrWhiteSpace($SigB64)) {
        Die "missing signature field in $Label"
    }
    $SigBytes = [Convert]::FromBase64String($SigB64)
    if ($SigBytes.Length -ne 64) {
        Die "signature must be 64 bytes in $Label, got $($SigBytes.Length)"
    }

    $Pubkey = [Convert]::FromBase64String($ReleasePubkeyB64)
    if ($Pubkey.Length -ne 32) {
        Die "release pubkey must be 32 bytes, got $($Pubkey.Length)"
    }

    $Without = $JsonText | ConvertFrom-Json
    $Without.PSObject.Properties.Remove('signature')
    $Canonical = Build-CanonicalJson $Without
    $CanonicalBytes = [Text.Encoding]::UTF8.GetBytes($Canonical)

    $Valid = Ed25519-Verify $Pubkey $CanonicalBytes $SigBytes
    if (-not $Valid) {
        Die "signature verification failed: $Label"
    }

    return $Obj
}

function Verify-ReleaseManifest([string]$ManifestPath, [string]$ExpectedVersion) {
    $Base = [IO.Path]::GetFileName($ManifestPath)
    $RawJson = Get-Content -Raw -Path $ManifestPath -Encoding UTF8

    $Manifest = Verify-InlineSignature $RawJson "manifest-$Base"

    $Version = [string]$Manifest.version
    if ([string]::IsNullOrWhiteSpace($Version)) {
        Die "manifest version missing in $Base"
    }
    if ($ExpectedVersion -and $Version -ne $ExpectedVersion) {
        Die "manifest version $Version does not match artifact $ExpectedVersion in $Base"
    }

    $Sha256Val = [string]$Manifest.sha256
    if (-not ($Sha256Val -match '^[0-9a-fA-F]{64}$')) {
        Die "manifest sha256 must be 64 hex chars in $Base"
    }
    $Sha256Val = $Sha256Val.ToLowerInvariant()

    $NextPubkeyB64 = [string]$Manifest.next_pubkey
    $NextPubkeyHash = [string]$Manifest.next_pubkey_hash
    if ([string]::IsNullOrWhiteSpace($NextPubkeyB64)) {
        Die "manifest next_pubkey missing in $Base"
    }
    $NextPubkey = [Convert]::FromBase64String($NextPubkeyB64)
    if ($NextPubkey.Length -ne 32) {
        Die "manifest next_pubkey must be 32 bytes in $Base"
    }
    $Hasher = [System.Security.Cryptography.SHA256]::Create()
    $ExpectedNextHash = [BitConverter]::ToString($Hasher.ComputeHash($NextPubkey)).Replace('-', '').ToLowerInvariant()
    $Hasher.Dispose()
    if ($NextPubkeyHash -ne $ExpectedNextHash) {
        Die "manifest next_pubkey_hash mismatch in $Base"
    }

    return $Sha256Val
}

function Verify-FileSha256([string]$Path, [string]$ExpectedSha256, [string]$Label) {
    $Actual = (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLowerInvariant()
    $Expected = $ExpectedSha256.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        Die "sha256 mismatch for ${Label}: signed manifest expected $Expected, got $Actual"
    }
}

$InstallDir = Join-Path $HOME '.omt'
$OmtcPath = Join-Path $InstallDir 'omtc.exe'
$TmpDir = Join-Path ([IO.Path]::GetTempPath()) ('omt-install-v3-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    if (-not $DirectMode) {
        Assert-SecureOmtsUrl $ServerUrl
    }
    Assert-SecureReleaseHost $ReleaseHost

    Info 'Reading release metadata'
    $MetaRaw = Fetch-Text ($ReleaseHost + '/metainfo.json')
    $Meta = $MetaRaw | ConvertFrom-Json

    # The release pubkey is always baked in (validated at startup), so a
    # metainfo body without a signature is fatal -- fail closed, mirroring the
    # in-binary upgrade path (metainfo_upgrade.rs).
    if ($Meta.signature) {
        Info 'Verifying metainfo signature'
        Verify-InlineSignature $MetaRaw 'metainfo'
    } else {
        Die 'metainfo.json has no signature but release pubkey is configured'
    }

    $Binaries = $Meta.binaries.PSObject.Properties
    # gz-only publication (drop-bare): the omtc runtime is served as a .gz
    # entry, decompressed after verification. The omtc-launcher binary was
    # retired (gitea#29); a leftover is cleaned by omtc's own autostart
    # migration (upgrade/start), NOT here: a scheduled task may still point
    # at the launcher until that migration re-creates it, and deleting the
    # file first would break autostart.
    # Native arch first (Windows on ARM reports ARM64), x64 emulation second
    # (an ARM64 Windows runs the amd64 build through the emulation layer when
    # the native arm64 artifact is absent from the catalog).
    $WindowsPlatform = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'windows/arm64' } else { 'windows/amd64' }
    $OmtcName = ($Binaries | Where-Object {
        $_.Name -like 'omtc-windows-*' -and $_.Name -like '*.gz' -and $_.Value.platform -eq $WindowsPlatform
    } | Select-Object -First 1 -ExpandProperty Name)
    if (-not $OmtcName -and $WindowsPlatform -eq 'windows/arm64') {
        Info 'no native windows/arm64 omtc in the catalog; falling back to windows/amd64 (x64 emulation)'
        $WindowsPlatform = 'windows/amd64'
        $OmtcName = ($Binaries | Where-Object {
            $_.Name -like 'omtc-windows-*' -and $_.Name -like '*.gz' -and $_.Value.platform -eq $WindowsPlatform
        } | Select-Object -First 1 -ExpandProperty Name)
    }
    if (-not $OmtcName) {
        Die "unsupported platform: $WindowsPlatform (release metadata has no matching omtc artifacts)"
    }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

    # Downgrade guard: refuse to install an older omtc over an existing one.
    # Mirrors install-v3.sh (issue #128). A compromised or stale release host
    # can only re-serve previously-signed artifacts; without this guard a
    # Windows device silently rolls back to an old vulnerable build. Set
    # OMT_ALLOW_DOWNGRADE=1 to override.
    $NewVersion = Get-ArtifactVersion $OmtcName
    if ((Test-Path $OmtcPath) -and $NewVersion) {
        $ExistingVersion = ''
        try {
            $VersionLine = (& $OmtcPath --version 2>$null | Select-Object -First 1)
            if ("$VersionLine" -match '([0-9]+\.[0-9]+\.[0-9]+)') {
                $ExistingVersion = $Matches[1]
            }
        } catch { $ExistingVersion = '' }
        if ($ExistingVersion -and $NewVersion -ne $ExistingVersion) {
            $Cmp = Compare-SemVer $NewVersion $ExistingVersion
            if ($Cmp -lt 0 -and $env:OMT_ALLOW_DOWNGRADE -ne '1') {
                Die "refusing downgrade: existing $ExistingVersion -> $NewVersion. Set OMT_ALLOW_DOWNGRADE=1 to override"
            }
        }
    }

    # ASCII-only script (this file must parse under Windows PowerShell 5.1,
    # which decodes BOM-less files as ANSI). The bilingual user-facing notice
    # lives in the omta Add Device dialog, shown before this command runs.
    Info 'NOTE: omtc runs a local daemon that keeps a reverse connection to the server and writes ~/.ssh/authorized_keys -- behavior that antivirus heuristics may flag as trojan-like.'
    Info 'NOTE: if security software quarantines a downloaded file or blocks omtc, whitelist/restore it there and rerun the installer.'

    if ($env:OMT_TEST_SKIP_DOWNLOAD -eq '1') {
        New-Item -ItemType File -Force -Path $OmtcPath | Out-Null
        Info "[test] skipped download; stub $OmtcPath"
    } else {
        $TmpOmtc = Join-Path $TmpDir $OmtcName
        $OmtcManifestName = $OmtcName + '.manifest.json'
        $TmpOmtcManifest = Join-Path $TmpDir $OmtcManifestName

        Info "Downloading signed manifest $OmtcManifestName from $ReleaseHost"
        Download-File ($ReleaseHost + '/' + $OmtcManifestName) $TmpOmtcManifest
        $OmtcSha256 = Verify-ReleaseManifest $TmpOmtcManifest (Get-ArtifactVersion $OmtcName)

        Info "Downloading $OmtcName from $ReleaseHost"
        Download-File ($ReleaseHost + '/' + $OmtcName) $TmpOmtc
        Verify-FileSha256 $TmpOmtc $OmtcSha256 $OmtcName

        # gz-only publication: the signed sha256 above covers the compressed
        # bytes; decompress only after verification (Gzip CRC adds a second
        # integrity layer over the plain bytes).
        $TmpOmtcRaw = if ($OmtcName -like '*.gz') { $TmpOmtc + '.raw' } else { $TmpOmtc }
        if ($TmpOmtcRaw -ne $TmpOmtc) {
            Add-Type -AssemblyName 'System.IO.Compression'
            $GzIn = [IO.File]::OpenRead($TmpOmtc)
            $GzOut = [IO.File]::Create($TmpOmtcRaw)
            $Gzip = New-Object System.IO.Compression.GzipStream($GzIn, [IO.Compression.CompressionMode]::Decompress)
            try {
                $Gzip.CopyTo($GzOut)
            } finally {
                $Gzip.Dispose()
                $GzIn.Dispose()
                $GzOut.Dispose()
            }
        }

        Move-Item -Force $TmpOmtcRaw $OmtcPath
    }

    if ($DirectMode) {
        Info 'Direct mode enabled (OMT_DIRECT=1): skipping account registration.'
        $ConfFile = Join-Path $InstallDir 'client.conf'
        $DirectStun = ''
        if (-not [string]::IsNullOrWhiteSpace($env:OMTC_STUN_DOMAIN)) {
            $DirectStun = $env:OMTC_STUN_DOMAIN.Trim()
            if ($DirectStun -match '[\x00-\x1F\x7F]') {
                Die 'OMTC_STUN_DOMAIN must not contain control characters'
            }
        }
        $DirectListenVal = ''
        if (-not [string]::IsNullOrWhiteSpace($env:OMT_DIRECT_LISTEN)) {
            $DirectListenVal = $env:OMT_DIRECT_LISTEN.Trim()
            if ($DirectListenVal -match '[\x00-\x1F\x7F]') {
                Die 'OMT_DIRECT_LISTEN must not contain control characters'
            }
        }
        $DirectDerpJson = ''
        $DirectTsMode = if ($env:OMT_TAILSCALE_MODE) { $env:OMT_TAILSCALE_MODE.Trim().ToLowerInvariant() } else { '' }
        if (-not [string]::IsNullOrWhiteSpace($env:OMT_DERP_URL)) {
            $RawDerp = $env:OMT_DERP_URL.Trim()
            if ($RawDerp -match '[\x00-\x1F\x7F"\\]') {
                Die 'OMT_DERP_URL contains invalid characters'
            }
            $DerpEntries = @()
            foreach ($Part in ($RawDerp -split ',')) {
                $U = $Part.Trim()
                if (-not $U) { continue }
                if ($U -notmatch '^(?i)(https?|txt)://') {
                    Die "OMT_DERP_URL entry must start with https://, http://, or txt:// (got: $U)"
                }
                $DerpEntries += "{`"url`":`"$U`",`"ip_derp`":false}"
            }
            if ($DerpEntries.Count -gt 0) {
                $DirectDerpJson = '[' + ($DerpEntries -join ',') + ']'
            }
        } elseif ($DirectTsMode -eq 'official') {
            $DirectDerpJson = 'off'
        }
        if (-not (Test-Path $ConfFile)) {
            $Lines = @(
                'run_mode=direct'
                "release_host=$ReleaseHost"
                "release_pubkey_b64=$ReleasePubkeyB64"
            )
            if ($DirectListenVal) { $Lines += "direct_listen=$DirectListenVal" }
            if ($DirectStun) { $Lines += "stun_domain=$DirectStun" }
            if ($DirectDerpJson) { $Lines += "tailscale_derp_servers=$DirectDerpJson" }
            $Lines | Set-Content -Path $ConfFile -Encoding ASCII
            Info "Saved direct mode and release trust config to $ConfFile"
        } else {
            if ((Select-String -Path $ConfFile -Pattern '^\s*(device_token|server_url_cache)\s*=\s*\S' -Quiet) -or (Select-String -Path $ConfFile -Pattern '^\s*run_mode\s*=\s*(omts|network)\s*$' -Quiet)) {
                Die "existing omts/network registration found in $ConfFile; run '& `"$OmtcPath`" mode direct' to cleanly export/deregister and switch to direct mode"
            }
            if (-not (Select-String -Path $ConfFile -Pattern '^run_mode=' -Quiet)) {
                Add-Content -Path $ConfFile -Value 'run_mode=direct' -Encoding ASCII
            }
            if (-not (Select-String -Path $ConfFile -Pattern '^release_host=' -Quiet)) {
                Add-Content -Path $ConfFile -Value "release_host=$ReleaseHost" -Encoding ASCII
            }
            if (-not (Select-String -Path $ConfFile -Pattern '^release_pubkey_b64=' -Quiet)) {
                Add-Content -Path $ConfFile -Value "release_pubkey_b64=$ReleasePubkeyB64" -Encoding ASCII
            }
            if ($DirectListenVal -and -not (Select-String -Path $ConfFile -Pattern '^direct_listen=' -Quiet)) {
                Add-Content -Path $ConfFile -Value "direct_listen=$DirectListenVal" -Encoding ASCII
            }
            if ($DirectStun -and -not (Select-String -Path $ConfFile -Pattern '^stun_domain=' -Quiet)) {
                Add-Content -Path $ConfFile -Value "stun_domain=$DirectStun" -Encoding ASCII
                Info "Appended stun_domain=$DirectStun to $ConfFile"
            }
            if ($DirectDerpJson -and -not (Select-String -Path $ConfFile -Pattern '^tailscale_derp_servers=' -Quiet)) {
                Add-Content -Path $ConfFile -Value "tailscale_derp_servers=$DirectDerpJson" -Encoding ASCII
                Info "Appended custom tailscale_derp_servers to $ConfFile"
            }
        }
    } else {
    Info 'Exchanging setup-token for reg-token'
    if ($env:OMT_TEST_EXCHANGE_RESPONSE_FILE) {
        $Resp = Get-Content -Raw -Path $env:OMT_TEST_EXCHANGE_RESPONSE_FILE | ConvertFrom-Json
    } else {
        $Resp = Fetch-Json ($ServerUrl + '/api/v1/devices/setup-token/' + $SetupToken)
    }

    $RegToken = $Resp.reg_token
    if ([string]::IsNullOrWhiteSpace($RegToken)) {
        Die 'setup-token exchange returned no reg_token'
    }
    $RegServer = $ServerUrl
    $DeviceName = if ($env:COMPUTERNAME) { $env:COMPUTERNAME } else { (& hostname) }

    if ($env:OMT_TEST_FAIL_REGISTER -eq '1') {
        Die '[test] simulated omtc register failure'
    } elseif ($env:OMT_TEST_SKIP_REGISTER -eq '1') {
        Info '[test] skipped omtc register'
    } else {
        Info "Registering as device '$DeviceName' at $RegServer"
        & $OmtcPath register --name $DeviceName --code ($RegServer + '/' + $RegToken) --release-pubkey $ReleasePubkeyB64 --release-host $ReleaseHost
        if ($LASTEXITCODE -ne 0) {
            Die 'omtc register failed; see its output above for the per-route details. The setup token is single-use -- after fixing the network issue, generate a fresh install command from the Add Device page. Security software may be blocking omtc.exe: check its logs and whitelist it.'
        }
    }

    if ($env:OMT_TEST_SKIP_INIT -eq '1') {
        Info '[test] skipped omtc init'
    } else {
        Info 'Creating the first-install Bootstrap Commit'
        & $OmtcPath init --bootstrap-only
        if ($LASTEXITCODE -ne 0) { Die 'omtc init --bootstrap-only failed' }
    }
    }

    $SshDir = Join-Path $HOME '.ssh'
    $AuthKeys = Join-Path $SshDir 'authorized_keys'
    New-Item -ItemType Directory -Force -Path $SshDir | Out-Null
    if (-not (Test-Path $AuthKeys)) {
        New-Item -ItemType File -Path $AuthKeys | Out-Null
    }
    $AuthorizedKeyId = Get-AuthorizedPubkeyKeyId $AuthorizedPubkey
    $AlreadyAuthorized = $false
    foreach ($Line in (Get-Content -Path $AuthKeys -ErrorAction SilentlyContinue)) {
        $Trimmed = $Line.Trim()
        if (-not $Trimmed) { continue }
        $Parts = $Trimmed.Split([char[]]@(' '), [StringSplitOptions]::RemoveEmptyEntries)
        if ($Parts.Length -ge 2 -and (($Parts[0] + ' ' + $Parts[1]) -eq $AuthorizedKeyId)) {
            $AlreadyAuthorized = $true
            break
        }
    }
    if (-not $AlreadyAuthorized) {
        Add-Content -Path $AuthKeys -Value $AuthorizedPubkey
        Info "deployed browser pubkey to $AuthKeys"
    } else {
        Info "browser pubkey already present in $AuthKeys"
    }

    $AutostartEnabled = $false
    if ($env:OMT_SKIP_AUTOSTART -eq '1' -or $env:OMT_TEST_SKIP_AUTOSTART -eq '1') {
        Info 'autostart skipped'
    } else {
        & $OmtcPath autostart enable
        if ($LASTEXITCODE -eq 0) {
            $AutostartEnabled = $true
            Info 'autostart enabled'
        } else {
            Info 'autostart enable failed; run omtc autostart enable manually to retry'
        }
    }

    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($UserPath -split ';') -notcontains $InstallDir) {
        $NewPath = (($UserPath, $InstallDir) | Where-Object { $_ }) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
        Info "PATH updated for future shells: $InstallDir"
    }

    if ($DirectMode -and $AutostartEnabled) {
        for ($Attempt = 1; $Attempt -le 5; $Attempt++) {
            $DirectInfo = & $OmtcPath tofu
            if ($LASTEXITCODE -eq 0 -and $DirectInfo -contains '  addresses:') {
                $DirectInfo
                return
            }
            if ($Attempt -lt 5) { Start-Sleep -Seconds 1 }
        }
        Info "No direct address yet. Check '$OmtcPath status' and run '$OmtcPath tofu' once listening."
    } elseif ($DirectMode) {
        $DirectCmd = "& `"$OmtcPath`" start --direct"
        if (-not [string]::IsNullOrWhiteSpace($env:OMT_DIRECT_LISTEN)) {
            $DirectCmd = "$DirectCmd --listen $($env:OMT_DIRECT_LISTEN.Trim())"
        }
        Info 'Done (direct mode). Start omtc with:'
        Info "  $DirectCmd"
        Info 'Run omtc tofu in another terminal for connection details.'
    } else {
        Info 'Done. Device registered. If autostart enabled successfully, omtc will come online within about 60s.'
    }
} finally {
    Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue
}
