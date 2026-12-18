# Запуск в Windows из PowerShell 7. Нужен запущенный Docker Desktop.
# Оба участника в одном процессе. Передаём только собственное цветное окно.
$ErrorActionPreference = 'Stop'
$form = $null
$probe = $null
$started = $false
Push-Location (Join-Path $PSScriptRoot '..')
try {
    cargo build --locked -p kiotalk-e2e --example share_memory
    if ($LASTEXITCODE -ne 0) { throw 'Не удалось собрать пример' }
    $metadata = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
    $program = Join-Path $metadata.target_directory 'debug/examples/share_memory.exe'

    Add-Type -AssemblyName System.Windows.Forms
    $form = [Windows.Forms.Form]::new()
    $form.Text = 'Kiotalk OW-36'
    $form.ClientSize = [Drawing.Size]::new(1280, 720)
    $form.FormBorderStyle = 'FixedSingle'
    $form.ControlBox = $false
    # Оставляем узкий край на рабочем столе, чтобы окно не мешало работе.
    $form.StartPosition = 'Manual'
    $form.Location = [Drawing.Point]::new(([Windows.Forms.SystemInformation]::VirtualScreen.Right - 16), 100)
    $form.Show()

    $probe = [Diagnostics.Process]::new()
    $probe.StartInfo = [Diagnostics.ProcessStartInfo]::new($program, $form.Handle.ToInt64().ToString())
    $probe.StartInfo.UseShellExecute = $false
    $probe.StartInfo.CreateNoWindow = $true
    $probe.StartInfo.RedirectStandardOutput = $true
    $started = $probe.Start()
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $pending = $probe.StandardOutput.ReadLineAsync()
    $samples = @()
    while ($true) {
        if ($timer.Elapsed.TotalSeconds -gt 240) { throw 'Истекло время проверки' }
        [Windows.Forms.Application]::DoEvents()
        if ($form.IsDisposed) { throw 'Закрыто тестовое окно' }
        $form.BackColor = [Drawing.Color]::FromArgb([int]($timer.ElapsedMilliseconds / 10) % 255, 40, 70)
        if ($pending.IsCompleted) {
            $line = $pending.GetAwaiter().GetResult()
            if ($null -eq $line) { break }
            if ($line -match '^stopped (\d+)$') {
                $probe.Refresh()
                $sample = [pscustomobject]@{
                    Cycle = [int]$Matches[1]
                    Seconds = [math]::Round($timer.Elapsed.TotalSeconds, 1)
                    PrivateMiB = [math]::Round($probe.PrivateMemorySize64 / 1MB, 2)
                    WorkingSetMiB = [math]::Round($probe.WorkingSet64 / 1MB, 2)
                }
                $samples += $sample
                Write-Output $sample
            }
            $pending = $probe.StandardOutput.ReadLineAsync()
        }
        Start-Sleep -Milliseconds 50
    }
    $probe.WaitForExit()
    if ($probe.ExitCode -ne 0 -or $samples.Count -ne 10) { throw 'Не завершены 10 показов' }
    # Сравниваем средние после прогрева. Раньше каждый показ оставлял около 118 МиБ.
    $early = ($samples[2..4] | Measure-Object PrivateMiB -Average).Average
    $late = ($samples[7..9] | Measure-Object PrivateMiB -Average).Average
    if ($late - $early -gt 48) { throw 'Частная память после остановки выросла больше чем на 48 МиБ' }
} finally {
    if ($started -and !$probe.HasExited) { $probe.Kill() }
    if ($probe) { $probe.Dispose() }
    if ($form) { $form.Dispose() }
    Pop-Location
}
