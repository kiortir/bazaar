# Прогрев нового worktree (см. AGENTS.md, раздел «Worktree: прогрев и удаление»).
# Связывается ТОЛЬКО webrtc-prebuilt — статичный пребилд libwebrtc, читать его
# из основной копии безопасно (только чтение, без ветко-зависимых путей).
# Каталог target каждый worktree держит СОБСТВЕННЫЙ: если шарить target,
# сборки разных веток пишут в общий кэш чужие абсолютные пути, и линковка
# основной копии ломается (наблюдение 2026-12-01: /MANIFESTINPUT из чужого
# worktree в чужой сборке, E0786 invalid metadata, «required to be available
# in rlib format»).
# Миграция: если target оказался junction из прежнего workflow, связь снимается
# (cmd /c rmdir — снимает только ссылку; общий кэш основной копии не трогается)
# и создаётся пустая собственная папка. Холодный первый старт смягчает sccache
# (общий по машине кэш компиляций).
# Использование:
#   powershell -ExecutionPolicy Bypass -File scripts\wt-warm.ps1 <путь-worktree>
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$WorktreePath
)

$ErrorActionPreference = 'Stop'

$wt = (Resolve-Path -LiteralPath $WorktreePath -ErrorAction Stop).Path.TrimEnd('\')
$commonDir = git -C $wt rev-parse --path-format=absolute --git-common-dir
if ($LASTEXITCODE -ne 0) { throw "Не удалось прочитать git-данные: git -C $wt" }
$mainRoot = Split-Path -Parent ((Resolve-Path -LiteralPath $commonDir).Path.TrimEnd('\'))
if ($mainRoot -eq $wt) {
    Write-Host "Это основная рабочая копия ($wt) — прогрев не нужен."
    exit 0
}

# 1) webrtc-prebuilt — junction на пребилд основной копии. Существующая связь
#    не трогается; реальная папка (например, свой скачанный пребилд) не трогается.
$prebuilt = Join-Path $wt 'webrtc-prebuilt'
$srcPrebuilt = Join-Path $mainRoot 'webrtc-prebuilt'
if (Test-Path -LiteralPath $prebuilt) {
    $item = Get-Item -LiteralPath $prebuilt -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        Write-Host "Связь webrtc-prebuilt уже есть: $prebuilt"
    }
    else {
        Write-Warning "webrtc-prebuilt — обычная папка, не трогаю: $prebuilt"
    }
}
elseif (Test-Path -LiteralPath $srcPrebuilt) {
    New-Item -ItemType Junction -Path $prebuilt -Target $srcPrebuilt | Out-Null
    Write-Host "Связь создана: $prebuilt -> $srcPrebuilt"
}
else {
    Write-Warning "Пребилд не найден в основной копии: $srcPrebuilt — webrtc-sys-build скачает его при первой сборке"
}

# 2) target — собственный каталог worktree (НЕ общий). Junction из прежнего
#    workflow снимается; снимается только ссылка, общий кэш основной копии
#    не затрагивается.
$target = Join-Path $wt 'target'
if (Test-Path -LiteralPath $target) {
    $item = Get-Item -LiteralPath $target -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        cmd /c rmdir "$target"
        if ($LASTEXITCODE -ne 0) { throw "Не удалось снять связь: $target" }
        New-Item -ItemType Directory -Path $target | Out-Null
        Write-Host "Связь target снята — у worktree теперь собственный пустой кэш; первая сборка холодная, sccache ускорит."
    }
    else {
        Write-Host "target — собственная папка worktree, оставляю: $target"
    }
}
else {
    New-Item -ItemType Directory -Path $target | Out-Null
    Write-Host "Создан собственный target: $target (первая сборка холодная, sccache ускорит)"
}

Write-Host "Worktree готов: $wt"
