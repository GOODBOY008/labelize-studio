param([string]$ConfigPath, [switch]$Remove, [int]$ProbePort)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/queue.ps1"
if ($PSBoundParameters.ContainsKey('ProbePort')) {
    $current = Get-LabelizeRegistration @{ setup_complete = $true; raw_port = $ProbePort }
    if ($current.Queue) { exit 0 }
    exit 1
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$admin = (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (!$admin) {
    $arguments = '-NoProfile -ExecutionPolicy Bypass -File "' + $PSCommandPath + '"'
    $arguments += ' -ConfigPath "' + $ConfigPath + '"'
    if ($Remove) { $arguments += ' -Remove' }
    $p = Start-Process powershell.exe -Verb RunAs -ArgumentList $arguments -Wait -PassThru
    exit $p.ExitCode
}
$config = Get-Content -LiteralPath $ConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
Set-LabelizeRegistration $config -Remove:$Remove
if (!$Remove) {
    Write-Output 'Queue installed. In ZDesigner Driver Settings, set Status checking > Status check type to Disabled.'
}
