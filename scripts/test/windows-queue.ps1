# Exercise registration against in-memory printer cmdlets only. Neither the
# elevation entry point nor the actual Windows print subsystem is invoked.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/../../platform/windows/queue.ps1"

function Get-Printer { $script:printers }
function Get-PrinterPort { $script:port }
function Get-CimInstance($ClassName, $Filter) {
    if ($ClassName -eq 'Win32_TCPIPPrinterPort') { return $script:port }
    if ($ClassName -eq 'Win32_Printer') { return $script:printers }
    throw 'Unexpected printer query'
}
function Get-PrinterDriver($Name) { @{ Name = $Name } }
function Get-ItemPropertyValue { $script:protectedMode }
function Add-PrinterPort($Name, $PrinterHostAddress, $PortNumber, $SNMP) {
    $script:port = @{ Name = $Name; HostAddress = $PrinterHostAddress; PortNumber = $PortNumber; Protocol = 1 }
}
function Add-Printer($Name, $DriverName, $PortName, $Shared) {
    if ($script:failAt -eq 'printer') { throw 'add failed' }
    $script:printers = @(@{ Name = $Name; DriverName = $DriverName; PortName = $PortName; Shared = $Shared })
}
function Set-CimInstance($InputObject, $Property) {
    if ($script:failAt -eq 'options' -and $Property.ContainsKey('EnableBIDI')) { throw 'configuration failed' }
}
function Set-Printer { $script:repairs++ }
function Remove-Printer { $script:printers = @() }
function Remove-PrinterPort { $script:port = $null }
function Expect-Failure([scriptblock]$Operation, $Reason) {
    try { & $Operation }
    catch {
        if ($_.Exception.Message -notmatch $Reason) { throw }
        return
    }
    throw "Expected failure matching $Reason"
}

$config = @{ setup_complete = $false; raw_port = 9100; windows_driver = 'ZDesigner ZD421 ZPL' }
$printers = @()
$port = $null
$repairs = 0
$protectedMode = 1
Expect-Failure { Set-LabelizeRegistration $config } 'protected print mode'
$protectedMode = 0
foreach ($stage in @('printer','options')) {
    $failAt = $stage
    Expect-Failure { Set-LabelizeRegistration $config } 'failed'
    if ($port -or $printers.Count) { throw 'New partial registration survived rollback' }
}
$failAt = ''
Set-LabelizeRegistration $config
Expect-Failure { Set-LabelizeRegistration $config -Remove } 'Another profile'
$config.setup_complete = $true
if (!(Get-LabelizeRegistration $config).Queue) { throw 'Existing queue was not recognized' }
$failAt = 'options'
Expect-Failure { Set-LabelizeRegistration $config } 'configuration failed'
if (!$port -or !$printers.Count) { throw 'Failed repair removed a previous registration' }
$failAt = ''
Set-LabelizeRegistration $config
if ($repairs -ne 2) { throw 'Did not reuse the existing queue' }
foreach ($pair in @(@('HostAddress','192.0.2.1'), @('PortNumber',9101), @('Protocol',2))) {
    $key = $pair[0]
    $saved = $port[$key]
    $port[$key] = $pair[1]
    Expect-Failure { Set-LabelizeRegistration $config -Remove } 'RAW endpoint'
    $port[$key] = $saved
}
$printers[0].Shared = $true
Expect-Failure { Set-LabelizeRegistration $config -Remove } 'different printer'
$printers[0].Shared = $false
$printers[0].DriverName = 'Generic'
Expect-Failure { Set-LabelizeRegistration $config } 'different printer'
$printers[0].DriverName = $config.windows_driver
$printers += @{ Name = 'Unrelated'; PortName = $port.Name }
Expect-Failure { Set-LabelizeRegistration $config -Remove } 'Another printer uses'
if ($printers.Count -ne 2 -or !$port) { throw 'Foreign resources were changed' }
$printers = @($printers[0])
Set-LabelizeRegistration $config -Remove
if ($port -or $printers.Count) { throw 'Matching registration was not removed' }
Write-Output 'PASS Windows queue ownership, blocked drivers, failed setup, repair and removal with test doubles'
