# Извлекает из CHANGELOG.md текст секции релиза — для заметок GitHub-релиза
# и поля notes в manifest.json (шаг release в .github/workflows/client.yml).
# Секция начинается строкой `## <Tag>` (например `## v0.1.0 — учётные записи
# и переход на них`) и длится до следующего заголовка `## ` или конца файла;
# секции нет — падаем с ошибкой.
param(
    [string]$Tag,
    [string]$ChangelogPath = "CHANGELOG.md"
)

$ErrorActionPreference = 'Stop'

# -Encoding UTF8: CHANGELOG в UTF-8 без BOM, а Windows PowerShell без явной
# кодировки читает его как ANSI и портит кириллицу.
$lines = Get-Content -Path $ChangelogPath -Encoding UTF8

# Заголовок секции: `## <Tag>` целиком или с продолжением на той же строке,
# но не `## v0.1.01` при поиске `v0.1.0`.
$headerPattern = '^## ' + [regex]::Escape($Tag) + '(\s|$)'

$start = -1
for ($i = 0; $i -lt $lines.Count; $i++) {
    if ($lines[$i] -match $headerPattern) {
        $start = $i
        break
    }
}

if ($start -lt 0) {
    throw "Нет секции $Tag в CHANGELOG"
}

$section = [System.Collections.Generic.List[string]]::new()
for ($i = $start; $i -lt $lines.Count; $i++) {
    if ($i -gt $start -and $lines[$i].StartsWith('## ')) {
        break
    }
    $section.Add($lines[$i])
}

($section -join "`n").TrimEnd()
