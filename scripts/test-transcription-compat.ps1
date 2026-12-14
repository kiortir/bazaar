# Два набора тестов из среза со схемой v3. В первом меняем лишь службу,
# во втором клиент. Временную БД v3 в обоих случаях создаёт прежняя консоль.
[CmdletBinding()]
param([switch]$WithDisplay, [switch]$BuildOnly, [switch]$KeepBuild)

$ErrorActionPreference = 'Stop'
$baseline = '929c753d393de4393beba7dccc64a2a6af2588518339ce5a57169a88b76a1e29'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$dir = Join-Path $repo ('target\compat-' + [guid]::NewGuid().ToString('N').Substring(0, 10))
$archive = Join-Path $dir 'source.tar'
$manifest = Join-Path $dir 'Cargo.toml'
$source = $repo.Replace('\', '/')
$utf8 = [System.Text.UTF8Encoding]::new($false)

function Set-CompatFragment([string]$Path, [string]$Before, [string]$After) {
    $original = [System.IO.File]::ReadAllText($Path)
    if (-not $original.Contains($Before)) { throw "Не найден фрагмент в $Path" }
    [System.IO.File]::WriteAllText($Path, $original.Replace($Before, $After), $utf8)
}

Push-Location $repo
try {
    $null = New-Item -ItemType Directory -Path $dir
    Write-Output "Стенд $dir"
    git archive --format=tar --output=$archive $baseline -- Cargo.toml crates
    if ($LASTEXITCODE -ne 0) { throw 'Не удалось прочитать предыдущую версию из Git' }
    tar.exe -xf $archive -C $dir
    if ($LASTEXITCODE -ne 0) { throw 'Не удалось извлечь тесты и зависимости' }
    Copy-Item -LiteralPath (Join-Path $repo 'Cargo.lock') -Destination $dir

    # Cargo различает локальные пакеты в общем lock-файле по имени и версии.
    # Меняем только метки архивных пакетов, исходники приложения остаются прежними.
    foreach ($package in @('core', 'client', 'link-service')) {
        $path = Join-Path $dir "crates\$package\Cargo.toml"
        $version = if ($package -eq 'client') { '0.1.2' } else { '0.1.0' }
        Set-CompatFragment $path "version = ""$version""" "version = ""$version-v3"""
    }

    $old = Join-Path $dir 'crates\e2e'
    $new = Join-Path $dir 'crates\compat'
    Copy-Item -LiteralPath $old -Destination $new -Recurse
    Set-CompatFragment $manifest '"crates/e2e"' '"crates/e2e", "crates/compat"'
    Set-CompatFragment "$old\Cargo.toml" 'path = "../link-service"' "path = ""$source/crates/link-service"""
    Copy-Item -LiteralPath 'crates\e2e\src\service.rs' -Destination "$old\src\service.rs"
    Set-CompatFragment "$new\Cargo.toml" 'name = "kiotalk-e2e"' 'name = "kiotalk-compat"'
    [System.IO.File]::AppendAllText("$new\Cargo.toml", "`n[lib]`nname = ""kiotalk_e2e""`n", $utf8)
    Set-CompatFragment "$new\Cargo.toml" 'path = "../client"' "path = ""$source/crates/client"""
    Set-CompatFragment "$new\src\stack.rs" 'Ok(Target {' 'Ok(Target { journal: None,'
    # Новая версия должна распознать отсутствие API до создания ключей.
    $probe = @'
    let user = stack.login("boris");
    let keys = stack.db_path().with_extension("keys");
    assert!(kiotalk_client::api::devices::update_in(
        &keys, &stack.base, &user.session_token, "unused", None, &false.into()
    ).expect("проверка возможностей").is_none());
    assert!(!keys.exists());
    let mut member = Member::join(
'@
    Set-CompatFragment "$new\tests\join_leave.rs" 'let mut member = Member::join(' $probe

    $tests = @('--test', 'join_leave', '--test', 'audio')
    if ($WithDisplay) { $tests += @('--test', 'screenshare', '--test', 'teardown') }
    $opts = @('--manifest-path', $manifest, '--target-dir', (Join-Path $dir 'target'))
    foreach ($case in @('kiotalk-e2e', 'kiotalk-compat')) {
        Write-Output "Сборка $case"
        cargo test @opts -p $case @tests --no-run
        if ($LASTEXITCODE -ne 0) { throw "Ошибка сборки $case" }
    }
    if (-not $BuildOnly) {
        foreach ($case in @('kiotalk-e2e', 'kiotalk-compat')) {
            Write-Output "Проверка $case"
            cargo test @opts --locked -p $case @tests -- --ignored --test-threads=1
            if ($LASTEXITCODE -ne 0) { throw "Не прошла проверка $case" }
        }
        # Убираем только созданную этим процессом временную сборку после успеха.
        if (-not $KeepBuild) {
            $stage = Get-Item -LiteralPath $dir
            $parent = Get-Item -LiteralPath (Join-Path $repo 'target')
            if ($stage.FullName -ne $dir -or $stage.Parent.FullName -ne $parent.FullName -or
                $stage.Name -notmatch '^compat-[0-9a-f]{10}$' -or
                (($parent.Attributes -bor $stage.Attributes) -band [IO.FileAttributes]::ReparsePoint) -or
                (Get-ChildItem -LiteralPath $dir -Recurse -Force -Attributes ReparsePoint | Select-Object -First 1)) {
                throw "Не удалось подтвердить безопасный путь временной сборки $dir"
            }
            Remove-Item -LiteralPath $stage.FullName -Recurse -Force
        }
    }
} finally {
    Pop-Location
}
