# Два процесса обмениваются описаниями через каналы в памяти. SDP на диск не пишется.
# Для -Peer в PATH доверенного тестового ПК нужен тот же transfer_probe.exe.
[CmdletBinding()]
param(
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9_.-]*$')]
    [string]$Peer,
    [ValidatePattern('^[0-9.]+:[0-9]+$')]
    [string]$Stun
)

$ErrorActionPreference = 'Stop'
$binary = (Resolve-Path (Join-Path $PSScriptRoot '..\target\debug\examples\transfer_probe.exe')).Path

function Start-TransferEndpoint([string]$FileName, [string]$Options) {
    $config = [System.Diagnostics.ProcessStartInfo]::new($FileName, $Options)
    $config.UseShellExecute = $false
    $config.CreateNoWindow = $true
    $config.RedirectStandardInput = $true
    $config.RedirectStandardOutput = $true
    $config.RedirectStandardError = $true
    $config.StandardOutputEncoding = [Text.Encoding]::UTF8
    $config.StandardErrorEncoding = [Text.Encoding]::UTF8
    return [System.Diagnostics.Process]::Start($config)
}

function Copy-TransferSignal($Source, $Destination) {
    $read = $Source.StandardOutput.ReadLineAsync()
    if (-not $read.Wait(65000) -or [string]::IsNullOrEmpty($read.Result)) {
        throw 'Не получено описание соединения'
    }
    $Destination.StandardInput.WriteLine($read.Result)
    $Destination.StandardInput.Close()
}

$sender = $null
$receiver = $null
try {
    $sender = Start-TransferEndpoint $binary "send $Stun"
    if ($Peer) {
        $receiver = Start-TransferEndpoint 'ssh.exe' "-T -o BatchMode=yes -o StrictHostKeyChecking=yes $Peer transfer_probe.exe receive $Stun"
    } else {
        $receiver = Start-TransferEndpoint $binary "receive $Stun"
    }
    Copy-TransferSignal $sender $receiver
    Copy-TransferSignal $receiver $sender
    foreach ($process in @($sender, $receiver)) {
        if (-not $process.WaitForExit(65000)) { throw 'Превышено время ожидания' }
        $process.StandardError.ReadToEnd()
        if ($process.ExitCode -ne 0) { throw 'Прямая передача не завершилась' }
    }
} finally {
    foreach ($process in @($sender, $receiver)) {
        if ($null -ne $process) {
            if (-not $process.HasExited) { $process.Kill() }
            $process.Dispose()
        }
    }
}
