# Сборка стенда или выпуска, локальные артефакты только в target/asr. Запускать в PowerShell 7.
# debug — отладочный стенд для проверок, release — процесс для каталога выпуска.
# Для vulkan нужен установленный Vulkan SDK (переменная VULKAN_SDK).
param(
    [ValidateSet('cpu', 'cuda', 'vulkan')][string]$Backend = 'cpu',
    [ValidateSet('base', 'small', 'large-v3-turbo')][string]$Model = 'base',
    [ValidateSet('debug', 'release')][string]$CargoProfile = 'debug'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$cache = Join-Path $root 'target/asr'
$pins = Import-PowerShellDataFile "$PSScriptRoot/asr-sources.psd1"
$revision = $pins.Revision
$source = Join-Path $cache "whisper.cpp-$revision"
$build = Join-Path $cache 'bridge'
$package = Join-Path $cache $Backend
$models = Join-Path $cache 'models'
New-Item -ItemType Directory -Force -Path $cache,$build,$package,$models | Out-Null

function Get-VerifiedFile([string]$name, [string]$url, [string]$hash) {
    $path = Join-Path $cache $name
    if (!(Test-Path -LiteralPath $path)) {
        & curl.exe --fail --location --proto '=https' --proto-redir '=https' --retry 2 -o "$path.part" $url
        if ($LASTEXITCODE -or (Get-FileHash -LiteralPath "$path.part").Hash -ne $hash) {
            throw "Не удалось получить проверенный файл $name"
        }
        Move-Item -LiteralPath "$path.part" -Destination $path
    }
    if ((Get-FileHash -LiteralPath $path).Hash -ne $hash) { throw "Неверный SHA-256 у $name" }
    return $path
}

$weights = "https://huggingface.co/ggerganov/whisper.cpp/resolve/$($pins.Weights)/ggml-$Model.bin"
Get-VerifiedFile "models/ggml-$Model.bin" $weights $pins.Models[$Model] | Out-Null
$srcZip = Get-VerifiedFile 'whisper-src.zip' "https://codeload.github.com/ggml-org/whisper.cpp/zip/$revision" $pins.SourceHash
Expand-Archive -LiteralPath $srcZip -DestinationPath $cache -Force
$archive = if ($Backend -eq 'cuda') { $pins.Archives.cuda } else { $pins.Archives.cpu }
$name = $archive.Name
$zip = Get-VerifiedFile $name "https://github.com/ggml-org/whisper.cpp/releases/download/$($pins.Build)/$name" $archive.Hash
$vendor = Join-Path $cache "vendor-$Backend"
Expand-Archive -LiteralPath $zip -DestinationPath $vendor -Force
Get-ChildItem -Path $vendor -Recurse -Filter '*.dll' | Where-Object {
    $_.Name -match '^(ggml.*|whisper|cublas.*|cudart.*|nvrtc.*)\.dll$'
} | Copy-Item -Destination $package -Force
Copy-Item "$source/LICENSE" "$package/whisper-LICENSE.txt" -Force

Push-Location $root
try {
    if ($CargoProfile -eq 'release') {
        & cargo build --locked --release -p kiotalk-asr --bin kiotalk-asr
    } else {
        # Проверка 1,6 ГБ весов входит в тайм-аут запуска даже на отладочном стенде.
        & cargo build --locked -p kiotalk-asr --bin kiotalk-asr --config profile.dev.package.sha2.opt-level=3
    }
    if ($LASTEXITCODE) { throw 'Не собрался kiotalk-asr' }
    Copy-Item "target/$CargoProfile/kiotalk-asr.exe" $package -Force
    $vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio/Installer/vswhere.exe'
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    $runtime = "$vs/VC/Redist/MSVC/$($pins.RuntimeVersion)/x64"
    foreach ($dll in $pins.Runtime.Keys) {
        $component = if ($dll -eq 'vcomp140.dll') { 'OpenMP' } else { 'CRT' }
        $file = "$runtime/Microsoft.VC143.$component/$dll"
        if (!(Test-Path -LiteralPath $file) -or (Get-FileHash -LiteralPath $file).Hash -ne $pins.Runtime[$dll]) {
            throw "Для сборки нужен проверенный VC Redist $($pins.RuntimeVersion) x64, файл $dll"
        }
        Copy-Item -LiteralPath $file -Destination $package -Force
    }
    Import-Module "$vs/Common7/Tools/Microsoft.VisualStudio.DevShell.dll"
    Enter-VsDevShell -VsInstallPath $vs -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64'
    Set-Location $build
    foreach ($lib in 'whisper','ggml','ggml-base') {
        $exports = & dumpbin.exe /nologo /exports "$package/$lib.dll" | ForEach-Object {
            if ($_ -match '^\s+\d+\s+[A-F0-9]+\s+[A-F0-9]+\s+([a-zA-Z]\w+)') { $Matches[1] }
        }
        if (!$exports) { throw "Нет экспортов $lib.dll" }
        @("LIBRARY $lib.dll","EXPORTS") + $exports | Set-Content -Encoding ascii "$lib.def"
        & lib.exe /nologo "/def:$lib.def" /machine:x64 "/out:$lib.lib"
        if ($LASTEXITCODE) { throw "Не создана $lib.lib" }
    }
    & cl.exe /nologo /LD /MT /O2 /EHsc /std:c++17 /utf-8 "/I$source/include" "/I$source/ggml/include" "$root/crates/asr/native/bridge.cpp" whisper.lib ggml.lib ggml-base.lib /link "/OUT:$package/kiotalk-engine.dll"
    if ($LASTEXITCODE) { throw 'Не собрался kiotalk-engine.dll' }
    if ($Backend -eq 'vulkan') {
        $vk = Join-Path $cache 'vk-build'
        & cmake.exe -S $source -B $vk -G Ninja -DCMAKE_BUILD_TYPE=Release -DGGML_VULKAN=ON -DGGML_BACKEND_DL=ON -DBUILD_SHARED_LIBS=ON -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_EXAMPLES=OFF -DWHISPER_BUILD_SERVER=OFF -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF
        if ($LASTEXITCODE) { throw "Не настроился ggml-vulkan: требуется Vulkan SDK (VULKAN_SDK = $env:VULKAN_SDK)" }
        & cmake.exe --build $vk --target ggml-vulkan
        if ($LASTEXITCODE) { throw 'Не собрался ggml-vulkan' }
        Copy-Item "$vk/bin/ggml-vulkan.dll" $package -Force
    }
} finally { Pop-Location }
