#Requires -Version 7.0
# Общие действия над локальным стендом target/asr для тестового и выпускного каталога.
# Подключается точкой с вызовом из другого сценария scripts.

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

function Get-VendorHashes($Archive, [string]$Cache) {
    $path = Join-Path $Cache $Archive.Name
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

# Запись пакета каталога: только перечисленные файлы, свёренные с источником, где он известен.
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

# Ожидаемые файлы варианта: библиотеки издателя, процесс, мост, лицензия, среда выполнения.
function Get-EngineFiles([string]$Kind, $Pins, [string]$Cache, [string]$AsrExe, [string]$Source) {
    $cpu = Get-VendorHashes $Pins.Archives.cpu $Cache
    $files = if ($Kind -eq 'cuda') { Get-VendorHashes $Pins.Archives.cuda $Cache } else { $cpu.Clone() }
    $files['kiotalk-asr.exe'] = Get-AssetHash $AsrExe
    # Мост собирается из исходников непосредственно в каталоге выбранного варианта.
    $files['kiotalk-engine.dll'] = $null
    $files['whisper-LICENSE.txt'] = Get-AssetHash (Join-Path $Source 'LICENSE')
    foreach ($dll in $Pins.Runtime.Keys) { $files.Add($dll, $Pins.Runtime[$dll]) }
    if ($Kind -eq 'vulkan') { $files['ggml-vulkan.dll'] = Get-AssetHash "$Cache/vk-build/bin/ggml-vulkan.dll" }
    return $files
}

# Удаляет прежние файлы каталога в папке, оставляя папку.
function Reset-CatalogDir([string]$Directory, [string[]]$Names) {
    if (!(Test-Path -LiteralPath $Directory)) { New-Item -ItemType Directory -Path $Directory | Out-Null }
    Confirm-RegularPath $Directory $true
    foreach ($name in $Names) {
        $path = Join-Path $Directory $name
        if (Test-Path -LiteralPath $path) {
            Confirm-RegularPath $path
            Remove-Item -LiteralPath $path
        }
    }
}
