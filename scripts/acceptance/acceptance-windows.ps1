#Requires -Version 5.1
<#
p2p-net Windows 真机验收辅助脚本（Windows 10/11 x64）

先修改下面 "按机器修改" 的两行路径，然后用管理员或普通 PowerShell 运行：

  powershell -ExecutionPolicy Bypass -File .\acceptance-windows.ps1 help
  powershell -ExecutionPolicy Bypass -File .\acceptance-windows.ps1 baseline
  powershell -ExecutionPolicy Bypass -File .\acceptance-windows.ps1 verify-tun

每个命令打印 [PASS]/[FAIL]。失败时退出码为 1。
#>
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [ValidateSet(
        'help', 'baseline', 'verify-tun', 'ping',
        'tcp-client', 'tcp-listen', 'udp-send', 'udp-recv', 'mtu',
        'after-stop', 'crash-engine', 'crash-gui', 'diag',
        'fw-block', 'fw-unblock', 'reset-config'
    )]
    [string]$Step = 'help',

    [string]$Peer = '10.77.0.2',
    [string]$Bind = '10.77.0.1',
    [int]$Port = 12345,
    [string]$ExpectedIp = '10.77.0.1',
    [string]$Zip
)

# ===== 按机器修改 =====
$Install = 'C:\Users\CHANGE-ME\Downloads\p2p-net'
$Data    = 'C:\Users\CHANGE-ME\Downloads\p2p-net-data'
$Ev      = 'C:\p2p-evidence'
# ======================

$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force -Path $Ev | Out-Null

$script:Failed = 0

function Ok([string]$Name, [bool]$Passed, [string]$Detail = '') {
    $tag = if ($Passed) { 'PASS' } else { 'FAIL' }
    if (-not $Passed) { $script:Failed++ }
    Write-Host ("[{0}] {1} {2}" -f $tag, $Name, $Detail)
}

function Info([string]$Message) { Write-Host "[INFO] $Message" }

function Get-Tun {
    Get-NetAdapter -ErrorAction SilentlyContinue |
        Where-Object {
            $_.InterfaceDescription -like '*P2PNet*' -or
            $_.InterfaceDescription -like '*Wintun*'
        } |
        Select-Object -First 1
}

function Save([string]$Name, $Value) {
    $Value | Out-File -FilePath (Join-Path $Ev $Name) -Encoding utf8
}

function Invoke-Baseline {
    $ci = Get-ComputerInfo
    Save 'win-version.txt' ("{0} / version {1} / build {2}" -f $ci.WindowsProductName, $ci.WindowsVersion, $ci.OsBuildNumber)
    Get-Content (Join-Path $Ev 'win-version.txt') | Write-Host

    if (Test-Path (Join-Path $Install 'p2p-net.exe')) {
        Save 'gui-version.txt' (Get-Item (Join-Path $Install 'p2p-net.exe')).VersionInfo.ProductVersion
        Write-Host ("GUI version: " + (Get-Content (Join-Path $Ev 'gui-version.txt')))
    } else {
        Info "GUI not found at $Install\p2p-net.exe (edit \$Install)"
    }
    if (Test-Path (Join-Path $Install 'net-engine.exe')) {
        $engineVersion = & (Join-Path $Install 'net-engine.exe') --version 2>&1
        Save 'engine-version.txt' $engineVersion
        Write-Host ("Engine: " + $engineVersion)
    }

    Save 'adapters-before.txt' (Get-NetAdapter | Select-Object Name, InterfaceDescription, Status, ifIndex | Format-Table -AutoSize | Out-String)
    Save 'route-before.txt'    (Get-NetRoute -AddressFamily IPv4 | Sort-Object DestinationPrefix, InterfaceAlias, NextHop | Format-Table -AutoSize | Out-String)
    Save 'defaultroute-before.txt' (Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' | Sort-Object InterfaceAlias, NextHop | Format-Table -AutoSize | Out-String)
    Save 'dns-before.txt'      (Get-DnsClientServerAddress -AddressFamily IPv4 | Format-Table -AutoSize | Out-String)
    Save 'ipif-before.txt'     (Get-NetIPInterface -AddressFamily IPv4 | Format-Table -AutoSize | Out-String)
    Save 'subif-before.txt'    (netsh interface ipv4 show subinterfaces | Out-String)
    Save 'fw-before.txt'       (netsh advfirewall show allprofiles | Out-String)

    $fwRules = Get-NetFirewallRule -ErrorAction SilentlyContinue |
        Where-Object { $_.DisplayName -like '*net-engine*' -or $_.DisplayName -like '*p2p*' } |
        Select-Object DisplayName, Direction, Action, Enabled
    Save 'fw-rules-before.txt' ($fwRules | Format-Table -AutoSize | Out-String)

    Ok 'baseline captured' $true $Ev
}

function Invoke-VerifyTun {
    $adapter = Get-Tun
    if (-not $adapter) {
        Ok "Wintun adapter ($ExpectedIp)" $false 'not found - did the engine start?'
        return
    }
    Ok 'adapter exists' $true ("name={0} desc={1}" -f $adapter.Name, $adapter.InterfaceDescription)
    Ok 'adapter is up' ($adapter.Status -eq 'Up') ("status=" + $adapter.Status)

    $ips = @(Get-NetIPAddress -InterfaceAlias $adapter.Name -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object { $_.IPAddress -like '10.77.*' })
    $ip = $ips | Where-Object { $_.IPAddress -eq $ExpectedIp } | Select-Object -First 1
    Ok "virtual IP $ExpectedIp" ($null -ne $ip) ("got=" + ($ips.IPAddress -join ','))
    if ($ip) {
        Ok 'DadState Preferred' ([string]$ip.DadState -eq 'Preferred') ("DadState=" + $ip.DadState)
    }

    $routes = @(Get-NetRoute -InterfaceAlias $adapter.Name -AddressFamily IPv4 -ErrorAction SilentlyContinue)
    Ok 'on-link 10.77.0.0/24 route' (@($routes | Where-Object { $_.DestinationPrefix -eq '10.77.0.0/24' }).Count -gt 0)
    Ok 'no default route on tun' (@($routes | Where-Object { $_.DestinationPrefix -eq '0.0.0.0/0' }).Count -eq 0)

    $iface = Get-NetIPInterface -InterfaceAlias $adapter.Name -AddressFamily IPv4
    Ok 'MTU 1160' ($iface.NlMtu -eq 1160) ("NlMtu=" + $iface.NlMtu)

    $dnsServers = @(Get-DnsClientServerAddress -InterfaceAlias $adapter.Name -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        ForEach-Object { $_.ServerAddresses } | Where-Object { $_ })
    Ok 'no DNS on tun' ($dnsServers.Count -eq 0) ("servers=" + ($dnsServers -join ','))

    Save 'tun-adapter.txt' ($adapter | Format-List * | Out-String)
    Save 'tun-ip.txt'      ($ips | Format-List | Out-String)
    Save 'tun-route.txt'   ($routes | Format-Table -AutoSize | Out-String)
    Save 'tun-mtu.txt'     ($iface | Format-List | Out-String)
    Save 'tun-dns.txt'     (Get-DnsClientServerAddress -InterfaceAlias $adapter.Name -AddressFamily IPv4 | Format-List | Out-String)
}

function Invoke-Ping {
    $replies = @(Test-Connection -ComputerName $Peer -Count 10 -ErrorAction SilentlyContinue)
    Ok "ping $Peer x10" ($replies.Count -ge 9) ("replies={0}/10" -f $replies.Count)
}

function Invoke-TcpClient {
    $tnc = Test-NetConnection -ComputerName $Peer -Port $Port -WarningAction SilentlyContinue
    Ok "TCP connect ${Peer}:${Port}" $tnc.TcpTestSucceeded
    try {
        $response = Invoke-WebRequest -Uri "http://${Peer}:${Port}/" -UseBasicParsing -TimeoutSec 10
        Ok 'HTTP GET' ($response.StatusCode -eq 200) ("status=" + $response.StatusCode)
    } catch {
        Ok 'HTTP GET' $false $_.Exception.Message
    }
}

function Invoke-TcpListen {
    $endpoint = [System.Net.IPEndPoint]::new([System.Net.IPAddress]::Parse($Bind), $Port)
    $listener = [System.Net.Sockets.TcpListener]::new($endpoint)
    $listener.Start()
    Info "listening TCP $Bind`:$Port - run on Linux: acceptance-linux.sh tcp-send -Port $Port"
    try {
        $client = $listener.AcceptTcpClient()
        $stream = $client.GetStream()
        $buffer = New-Object byte[] 1024
        $read = $stream.Read($buffer, 0, $buffer.Length)
        $text = [System.Text.Encoding]::ASCII.GetString($buffer, 0, $read)
        Write-Host "received: $text"
        Ok 'TCP receive' ($read -gt 0) ("bytes=" + $read)
        $client.Close()
    } finally {
        $listener.Stop()
    }
}

function Invoke-UdpSend {
    $client = [System.Net.Sockets.UdpClient]::new()
    $bytes = [System.Text.Encoding]::ASCII.GetBytes("hello-udp-from-windows $(Get-Date -Format o)")
    [void]$client.Send($bytes, $bytes.Length, $Peer, $Port)
    $client.Close()
    Ok "UDP send ${Peer}:${Port}" $true ("bytes=" + $bytes.Length)
}

function Invoke-UdpRecv {
    $endpoint = [System.Net.IPEndPoint]::new([System.Net.IPAddress]::Parse($Bind), $Port)
    $client = [System.Net.Sockets.UdpClient]::new($endpoint)
    Info "listening UDP $Bind`:$Port - run on Linux: acceptance-linux.sh udp-send -Port $Port"
    try {
        $remote = [System.Net.IPEndPoint]::new([System.Net.IPAddress]::Any, 0)
        $data = $client.Receive([ref]$remote)
        $text = [System.Text.Encoding]::ASCII.GetString($data)
        Write-Host ("received from {0}:{1}: {2}" -f $remote.Address, $remote.Port, $text)
        Ok 'UDP receive' ($data.Length -gt 0) ("bytes=" + $data.Length)
    } finally {
        $client.Close()
    }
}

function Invoke-Mtu {
    $adapter = Get-Tun
    if (-not $adapter) { Ok 'Wintun adapter' $false 'not found'; return }
    $iface = Get-NetIPInterface -InterfaceAlias $adapter.Name -AddressFamily IPv4
    Ok 'MTU readback 1160' ($iface.NlMtu -eq 1160) ("NlMtu=" + $iface.NlMtu)
    Save 'mtu-subinterfaces.txt' (netsh interface ipv4 show subinterfaces | Out-String)

    ping.exe $Peer -f -l 1100 -n 3 | Out-File "$Ev\mtu-1100.txt" -Encoding utf8
    Ok 'DF ping 1100 bytes passes' ($LASTEXITCODE -eq 0)

    ping.exe $Peer -f -l 1400 -n 1 | Out-File "$Ev\mtu-1400.txt" -Encoding utf8
    Ok 'DF ping 1400 bytes rejected (expected)' ($LASTEXITCODE -ne 0)
}

function Invoke-AfterStop {
    Ok 'Wintun adapter gone' ($null -eq (Get-Tun))
    $routes = @(Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.DestinationPrefix -eq '10.77.0.0/24' })
    Ok '10.77.0.0/24 route gone' ($routes.Count -eq 0)
    $addresses = @(Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -like '10.77.*' })
    Ok '10.77.* address gone' ($addresses.Count -eq 0)
    Ok 'net-engine exited' ($null -eq (Get-Process net-engine -ErrorAction SilentlyContinue))

    Save 'route-after.txt' (Get-NetRoute -AddressFamily IPv4 | Sort-Object DestinationPrefix, InterfaceAlias, NextHop | Format-Table -AutoSize | Out-String)
    Save 'dns-after.txt'   (Get-DnsClientServerAddress -AddressFamily IPv4 | Format-Table -AutoSize | Out-String)
    Save 'defaultroute-after.txt' (Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' | Sort-Object InterfaceAlias, NextHop | Format-Table -AutoSize | Out-String)

    $routeDiff = Compare-Object (Get-Content "$Ev\defaultroute-before.txt") (Get-Content "$Ev\defaultroute-after.txt")
    Ok 'default route unchanged vs baseline' ($null -eq $routeDiff)
    if ($routeDiff) { $routeDiff | Format-Table -AutoSize | Out-String | Write-Host }

    $dnsDiff = Compare-Object (Get-Content "$Ev\dns-before.txt") (Get-Content "$Ev\dns-after.txt")
    Ok 'DNS unchanged vs baseline' ($null -eq $dnsDiff)
    if ($dnsDiff) { $dnsDiff | Format-Table -AutoSize | Out-String | Write-Host }
}

function Invoke-CrashEngine {
    $engine = Get-Process net-engine -ErrorAction SilentlyContinue
    if (-not $engine) { Ok 'engine was running' $false 'net-engine not found'; return }
    Stop-Process -Id $engine.Id -Force
    Info ("killed net-engine pid=" + $engine.Id)
    Start-Sleep -Seconds 3
    Info 'Now check the GUI: it must show 引擎错误 (engine error) and the exit code.'
    Ok 'engine killed' $true
}

function Invoke-CrashGui {
    $gui = Get-Process p2p-net -ErrorAction SilentlyContinue
    if (-not $gui) { Ok 'GUI was running' $false 'p2p-net not found'; return }
    Stop-Process -Id $gui.Id -Force
    Info ("killed p2p-net pid=" + $gui.Id)
    $gone = $false
    for ($i = 0; $i -lt 20; $i++) {
        Start-Sleep -Milliseconds 500
        if (-not (Get-Process net-engine -ErrorAction SilentlyContinue)) { $gone = $true; break }
    }
    Ok 'engine exited after GUI crash' $gone
    Start-Sleep -Seconds 1
    Ok 'adapter gone after GUI crash' ($null -eq (Get-Tun))
}

function Invoke-Diag {
    if (-not $Zip) { Info 'Usage: acceptance-windows.ps1 diag -Zip C:\p2p-evidence\diag.zip'; return }
    if (-not (Test-Path $Zip)) { Ok 'diagnostic zip exists' $false $Zip; return }
    $dest = Join-Path $Ev 'diag'
    if (Test-Path $dest) { Remove-Item $dest -Recurse -Force }
    Expand-Archive -Path $Zip -DestinationPath $dest -Force
    $files = @(Get-ChildItem $dest -Recurse -File)
    Save 'diag-contents.txt' ($files | Select-Object FullName, Length | Format-Table -AutoSize | Out-String)
    $files | Select-Object FullName, Length | Format-Table -AutoSize | Out-String | Write-Host

    $secrets = @($files | Select-String -Pattern 'p2pjoin1:', 'p2pack1:', 'p2pnet1:' -SimpleMatch -ErrorAction SilentlyContinue)
    Ok 'no join/invite credentials in diag' ($secrets.Count -eq 0) ("matches=" + $secrets.Count)

    $ipMatches = @($files | Select-String -Pattern '\b\d{1,3}(\.\d{1,3}){3}\b' -AllMatches -ErrorAction SilentlyContinue |
        ForEach-Object { $_.Matches.Value } | Sort-Object -Unique)
    $other = @($ipMatches | Where-Object {
        $_ -notlike '10.77.*' -and $_ -notlike '127.*' -and $_ -ne '0.0.0.0' -and $_ -notlike '255.*'
    })
    Ok 'no unexpected IPv4' ($other.Count -eq 0) ("review=" + ($other -join ','))
}

function Assert-Admin {
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) { Ok 'administrator' $false 'run PowerShell as Administrator'; return $false }
    return $true
}

function Invoke-FwBlock {
    if (-not (Assert-Admin)) { return }
    $exe = Join-Path $Install 'net-engine.exe'
    if (-not (Test-Path $exe)) { Ok 'net-engine.exe exists' $false $exe; return }
    Remove-NetFirewallRule -DisplayName 'p2pnet-test-block' -ErrorAction SilentlyContinue
    New-NetFirewallRule -DisplayName 'p2pnet-test-block' -Direction Outbound -Program $exe -Protocol UDP -Action Block | Out-Null
    Ok 'outbound UDP block rule created' $true
    Info 'Restart/re-pair; record whether the UI reports NoDirectPath/failure without relay. Then run fw-unblock.'
}

function Invoke-FwUnblock {
    if (-not (Assert-Admin)) { return }
    $rule = Get-NetFirewallRule -DisplayName 'p2pnet-test-block' -ErrorAction SilentlyContinue
    if ($rule) { Remove-NetFirewallRule -DisplayName 'p2pnet-test-block'; Ok 'block rule removed' $true }
    else { Ok 'block rule removed' $true 'rule was not present' }
}

function Invoke-ResetConfig {
    if (Get-Process p2p-net, net-engine -ErrorAction SilentlyContinue) {
        Ok 'app fully stopped' $false 'close the GUI and stop the engine first'
        return
    }
    foreach ($name in @('config.toml', 'reservations.toml')) {
        $path = Join-Path $Data $name
        if (Test-Path $path) { Remove-Item $path -Force; Info "removed $path" }
    }
    Ok 'config reset' $true 'reopen the GUI: it should show 未配置'
}

function Show-Help {
    @'
p2p-net Windows 验收脚本

用法: powershell -ExecutionPolicy Bypass -File .\acceptance-windows.ps1 <步骤> [参数]

阶段一 连接前:
  baseline                 记录系统/路由/DNS/防火墙基线（先改脚本顶部路径）
  verify-tun               启动引擎后检查适配器/地址/路由/MTU/DNS
阶段二 连接中:
  ping [-Peer IP]                          ping 对端 10 次
  tcp-listen [-Bind IP] [-Port N]          Windows 监听，等 Linux tcp-send（先启动本命令）
  tcp-client [-Peer IP] [-Port N]          访问 Linux 的 http-server
  udp-recv  [-Bind IP] [-Port N]           Windows 收 UDP，等 Linux udp-send（先启动）
  udp-send  [-Peer IP] [-Port N]           Windows 发 UDP
  mtu [-Peer IP]                           读回 MTU，1100 应通、1400 应拒绝
阶段三 连接后:
  after-stop                               停止网络后检查清理与默认路由/DNS 不变
  crash-engine                             taskkill /F net-engine.exe，然后看 GUI 报错
  crash-gui                                taskkill /F p2p-net.exe，检查引擎自动退出
  diag -Zip <zip路径>                      检查诊断包内容与脱敏
  fw-block / fw-unblock                    管理员：临时阻断/恢复 UDP（第 21 项）
  reset-config                             切换场景前清空 config.toml/reservations.toml

参数默认值: Peer=10.77.0.2 Bind=10.77.0.1 Port=12345 ExpectedIp=10.77.0.1
默认是场景 A：Windows 创建网络（10.77.0.1），Linux 加入（10.77.0.2）。

场景 B（Linux 创建 10.77.0.1，Windows 加入 10.77.0.2）：
  verify-tun -ExpectedIp 10.77.0.2
  数据面统一加 -Peer 10.77.0.1 -Bind 10.77.0.2
'@ | Write-Host
}

switch ($Step) {
    'help'          { Show-Help }
    'baseline'      { Invoke-Baseline }
    'verify-tun'    { Invoke-VerifyTun }
    'ping'          { Invoke-Ping }
    'tcp-client'    { Invoke-TcpClient }
    'tcp-listen'    { Invoke-TcpListen }
    'udp-send'      { Invoke-UdpSend }
    'udp-recv'      { Invoke-UdpRecv }
    'mtu'           { Invoke-Mtu }
    'after-stop'    { Invoke-AfterStop }
    'crash-engine'  { Invoke-CrashEngine }
    'crash-gui'     { Invoke-CrashGui }
    'diag'          { Invoke-Diag }
    'fw-block'      { Invoke-FwBlock }
    'fw-unblock'    { Invoke-FwUnblock }
    'reset-config'  { Invoke-ResetConfig }
}

if ($script:Failed -gt 0) {
    Write-Host ""
    Write-Host ("{0} check(s) FAILED" -f $script:Failed)
    exit 1
}
Write-Host ""
Write-Host "All checks passed"
exit 0
