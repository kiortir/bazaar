# Только искусственные реплики. Не читает папки встреч и не включает микрофон.
param(
    [ValidateSet('cpu', 'cuda', 'vulkan')][string]$Backend = 'cpu',
    [ValidateSet('base', 'small', 'large-v3-turbo')][string]$Model = 'base',
    [uint16]$Device = 0,
    [ValidateRange(1,50)][int]$Repeat = 1,
    [ValidateRange(0,60)][int]$Minutes = 0,
    [switch]$Varied,
    [switch]$Measure
)
$ErrorActionPreference = 'Stop'
if ($Varied -and !$Minutes) { throw 'Для набора разных фраз задайте длительность встречи в минутах' }
$root = Split-Path -Parent $PSScriptRoot
$fixtures = Join-Path $root 'target/asr/fixtures'
New-Item -ItemType Directory -Path $fixtures -Force | Out-Null
Add-Type -AssemblyName System.Speech
$speaker = [System.Speech.Synthesis.SpeechSynthesizer]::new()
try {
    $speaker.SelectVoice('Microsoft Irina Desktop')
    $format = [System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(48000,
        [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen, [System.Speech.AudioFormat.AudioChannel]::Mono)
    $phrases = @(
        'Добрый день, коллеги. Сегодня мы обсуждаем план работы на следующую неделю. Начнём с первого вопроса.',
        'Предлагаю встретиться в пятницу в десять часов утра. Всем спасибо.'
    )
    if ($Minutes) {
        $phrases += @(
            'Анна и Борис проверят двадцать три заявки.',
            'Да.',
            'Мария, отправьте отчёт до пятницы.'
        )
        if ($Varied) {
            # По пять реплик на минуту, шестая дорожка всегда без речи.
            $phrases += @(
                'Вчера мы обсудили доставку оборудования и решили перенести запуск на середину следующего месяца.',
                'Сергей проверит адрес склада и позвонит водителю после обеда.',
                'В офис привезли восемь новых мониторов.',
                'Нет.',
                'Ирина, уточните номер договора.',
                'У нас осталось два вопроса по отчёту. Сначала давайте сверим цифры за прошлый квартал.',
                'Подождите, пожалуйста, я ещё не получил последнюю версию документа.',
                'Елена назначила встречу на девять утра.',
                'Верно.',
                'Следующий созвон состоится в среду.',
                'Коллеги, перед тем как закончить встречу, напомню о сроках подачи заявок на обучение.',
                'Можно я добавлю ещё один пункт в повестку на завтра?',
                'Дмитрий отправил пять писем в Казань.',
                'Можно.',
                'Второй вариант пока не утверждён.',
                'По итогам проверки мы оставляем прежний порядок работы и меняем только время приёма.',
                'Я правильно понимаю, что в субботу отдел работает до обеда?',
                'Светлана оформила возврат трёх заказов.',
                'Хорошо.',
                'Доступ к архиву уже восстановили.',
                'Сегодня в первой половине дня мы получили письмо от партнёров из Новосибирска.',
                'Олег, пожалуйста, не отправляйте документы до моего звонка.',
                'Во вторник у нас семь встреч.',
                'Спасибо.',
                'Окончательное решение примем завтра.'
            )
        }
        [System.IO.File]::WriteAllText((Join-Path $fixtures 'reference.json'),
            (ConvertTo-Json -InputObject $phrases), [System.Text.UTF8Encoding]::new($false))
    }
    for ($i=0; $i -lt $phrases.Count; $i++) {
        if ($Varied) { $speaker.Rate = @(0,-1,1,2,-2,0)[[int][math]::Floor($i / 5)] }
        $speaker.SetOutputToWaveFile((Join-Path $fixtures "$i.wav"), $format)
        $speaker.Speak($phrases[$i])
        $speaker.SetOutputToNull()
    }
} finally { $speaker.Dispose() }
Push-Location $root
$monitor = $null
try {
    $opts = @()
    if ($Minutes) {
        foreach ($package in @('kiotalk-core','kiotalk-asr','flacenc','sha2')) {
            $opts += @('--config', "profile.dev.package.$package.opt-level=3")
        }
    }
    & cargo run @opts --locked -p kiotalk-asr --example asr_probe -- $Backend $Model $Device $Repeat $Minutes | ForEach-Object {
        $_
        if ($Measure -and $_ -match '^pid=(\d+) ') {
            $monitor = Start-ThreadJob -ArgumentList ([int]$Matches[1]) -ScriptBlock {
                param($worker)
                $filter = "Name LIKE 'pid_${worker}_%'"
                $until = [DateTime]::UtcNow.AddMinutes(90)
                while ([DateTime]::UtcNow -lt $until) {
                    $process = Get-Process -Id $worker -ErrorAction SilentlyContinue
                    if (!$process -or $process.ProcessName -ne 'kiotalk-asr') { break }
                    $peak = $process.PeakWorkingSet64
                    $engines = Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine -Filter $filter
                    $memory = Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter $filter
                    $busy = $engines | Sort-Object UtilizationPercentage -Descending | Select-Object -First 1
                    [pscustomobject]@{
                        CpuSeconds = [math]::Round($process.CPU, 2)
                        WorkingSetMiB = [math]::Round($peak / 1MB, 1)
                        DedicatedMiB = [math]::Round(($memory | Measure-Object DedicatedUsage -Sum).Sum / 1MB, 1)
                        SharedMiB = [math]::Round(($memory | Measure-Object SharedUsage -Sum).Sum / 1MB, 1)
                        Engine = ($busy.Name -split 'engtype_')[-1]
                        BusyPercent = [int]$busy.UtilizationPercentage
                    }
                    Start-Sleep -Milliseconds 400
                }
            }
        }
    }
    if ($LASTEXITCODE) { throw 'Проба распознавания завершилась ошибкой' }
} finally {
    if ($monitor) { Receive-Job $monitor -Wait -AutoRemoveJob | Format-Table }
    Pop-Location
}
