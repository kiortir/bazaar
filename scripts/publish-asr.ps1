#Requires -Version 7.0
# Выпуск каталога распознавания из локальных пакетов target/asr — два шага.
# 1. Без -Publish: составляет index.json без подписи в target/asr/catalog-release.
# 2. С -Publish: загружает в выпуски GitHub уже подписанный index.json и файлы,
#    которые он перечисляет, — движки и веса раньше каталога. Состав не пересчитывается:
#    публикуется ровно то, что проверено по подписи.
# Номер каталога только растёт: номер не больше выпущенного останавливает публикацию,
# чтобы у клиента не было отката каталога.
param(
    [Parameter(Mandatory)][ValidateRange(1, 2147483647)][int]$Version,
    [ValidateSet('cpu', 'cuda', 'vulkan')][string[]]$Backend = @('cpu', 'cuda', 'vulkan'),
    [ValidateSet('base', 'small', 'large-v3-turbo')][string[]]$Model = @('base', 'small', 'large-v3-turbo'),
    # Срок действия каталога в днях от момента составления.
    [ValidateRange(1, 3650)][int]$ExpiresDays = 365,
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$MinClient = '0.2.0',
    [switch]$Publish
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot
$cache = Join-Path $root 'target/asr'
$output = Join-Path $cache 'catalog-release'
$names = @('index.json', 'index.json.minisig')
. "$PSScriptRoot/asr-catalog.lib.ps1"

if (!$Publish) {
    # --- Составление --------------------------------------------------------
    $pins = Import-PowerShellDataFile "$PSScriptRoot/asr-sources.psd1"
    $source = Join-Path $cache "whisper.cpp-$($pins.Revision)"
    Confirm-RegularPath $cache $true
    if ((Get-AssetHash "$cache/whisper-src.zip") -ne $pins.SourceHash) { throw 'Неверный архив исходников' }

    # Один и тот же процесс должен лежать во всех вариантах.
    $process = Get-AssetHash "$cache/$($Backend[0])/kiotalk-asr.exe"
    foreach ($kind in $Backend) {
        if ((Get-AssetHash "$cache/$kind/kiotalk-asr.exe") -ne $process) { throw "kiotalk-asr.exe различается между вариантами $Backend" }
    }
    $common = @('Windows x64', "bundled VC Redist $($pins.RuntimeVersion)")
    $packages = foreach ($kind in $Backend) {
        $files = Get-EngineFiles $kind $pins $cache "$cache/$kind/kiotalk-asr.exe" $source
        $license = 'kiotalk (MIT OR Apache-2.0), whisper.cpp + ggml (MIT)'
        $requirements = $common + @('device self-test required')
        if ($kind -eq 'cuda') {
            $requirements += 'NVIDIA driver for CUDA 12.4'
            $license += ', NVIDIA CUDA 12.4 runtime (NVIDIA CUDA Toolkit EULA)'
        }
        if ($kind -eq 'vulkan') { $requirements += 'Vulkan driver' }
        New-PackageEntry "whisper-$kind" $kind "$cache/$kind" $files "$($pins.Build)-c$Version-$kind" $license $requirements
    }
    $weights = foreach ($name in $Model) {
        New-PackageEntry "ggml-$name" 'weights' "$cache/models" @{ "ggml-$name.bin" = $pins.Models[$name] } `
            "w$($pins.Weights.Substring(0, 7))" 'Whisper weights (MIT)' @("whisper.cpp $($pins.Build)")
    }
    $index = [ordered]@{
        catalog_version = $Version
        expires_at = [DateTimeOffset]::UtcNow.AddDays($ExpiresDays).ToUnixTimeMilliseconds()
        min_client = $MinClient; protocol = 1
        packages = @($packages) + @($weights)
    }
    Reset-CatalogDir $output $names
    $index | ConvertTo-Json -Depth 8 -Compress | Set-Content -LiteralPath "$output/index.json" -Encoding utf8NoBOM -NoNewline
    Write-Host "Составлен каталог версии ${Version}: $output"
    exit 0
}

# --- Публикация -------------------------------------------------------------
$catalog = 'asr-catalog'
$signed = Get-Content -LiteralPath "$output/index.json.minisig" -Raw
# Строка подписи в base64 начинается с алгоритма Ed (байты «RU»), за ним — ключ и подпись.
if ($signed -notmatch '(?m)^RU[A-Za-z0-9+/=]{64,}\r?$') { throw 'index.json.minisig не похож на подпись' }
$index = Get-Content -LiteralPath "$output/index.json" -Raw | ConvertFrom-Json
if ($index.catalog_version -ne $Version) { throw "Составлен каталог версии $($index.catalog_version), а публикуется $Version" }
$current = Join-Path $cache 'published-index.json'
gh release download $catalog --pattern index.json --output $current 2>$null | Out-Null
if ($LASTEXITCODE -eq 0) {
    if ((Get-Content -LiteralPath $current -Raw | ConvertFrom-Json).catalog_version -ge $Version) {
        throw "Выпущен каталог версии не ниже $Version; номер $Version нельзя использовать или повторить"
    }
}
elseif ($null -ne (gh release view $catalog 2>$null)) { throw 'Не удалось прочитать выпущенный каталог' }

$releases = @(
    foreach ($package in $index.packages) {
        @{
            tag = "asr-$($package.version)"
            title = "kiotalk recognition $($package.version)"
            dir = if ($package.backend -eq 'weights') { "$cache/models" } else { "$cache/$($package.backend)" }
            files = @($package.files | ForEach-Object { $_.name })
        }
    }
    @{ tag = $catalog; title = 'kiotalk recognition catalog'; dir = $output; files = $names }
)
foreach ($release in $releases) {
    $assets = @($release.files | ForEach-Object { Join-Path $release.dir $_ })
    foreach ($asset in $assets) { Confirm-RegularPath $asset }
    if ($null -eq (gh release view $release.tag 2>$null)) {
        gh release create $release.tag --title $release.title --notes "Распознавание kiotalk: $($release.tag.Substring(4))"
        if ($LASTEXITCODE) { throw "Не создан выпуск $($release.tag)" }
    }
    gh release upload $release.tag @assets --clobber
    if ($LASTEXITCODE) { throw "Не загружены файлы в выпуск $($release.tag)" }
}
Write-Host "Опубликован каталог версии ${Version}"
