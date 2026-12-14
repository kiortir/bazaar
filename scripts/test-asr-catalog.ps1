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

function Confirm-RegularPath([string]$Path, [bool]$Directory = $false) {
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.PSIsContainer -ne $Directory -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Неподходящий тип файла или ссылка $Path"
    }
}

function Get-AssetHash([string]$Path) {
    Confirm-RegularPath $Path
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-VendorHashes($Archive) {
    $path = Join-Path $cache $Archive.Name
    Confirm-RegularPath $path
    $files = @{}
    $stream = [IO.File]::OpenRead($path)
    try {
        if ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ne $Archive.Hash) {
            throw "Неверная контрольная сумма $path"
        }
        $stream.Position = 0
        $zip = [IO.Compression.ZipArchive]::new($stream, [IO.Compression.ZipArchiveMode]::Read)
        try {
            foreach ($entry in $zip.Entries) {
                if ($entry.FullName -notmatch '^Release/(ggml[^/]*|whisper|cublas[^/]*|cudart[^/]*|nvrtc[^/]*)\.dll$') { continue }
                $source = $entry.Open()
                try { $files.Add($entry.Name, (Get-FileHash -InputStream $source -Algorithm SHA256).Hash) }
                finally { $source.Dispose() }
            }
        } finally { $zip.Dispose() }
    } finally { $stream.Dispose() }
    return $files
}

function New-PackageEntry([string]$Id, [string]$Kind, [string]$Directory, [hashtable]$Expected,
                          [string]$Tag, [string]$License, [string[]]$Requirements) {
    Confirm-RegularPath $Directory $true
    if ($Kind -ne 'weights') {
        $contents = @(Get-ChildItem -LiteralPath $Directory -Force)
        if ($contents.Count -ne $Expected.Count) { throw "Лишний или отсутствующий файл в $Directory" }
    }
    [long]$total = 0
    $files = foreach ($name in ($Expected.Keys | Sort-Object -CaseSensitive)) {
        $path = Join-Path $Directory $name
        $hash = Get-AssetHash $path
        if ($Expected[$name] -and $hash -ne $Expected[$name]) { throw "Файл отличается от источника $path" }
        $size = (Get-Item -LiteralPath $path).Length
        $total += $size
        [ordered]@{
            name = $name
            url = "https://github.com/kiortir/bazaar/releases/download/asr-$Tag/$name"
            bytes = $size
            sha256 = $hash
        }
    }
    Write-Host "$Id · $total байт"
    return [ordered]@{
        id = $Id; version = $Tag; os = 'windows'; arch = 'x86_64'; backend = $Kind
        files = @($files); download_bytes = $total; installed_bytes = $total
        license = $License; requirements = $Requirements
    }
}

Confirm-RegularPath $cache $true
$source = Join-Path $cache "whisper.cpp-$($pins.Revision)"
if ((Get-AssetHash "$cache/whisper-src.zip") -ne $pins.SourceHash) { throw 'Неверный архив исходников' }
$cpu = Get-VendorHashes $pins.Archives.cpu
$packages = foreach ($kind in $Backend) {
    $files = if ($kind -eq 'cuda') { Get-VendorHashes $pins.Archives.cuda } else { $cpu.Clone() }
    $files['kiotalk-asr.exe'] = Get-AssetHash "$root/target/debug/kiotalk-asr.exe"
    # Мост собирается из исходников непосредственно в каталоге выбранного варианта.
    $files['kiotalk-engine.dll'] = $null
    $files['whisper-LICENSE.txt'] = Get-AssetHash "$source/LICENSE"
    foreach ($dll in $pins.Runtime.Keys) { $files.Add($dll, $pins.Runtime[$dll]) }
    $license = 'kiotalk (MIT OR Apache-2.0), whisper.cpp + ggml (MIT), Microsoft VC Redist (test only)'
    $requirements = @('Windows x64', "bundled VC Redist $($pins.RuntimeVersion)")
    if ($kind -eq 'vulkan') {
        $files['ggml-vulkan.dll'] = Get-AssetHash "$cache/vk-build/bin/ggml-vulkan.dll"
        $requirements += 'Vulkan driver, device self-test required'
    }
    if ($kind -eq 'cuda') {
        $requirements += 'NVIDIA driver for CUDA 12.4, device self-test required'
        $license += ', NVIDIA CUDA (redistribution review pending)'
    }
    New-PackageEntry "whisper-$kind" $kind "$cache/$kind" $files "test-$($pins.Build)-$kind-$Version" $license $requirements
}
$weights = foreach ($name in $Model) {
    $files = @{ "ggml-$name.bin" = $pins.Models[$name] }
    New-PackageEntry "ggml-$name" 'weights' "$cache/models" $files "test-$($pins.Weights)" 'Whisper weights (test only)' @('whisper.cpp b5907')
}
$index = [ordered]@{
    catalog_version = $Version; expires_at = $ExpiresAt; min_client = '0.1.2'; protocol = 1
    packages = @($packages) + @($weights)
}
if (!(Test-Path -LiteralPath $output)) { New-Item -ItemType Directory -Path $output | Out-Null }
Confirm-RegularPath $output $true
foreach ($name in 'index.json','test.pub','index.test.minisig') {
    $path = Join-Path $output $name
    if (Test-Path -LiteralPath $path) {
        Confirm-RegularPath $path
        Remove-Item -LiteralPath $path
    }
}
$index | ConvertTo-Json -Depth 8 -Compress | Set-Content -LiteralPath "$output/index.json" -Encoding utf8NoBOM -NoNewline
Push-Location $root
try {
    & cargo test --locked --offline --config profile.test.package.sha2.opt-level=3 -p kiotalk-client --lib staged_packages_match_the_signed_index -- --ignored
    if ($LASTEXITCODE -or !(Test-Path -LiteralPath "$output/index.test.minisig")) { throw 'Проверка каталога не прошла' }
} finally { Pop-Location }
Write-Host "Проверен тестовый каталог $output"
