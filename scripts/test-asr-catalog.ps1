#Requires -Version 7.0
# Проверяет локальные пакеты. Ничего не загружает, не запускает DLL и не публикует.
param(
    [ValidateSet('cpu', 'cuda', 'vulkan')][string[]]$Backend = @('cpu'),
    [ValidateSet('base', 'small', 'large-v3-turbo')][string[]]$Model = @('base'),
    [ValidateRange(1, 2147483647)][int]$Version = 1,
    [long]$ExpiresAt = [DateTimeOffset]::UtcNow.AddDays(7).ToUnixTimeMilliseconds()
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot
$cache = Join-Path $root 'target/asr'
$output = Join-Path $cache 'catalog-test'
$pins = Import-PowerShellDataFile "$PSScriptRoot/asr-sources.psd1"
. "$PSScriptRoot/asr-catalog.lib.ps1"

Confirm-RegularPath $cache $true
$source = Join-Path $cache "whisper.cpp-$($pins.Revision)"
if ((Get-AssetHash "$cache/whisper-src.zip") -ne $pins.SourceHash) { throw 'Неверный архив исходников' }
$packages = foreach ($kind in $Backend) {
    $files = Get-EngineFiles $kind $pins $cache "$root/target/debug/kiotalk-asr.exe" $source
    $license = 'kiotalk (MIT OR Apache-2.0), whisper.cpp + ggml (MIT), Microsoft VC Redist (test only)'
    $requirements = @('Windows x64', "bundled VC Redist $($pins.RuntimeVersion)")
    if ($kind -eq 'vulkan') { $requirements += 'Vulkan driver, device self-test required' }
    if ($kind -eq 'cuda') {
        $requirements += 'NVIDIA driver for CUDA 12.4, device self-test required'
        $license += ', NVIDIA CUDA (redistribution review pending)'
    }
    New-PackageEntry "whisper-$kind" $kind "$cache/$kind" $files "test-$($pins.Build)-$kind-$Version" $license $requirements
}
$weights = foreach ($name in $Model) {
    New-PackageEntry "ggml-$name" 'weights' "$cache/models" @{ "ggml-$name.bin" = $pins.Models[$name] } `
        "test-$($pins.Weights)" 'Whisper weights (test only)' @('whisper.cpp b5907')
}
$index = [ordered]@{
    catalog_version = $Version; expires_at = $ExpiresAt; min_client = '0.1.2'; protocol = 1
    packages = @($packages) + @($weights)
}
Reset-CatalogDir $output @('index.json', 'test.pub', 'index.test.minisig')
$index | ConvertTo-Json -Depth 8 -Compress | Set-Content -LiteralPath "$output/index.json" -Encoding utf8NoBOM -NoNewline
Push-Location $root
try {
    & cargo test --locked --offline --config profile.test.package.sha2.opt-level=3 -p kiotalk-client --lib staged_packages_match_the_signed_index -- --ignored
    if ($LASTEXITCODE -or !(Test-Path -LiteralPath "$output/index.test.minisig")) { throw 'Проверка каталога не прошла' }
} finally { Pop-Location }
Write-Host "Проверен тестовый каталог $output"
