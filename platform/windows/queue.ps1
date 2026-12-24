# Read-only registration checks shared by startup, repair and removal.
function Get-LabelizeRegistration($Config) {
    $queueName = 'LabelizePrinter'
    $portName = 'LabelizePrinter_RAW'
    if ($Config.raw_port -lt 1024 -or $Config.raw_port -gt 65535) {
        throw 'Invalid RAW port'
    }
    $printers = @(Get-Printer)
    $queue = $printers | Where-Object { $_.Name -eq $queueName }
    $port = Get-PrinterPort | Where-Object { $_.Name -eq $portName }
    if (($queue -or $port) -and !$Config.setup_complete) {
        throw 'Another profile owns the queue or port.'
    }
    if ($queue -and (!$port -or $queue.PortName -ne $portName -or $queue.Shared -or
        $queue.DriverName -notmatch 'ZDesigner' -or $queue.DriverName -notmatch 'ZPL')) {
        throw 'A different printer already owns the LabelizePrinter queue name.'
    }
    if ($printers | Where-Object { $_.PortName -eq $portName -and $_.Name -ne $queueName }) {
        throw 'Another printer uses this port.'
    }
    $tcp = $null
    if ($port) {
        $tcp = Get-CimInstance Win32_TCPIPPrinterPort -Filter "Name='LabelizePrinter_RAW'"
        if (!$tcp -or $tcp.HostAddress -ne '127.0.0.1' -or $tcp.Protocol -ne 1 -or
            $tcp.PortNumber -ne $Config.raw_port) {
            throw 'The existing port does not match the saved RAW endpoint.'
        }
    }
    return @{ Queue = $queue; Port = $tcp }
}

function Set-LabelizeRegistration($Config, [switch]$Remove) {
    $current = Get-LabelizeRegistration $Config
    $queueName = 'LabelizePrinter'
    $portName = 'LabelizePrinter_RAW'
    if ($Remove) {
        if ($current.Queue) { Remove-Printer -Name $queueName }
        if ($current.Port) { Remove-PrinterPort -Name $portName }
        return
    }
    $protected = Get-ItemPropertyValue -Path 'HKLM:\SOFTWARE\Policies\Microsoft\Windows NT\Printers\WPP' -Name 'WindowsProtectedPrintGroupPolicyState' -ErrorAction SilentlyContinue
    if ($protected -eq 1) { throw 'Windows protected print mode blocks ZDesigner. This app does not change that policy.' }
    $driver = Get-PrinterDriver -Name $Config.windows_driver -ErrorAction Stop
    if ($driver.Name -ne $Config.windows_driver -or $driver.Name -notmatch 'ZDesigner' -or $driver.Name -notmatch 'ZPL') {
        throw 'Select a Zebra ZDesigner ZPL driver'
    }
    $createdPort = $false
    $createdQueue = $false
    try {
        if ($current.Port) {
            Set-CimInstance -InputObject $current.Port -Property @{ SNMPEnabled = $false }
        } else {
            Add-PrinterPort -Name $portName -PrinterHostAddress '127.0.0.1' -PortNumber $Config.raw_port -SNMP 0
            $createdPort = $true
        }
        if ($current.Queue) {
            Set-Printer -Name $queueName -DriverName $driver.Name -PortName $portName -Shared:$false
        } else {
            Add-Printer -Name $queueName -DriverName $driver.Name -PortName $portName -Shared:$false
            $createdQueue = $true
        }
        $printer = Get-CimInstance Win32_Printer -Filter "Name='LabelizePrinter'"
        if ($printer) { Set-CimInstance -InputObject $printer -Property @{ EnableBIDI = $false } }
    } catch {
        # Only remove resources created by this attempt. A repair must
        # leave an existing registration available even on a failed change.
        if ($createdQueue) { Remove-Printer -Name $queueName }
        if ($createdPort) { Remove-PrinterPort -Name $portName }
        throw
    }
}
