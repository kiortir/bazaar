#Requires -Version 7.0
# Ставит закреплённый Vulkan SDK для сборки ggml-vulkan на машине без SDK (CI).
# Повторный запуск ничего не делает. Выводит каталог установки одной строкой:
# всё, что печатает установщик, уходит на консоль, а не в вывод скрипта.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$pins = Import-PowerShellDataFile "$PSScriptRoot/asr-sources.psd1"
$sdk = $pins.VulkanSdk
$cache = Join-Path (Split-Path -Parent $PSScriptRoot) 'target/asr'
$target = "C:\VulkanSDK\$($sdk.Version)"
if (Test-Path -LiteralPath "$target/Bin/glslc.exe") { Write-Output $target; exit 0 }
if (!(Test-Path -LiteralPath $target)) { New-Item -ItemType Directory -Path $target -Force | Out-Null }
New-Item -ItemType Directory -Force -Path $cache | Out-Null
$file = Join-Path $cache "vulkansdk-$($sdk.Version).exe"
if (!(Test-Path -LiteralPath $file)) {
    & curl.exe --fail --location --proto '=https' --proto-redir '=https' --retry 2 -o "$file.part" $sdk.Url
    if ($LASTEXITCODE -or (Get-FileHash -LiteralPath "$file.part").Hash -ne $sdk.Hash) {
        throw 'Не удалось получить установщик Vulkan SDK с верной контрольной суммой'
    }
    Move-Item -LiteralPath "$file.part" -Destination $file
}
if ((Get-FileHash -LiteralPath $file).Hash -ne $sdk.Hash) { throw 'Неверный SHA-256 у установщика Vulkan SDK' }
& $file --accept-licenses --default-answer --confirm-command install 2>&1 | ForEach-Object { Write-Host "$_" }
if ($LASTEXITCODE -or !(Test-Path -LiteralPath "$target/Bin/glslc.exe")) { throw 'Vulkan SDK не установлен' }
Write-Output $target
