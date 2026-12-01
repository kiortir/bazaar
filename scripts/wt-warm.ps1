# Прогрев нового worktree: junction-связи каталогов сборки из основной рабочей копии.
#
# Свежий worktree не содержит target/ и webrtc-prebuilt/ (оба в .gitignore):
# без пребилда libwebrtc сборка не начнётся, а cargo начнёт её с нуля.
# Скрипт сам находит основную рабочую копию (общий каталог .git) и создаёт в
# worktree связи <wt>\target -> <main>\target и
# <wt>\webrtc-prebuilt -> <main>\webrtc-prebuilt.
#
# Использование (из любого места, путь можно передавать с пробелами):
#   powershell -ExecutionPolicy Bypass -File scripts\wt-warm.ps1 <путь-к-worktree>
#
# Повторный запуск безопасен: уже существующие связи и папки не трогаются.
# Снятие связи (только так; не Remove-Item -Recurse — риск удалить содержимое
# основной папки):
#   cmd /c rmdir <путь>\target
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$WorktreePath
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $WorktreePath -PathType Container)) {
    throw "Worktree не найден: $WorktreePath"
}
$WorktreePath = (Resolve-Path -LiteralPath $WorktreePath).Path

# Основная рабочая копия — родитель общего каталога .git (git >= 2.31).
$commonDir = git -C $WorktreePath rev-parse --path-format=absolute --git-common-dir
if (-not $commonDir) {
    throw "Не удалось определить общий каталог .git — $WorktreePath репозиторий?"
}
$mainRoot = Split-Path -Parent $commonDir
if ($mainRoot -eq $WorktreePath) {
    Write-Host "Это основная рабочая копия, а не worktree — прогрев не нужен."
    exit 0
}

$pairs = @(
    @{ Name = "target";          Why = "кэш сборки cargo — тёплый старт без пересборки с нуля" },
    @{ Name = "webrtc-prebuilt"; Why = "пребилд libwebrtc, обязателен для сборки (в .gitignore)" }
)

$failed = $false
foreach ($pair in $pairs) {
    $name = $pair.Name
    $src  = Join-Path $mainRoot $name
    $dst  = Join-Path $WorktreePath $name

    if (Test-Path -LiteralPath $dst) {
        $item = Get-Item -LiteralPath $dst -Force
        if ($item.LinkType -eq "Junction") {
            Write-Host "  $name : связь уже есть — пропуск."
        } else {
            Write-Warning "  $name : в worktree уже существует реальная папка — не трогаю."
        }
        continue
    }

    if (-not (Test-Path -LiteralPath $src)) {
        Write-Warning "  $name : в основной копии нет $src ($($pair.Why)). Сначала собери её там, затем повтори."
        $failed = $true
        continue
    }

    New-Item -ItemType Junction -Path $dst -Target $src | Out-Null
    Write-Host "  $name : $dst -> $src ($($pair.Why))"
}

if ($failed) { exit 1 }
Write-Host "Worktree прогрет: $WorktreePath"
