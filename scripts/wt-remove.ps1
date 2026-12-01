# Удаление worktree с предварительным снятием junction-связей (см. AGENTS.md,
# раздел «Worktree: прогрев и удаление»). Связи (target, webrtc-prebuilt)
# указывают на каталоги основной копии: если позволить git удалять worktree
# как есть, он может пройти по связям и снести кэш сборки основной копии.
# Порядок: сначала cmd /c rmdir для связей, затем git worktree remove.
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$WorktreePath,
    [switch]$Force,          # передать --force в git worktree remove (незакоммиченные изменения будут потеряны)
    [switch]$DeleteBranch    # после удаления удалить ветку worktree (git branch -d)
)

$ErrorActionPreference = 'Stop'

$wt = (Resolve-Path -LiteralPath $WorktreePath -ErrorAction Stop).Path.TrimEnd('\')

# Работаем только с зарегистрированным worktree; основную копию не трогаем.
$raw = git -C $wt worktree list --porcelain
if ($LASTEXITCODE -ne 0) { throw "Не удалось прочитать список worktree (git -C $wt)" }
$entries = @()
$current = $null
foreach ($line in $raw) {
    if ($line -like 'worktree *') {
        if ($current) { $entries += $current }
        $current = @{ path = $line.Substring(9) }
    }
    elseif ($line -like 'branch *') { $current.branch = $line.Substring(7) }
    elseif ($line -eq '') {
        if ($current) { $entries += $current; $current = $null }
    }
}
if ($current) { $entries += $current }

$norm = { param($p) ($p -replace '/', '\') }
$mainPath = $entries[0].path
$hit = $entries | Where-Object { (& $norm $_.path) -eq $wt } | Select-Object -First 1
if (-not $hit) { throw "Путь не зарегистрирован как worktree: $wt" }
if ((& $norm $mainPath) -eq $wt) { throw "Это основная рабочая копия ($wt). Скрипт удаляет только связанные worktree." }

# 1) Снять junction-связи — только сами связи, содержимое не трогаем.
foreach ($name in 'target', 'webrtc-prebuilt') {
    $p = Join-Path $wt $name
    if (Test-Path -LiteralPath $p) {
        $item = Get-Item -LiteralPath $p -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            cmd /c rmdir "$p"
            if ($LASTEXITCODE -ne 0) { throw "Не удалось снять связь: $p" }
            Write-Host "Связь снята: $p"
        }
        else {
            if ($name -eq 'target') {
                Write-Host "target — собственный кэш worktree, удалится вместе с worktree: $p"
            }
            else {
                Write-Warning "webrtc-prebuilt — обычная папка, а не связь; будет удалена вместе с worktree: $p"
            }
        }
    }
}

# 2) Удалить worktree средствами git (из контекста основной копии).
$gitArgs = @('worktree', 'remove')
if ($Force) { $gitArgs += '--force' }
$gitArgs += $wt
git -C $mainPath @gitArgs
if ($LASTEXITCODE -ne 0) { throw "git worktree remove завершился с ошибкой (код $LASTEXITCODE)." }

# 3) Опционально удалить ветку (безопасный -d; при отказе git подскажет -D).
if ($DeleteBranch -and $hit.branch) {
    $branch = $hit.branch -replace '^refs/heads/', ''
    git -C $mainPath branch -d $branch
    if ($LASTEXITCODE -ne 0) { Write-Warning "Ветка $branch не удалена автоматически (см. сообщение git выше)." }
}

Write-Host "Worktree удалён: $wt"
