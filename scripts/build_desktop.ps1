[CmdletBinding()]
param(
    [string]$OutputName = "EventAutoPin.exe",
    [switch]$SkipChecks
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

function Get-ProjectRoot {
    return (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
}

function Normalize-ProcessPath {
    param(
        [string]$Path
    )

    if ([string]::IsNullOrWhiteSpace($Path)) {
        return $null
    }
    try {
        return [System.IO.Path]::GetFullPath($Path)
    }
    catch {
        return $null
    }
}

function Assert-DesktopExeNotRunning {
    param(
        [Parameter(Mandatory = $true)]
        [string[]]$TargetPaths
    )

    $normalizedTargets = @($TargetPaths | ForEach-Object {
        $normalized = Normalize-ProcessPath -Path $_
        if ($null -ne $normalized) { $normalized }
    })
    $targetProcessNames = @(
        @($normalizedTargets | ForEach-Object {
            [System.IO.Path]::GetFileNameWithoutExtension($_)
        }) + @('EventAutoPin', 'Event AutoPin', 'event-autopin-desktop')
    ) | Select-Object -Unique
    $running = @(Get-Process -ErrorAction SilentlyContinue | Where-Object {
        $processNameMatches = $_.ProcessName -in $targetProcessNames
        $processPath = $null
        try {
            $processPath = $_.MainModule.FileName
        }
        catch {
            # 同名プロセスの実体を確認できない場合は安全側で拒否する。
        }
        $normalizedProcessPath = Normalize-ProcessPath -Path $processPath
        if ($null -eq $normalizedProcessPath) {
            return $processNameMatches
        }
        return $normalizedTargets -contains $normalizedProcessPath
    })
    if ($running.Count -gt 0) {
        $pids = ($running | ForEach-Object { $_.Id }) -join ', '
        throw "EventAutoPin.exe が起動中です (PID: $pids)。終了してから再ビルドしてください。"
    }
}

function Get-WorkspaceVersion {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectRoot
    )

    $cargoToml = Join-Path $ProjectRoot "Cargo.toml"
    $text = Get-Content -Raw -Encoding UTF8 -LiteralPath $cargoToml
    if ($text -notmatch '(?ms)^\[workspace\.package\]\s.*?^version\s*=\s*"([^"]+)"') {
        throw "Cargo.toml の [workspace.package] version を読み取れません: $cargoToml"
    }
    return $Matches[1].Trim()
}

function Resolve-CargoTargetDir {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ProjectRoot
    )

    if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        return $env:CARGO_TARGET_DIR
    }
    return Join-Path $ProjectRoot "target"
}

function Find-BuiltDesktopExe {
    param(
        [Parameter(Mandatory = $true)]
        [string]$ReleaseDir
    )

    if (-not (Test-Path -LiteralPath $ReleaseDir -PathType Container)) {
        return $null
    }

    $preferredNames = @(
        "event-autopin-desktop.exe",
        "EventAutoPin.exe",
        "Event AutoPin.exe"
    )
    foreach ($name in $preferredNames) {
        $candidate = Join-Path $ReleaseDir $name
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return Get-Item -LiteralPath $candidate
        }
    }
    return $null
}

function Install-BuiltDesktopExe {
    param(
        [Parameter(Mandatory = $true)]
        [System.IO.FileInfo]$Source,
        [Parameter(Mandatory = $true)]
        [string]$Destination
    )

    $destinationDir = Split-Path -Parent $Destination
    if (-not (Test-Path -LiteralPath $destinationDir -PathType Container)) {
        throw "配置先ディレクトリが見つかりません: $destinationDir"
    }
    if ($Source.Length -le 0) {
        throw "GPUI build成果物が空です: $($Source.FullName)"
    }

    $destinationLeaf = Split-Path -Leaf $Destination
    $temporary = Join-Path $destinationDir (".$destinationLeaf.$PID.tmp")
    try {
        Copy-Item -LiteralPath $Source.FullName -Destination $temporary -Force
        $copied = Get-Item -LiteralPath $temporary
        if ($copied.Length -ne $Source.Length -or $copied.Length -le 0) {
            throw "exeコピー後のサイズ検証に失敗しました"
        }
        Move-Item -LiteralPath $temporary -Destination $Destination -Force
    }
    finally {
        if (Test-Path -LiteralPath $temporary) {
            Remove-Item -LiteralPath $temporary -Force -ErrorAction SilentlyContinue
        }
    }

    $installed = Get-Item -LiteralPath $Destination -ErrorAction Stop
    if ($installed.Length -le 0) {
        throw "配置されたexeが空です: $Destination"
    }
    return $installed
}

function Get-ExeSha256 {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    $stream = [System.IO.File]::OpenRead($Path)
    $sha256 = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha256.ComputeHash($stream)
        $hash = ([System.BitConverter]::ToString($bytes)).Replace('-', '').ToLowerInvariant()
    }
    finally {
        $sha256.Dispose()
        $stream.Dispose()
    }

    if ($hash -notmatch '^[0-9a-f]{64}$') {
        throw "SHA256取得結果が不正です: $Path"
    }
    return $hash
}

$projectRoot = Get-ProjectRoot
$destination = Join-Path $projectRoot $OutputName
$targetDir = Resolve-CargoTargetDir -ProjectRoot $projectRoot
$releaseDir = Join-Path $targetDir "release"
$desktopVersion = Get-WorkspaceVersion -ProjectRoot $projectRoot

$buildTargets = @(
    $destination,
    (Join-Path $releaseDir "event-autopin-desktop.exe"),
    (Join-Path $releaseDir "EventAutoPin.exe")
)
Assert-DesktopExeNotRunning -TargetPaths $buildTargets

Push-Location $projectRoot
try {
    if (-not $SkipChecks) {
        Write-Host "=== cargo fmt --all -- --check ==="
        cargo fmt --all -- --check
        if ($LASTEXITCODE -ne 0) { throw "cargo fmt に失敗しました (exit=$LASTEXITCODE)" }

        Write-Host "=== cargo clippy --workspace --all-targets --locked ==="
        cargo clippy --workspace --all-targets --locked -- -D warnings
        if ($LASTEXITCODE -ne 0) { throw "cargo clippy に失敗しました (exit=$LASTEXITCODE)" }

        Write-Host "=== cargo test --workspace --locked ==="
        cargo test --workspace --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo test に失敗しました (exit=$LASTEXITCODE)" }
    }

    Write-Host "=== GPUI Desktop release build (cargo build --release --locked -p eap-desktop) ==="
    cargo build --release --locked -p eap-desktop --bin event-autopin-desktop
    if ($LASTEXITCODE -ne 0) { throw "GPUI desktop release build に失敗しました (exit=$LASTEXITCODE)" }
}
finally {
    Pop-Location
}

$source = Find-BuiltDesktopExe -ReleaseDir $releaseDir
if ($null -eq $source) {
    throw "GPUI build成果物が見つかりません: $releaseDir\event-autopin-desktop.exe"
}

if ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT) {
    $info = $source.VersionInfo
    if ($info.ProductVersion -ne $desktopVersion -or $info.FileVersion -ne $desktopVersion) {
        throw "配置前のEXEバージョン検証に失敗しました: Cargo=$desktopVersion Product=$($info.ProductVersion) File=$($info.FileVersion)"
    }
}
$sourceSize = $source.Length
$sourceSha256 = Get-ExeSha256 -Path $source.FullName
Write-Host ("=== 配置: {0} -> {1} ===" -f $source.FullName, $destination)
Write-Host ("ビルド成果物: path={0}, size={1:N0} bytes, sha256={2}" -f $source.FullName, $sourceSize, $sourceSha256)
$installed = Install-BuiltDesktopExe -Source $source -Destination $destination
$installedSha256 = Get-ExeSha256 -Path $installed.FullName
if ($sourceSha256 -ne $installedSha256) {
    throw "exe配置後のSHA256検証に失敗しました: source=$sourceSha256 destination=$installedSha256"
}

Write-Host ("VERSION={0}" -f $desktopVersion)
Write-Host ("SOURCE_EXE={0}" -f $source.FullName)
Write-Host ("SOURCE_SIZE_BYTES={0}" -f $sourceSize)
Write-Host ("SOURCE_SHA256={0}" -f $sourceSha256)
Write-Host ("INSTALL_EXE={0}" -f $installed.FullName)
Write-Host ("INSTALL_SIZE_BYTES={0}" -f $installed.Length)
Write-Host ("INSTALL_SHA256={0}" -f $installedSha256)
Write-Host "SHA256_MATCH=True"
