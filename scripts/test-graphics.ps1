<#
.SYNOPSIS
Probe the real Windows console helper without opening an account or audio device.
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target/release/mtui.exe')
)
$ErrorActionPreference = 'Stop'
$taskExe = (Resolve-Path -LiteralPath $Exe).Path
$taskOldTerminal = [Environment]::GetEnvironmentVariable('MTUI_TERMINAL', 'Process')
try {
    foreach ($taskMode in @('windows-terminal', 'native')) {
        $taskValue = $taskMode
        [Environment]::SetEnvironmentVariable('MTUI_TERMINAL', $taskValue, 'Process')
        $taskJson = (& $taskExe --diagnose-graphics | Out-String).Trim()
        if ($LASTEXITCODE -ne 0) { throw "Graphics probe failed for $taskMode : $taskJson" }
        $taskResult = $taskJson | ConvertFrom-Json
        if ($taskResult.cell_width -le 0 -or $taskResult.cell_height -le 0) {
            throw "Invalid cell size: $taskJson"
        }
        Write-Output "$taskMode : $taskJson"
    }
} finally {
    [Environment]::SetEnvironmentVariable('MTUI_TERMINAL', $taskOldTerminal, 'Process')
}
