[CmdletBinding()]
param(
    [string]$BinaryPath = "target/release/t5d.exe",
    [int]$StartupTimeoutSeconds = 30
)

# Keep syntax and runtime APIs compatible with Windows PowerShell 5.1 as well as pwsh 7.
Set-StrictMode -Version 1.0
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Net.Http

# Native CreateProcessW with CREATE_NEW_PROCESS_GROUP + inherited stdout/stderr handles,
# plus CTRL_BREAK_EVENT delivery and WaitForSingleObject/GetExitCodeProcess.
# C# 4/5 syntax only and ASCII-only literals so PS5.1 Add-Type CodeDom compiles cleanly.
$nativeChildSource = @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public sealed class T5ChildProcess : IDisposable
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct STARTUPINFO
    {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX;
        public int dwY;
        public int dwXSize;
        public int dwYSize;
        public int dwXCountChars;
        public int dwYCountChars;
        public int dwFillAttribute;
        public int dwFlags;
        public short wShowWindow;
        public short cbReserved2;
        public IntPtr lpReserved2;
        public IntPtr hStdInput;
        public IntPtr hStdOutput;
        public IntPtr hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public int dwProcessId;
        public int dwThreadId;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SECURITY_ATTRIBUTES
    {
        public int nLength;
        public IntPtr lpSecurityDescriptor;
        public int bInheritHandle;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateFile(
        string lpFileName,
        uint dwDesiredAccess,
        uint dwShareMode,
        ref SECURITY_ATTRIBUTES lpSecurityAttributes,
        uint dwCreationDisposition,
        uint dwFlagsAndAttributes,
        IntPtr hTemplateFile);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcess(
        string lpApplicationName,
        StringBuilder lpCommandLine,
        IntPtr lpProcessAttributes,
        IntPtr lpThreadAttributes,
        bool bInheritHandles,
        uint dwCreationFlags,
        IntPtr lpEnvironment,
        string lpCurrentDirectory,
        ref STARTUPINFO lpStartupInfo,
        out PROCESS_INFORMATION lpProcessInformation);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr GetStdHandle(int nStdHandle);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GenerateConsoleCtrlEvent(uint dwCtrlEvent, uint dwProcessGroupId);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr hHandle, uint dwMilliseconds);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(IntPtr hProcess, out uint lpExitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr hObject);

    private const uint GENERIC_WRITE = 0x40000000;
    private const uint FILE_SHARE_READ_WRITE = 0x00000003;
    private const uint CREATE_ALWAYS = 2;
    private const uint FILE_ATTRIBUTE_NORMAL = 0x80;
    private const uint STARTF_USESTDHANDLES = 0x100;
    private const uint CREATE_NEW_PROCESS_GROUP = 0x00000200;
    private const uint CTRL_BREAK_EVENT = 1;
    private const uint WAIT_OBJECT_0 = 0;
    private const uint WAIT_TIMEOUT = 0x102;
    private const int STD_INPUT_HANDLE = -10;
    private static readonly IntPtr INVALID_HANDLE_VALUE = new IntPtr(-1);

    private IntPtr handle;
    private readonly int pid;

    private T5ChildProcess(IntPtr processHandle, int processId)
    {
        this.handle = processHandle;
        this.pid = processId;
    }

    public int Pid
    {
        get { return this.pid; }
    }

    private static IntPtr OpenLogFile(string path)
    {
        SECURITY_ATTRIBUTES sa = new SECURITY_ATTRIBUTES();
        sa.nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES));
        sa.lpSecurityDescriptor = IntPtr.Zero;
        sa.bInheritHandle = 1;
        IntPtr h = CreateFile(path, GENERIC_WRITE, FILE_SHARE_READ_WRITE, ref sa, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
        if (h == INVALID_HANDLE_VALUE)
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateFile failed: " + path);
        }
        return h;
    }

    public static T5ChildProcess Start(string file, string args, string workDir, string stdoutPath, string stderrPath)
    {
        IntPtr hOut = IntPtr.Zero;
        IntPtr hErr = IntPtr.Zero;
        PROCESS_INFORMATION pi = new PROCESS_INFORMATION();
        try
        {
            hOut = OpenLogFile(stdoutPath);
            hErr = OpenLogFile(stderrPath);
            STARTUPINFO si = new STARTUPINFO();
            si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
            si.dwFlags = (int)STARTF_USESTDHANDLES;
            si.hStdInput = GetStdHandle(STD_INPUT_HANDLE);
            si.hStdOutput = hOut;
            si.hStdError = hErr;

            StringBuilder commandLine = new StringBuilder("\"" + file + "\" " + args, 4096);
            bool ok = CreateProcess(
                file,
                commandLine,
                IntPtr.Zero,
                IntPtr.Zero,
                true,
                CREATE_NEW_PROCESS_GROUP,
                IntPtr.Zero,
                workDir,
                ref si,
                out pi);
            if (!ok)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateProcess failed: " + file);
            }

            CloseHandle(pi.hThread);
            pi.hThread = IntPtr.Zero;
            T5ChildProcess child = new T5ChildProcess(pi.hProcess, pi.dwProcessId);
            pi.hProcess = IntPtr.Zero;
            return child;
        }
        finally
        {
            if (hOut != IntPtr.Zero && hOut != INVALID_HANDLE_VALUE) { CloseHandle(hOut); }
            if (hErr != IntPtr.Zero && hErr != INVALID_HANDLE_VALUE) { CloseHandle(hErr); }
            if (pi.hThread != IntPtr.Zero) { CloseHandle(pi.hThread); }
            if (pi.hProcess != IntPtr.Zero) { CloseHandle(pi.hProcess); }
        }
    }

    public void SendCtrlBreak()
    {
        if (!GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, (uint)this.pid))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "GenerateConsoleCtrlEvent failed for group " + this.pid);
        }
    }

    public bool WaitExit(int timeoutMilliseconds)
    {
        uint result = WaitForSingleObject(this.handle, (uint)timeoutMilliseconds);
        if (result == WAIT_OBJECT_0) { return true; }
        if (result == WAIT_TIMEOUT) { return false; }
        throw new Win32Exception(Marshal.GetLastWin32Error(), "WaitForSingleObject failed");
    }

    public int GetExitCode()
    {
        uint exitCode;
        if (!GetExitCodeProcess(this.handle, out exitCode))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "GetExitCodeProcess failed");
        }
        return unchecked((int)exitCode);
    }

    public void Dispose()
    {
        if (this.handle != IntPtr.Zero)
        {
            CloseHandle(this.handle);
            this.handle = IntPtr.Zero;
        }
    }
}
'@
if (-not ('T5ChildProcess' -as [type])) {
    Add-Type -TypeDefinition $nativeChildSource -Language CSharp
}

function Get-FreeTcpPort {
    $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try {
        return [int]$listener.LocalEndpoint.Port
    }
    finally {
        $listener.Stop()
    }
}

function Test-TcpOpen {
    param([string]$HostName, [int]$Port)
    $client = New-Object System.Net.Sockets.TcpClient
    try {
        $async = $client.BeginConnect($HostName, $Port, $null, $null)
        $signaled = $async.AsyncWaitHandle.WaitOne(800, $false)
        if (-not $signaled) {
            return $false
        }
        $client.EndConnect($async)
        return $true
    }
    catch {
        return $false
    }
    finally {
        $client.Close()
    }
}

function Write-SmokeConfig {
    param([string]$ConfigPath, [int]$ProxyPort, [int]$WebPort)
    $toml = @"
listen_host = "127.0.0.1"
listen_port = $ProxyPort
allow_lan = false
egress_interface = "system"
auto_start = true
connect_timeout_ms = 2000
auto_reconnect = false
auto_switch = false
chain_enabled = false
chain_addr = ""
resolve_domain = ""
log_level = "info"
log_file = ""

[web]
enabled = true
listen = "127.0.0.1:$WebPort"
username = "admin"
password_hash = ""
jwt_secret = ""
serve_static = true

[[nodes]]
ip = "127.0.0.1"
port = 1
"@
    # PS5.1 Set-Content -Encoding UTF8 emits a BOM; TOML must be UTF-8 without BOM.
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($ConfigPath, $toml, $utf8NoBom)
}

function Read-SharedText {
    param([string]$FilePath)
    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        return ""
    }
    $stream = $null
    $reader = $null
    try {
        $stream = New-Object System.IO.FileStream($FilePath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
        $reader = New-Object System.IO.StreamReader($stream, [System.Text.Encoding]::UTF8)
        return $reader.ReadToEnd()
    }
    catch {
        return ""
    }
    finally {
        if ($null -ne $reader) {
            $reader.Dispose()
        }
        elseif ($null -ne $stream) {
            $stream.Dispose()
        }
    }
}

function Get-InitialPassword {
    param([string]$OutLog, [string]$ErrLog)
    $text = (Read-SharedText $OutLog) + "`n" + (Read-SharedText $ErrLog)
    $patterns = @(
        '初始密码\s*[:：]\s*(?<pwd>\S+)',
        '(?i)(?:initial|random)\s+password\s*[:=]\s*(?<pwd>\S+)',
        'password=(?<pwd>\S+)'
    )
    foreach ($pattern in $patterns) {
        $match = [regex]::Match($text, $pattern)
        if ($match.Success) {
            return $match.Groups['pwd'].Value
        }
    }
    return ""
}

function Start-Daemon {
    param([string]$BinaryFullPath, [string]$RepoRoot, [string]$ConfigPath, [string]$OutLog, [string]$ErrLog)
    # Pass one pre-quoted string so paths containing spaces survive Start-Process on PS5.1.
    $argLine = '-f "{0}" -log info' -f $ConfigPath
    $process = Start-Process -FilePath $BinaryFullPath -ArgumentList $argLine -WorkingDirectory $RepoRoot `
        -RedirectStandardOutput $OutLog -RedirectStandardError $ErrLog -PassThru
    return $process
}

function Stop-DaemonProcess {
    param($ProcessToStop)
    if ($null -eq $ProcessToStop) {
        return
    }
    try {
        $ProcessToStop.Refresh()
        if (-not $ProcessToStop.HasExited) {
            Stop-Process -Id $ProcessToStop.Id -Force -ErrorAction SilentlyContinue
            $null = $ProcessToStop.WaitForExit(10000)
        }
        $ProcessToStop.Refresh()
        if (-not $ProcessToStop.HasExited) {
            throw "无法停止进程 PID=$($ProcessToStop.Id)"
        }
    }
    catch {
        [Console]::Error.WriteLine("停止子进程警告: " + $_.Exception.Message)
    }
}

function Invoke-Api {
    param(
        [object]$Client,
        [string]$BaseUrl,
        [string]$Method,
        [string]$Path,
        [string]$Token = "",
        [string]$Body = ""
    )
    $httpMethod = $null
    switch ($Method.ToUpperInvariant()) {
        'GET'    { $httpMethod = [System.Net.Http.HttpMethod]::Get; break }
        'POST'   { $httpMethod = [System.Net.Http.HttpMethod]::Post; break }
        'PUT'    { $httpMethod = [System.Net.Http.HttpMethod]::Put; break }
        'PATCH'  { $httpMethod = [System.Net.Http.HttpMethod]::Patch; break }
        'DELETE' { $httpMethod = [System.Net.Http.HttpMethod]::Delete; break }
        default  { throw "不支持的 HTTP 方法: $Method" }
    }

    $url = $BaseUrl + $Path
    $request = New-Object System.Net.Http.HttpRequestMessage -ArgumentList @($httpMethod, $url)
    $response = $null
    try {
        if (-not [string]::IsNullOrWhiteSpace($Token)) {
            $auth = New-Object System.Net.Http.Headers.AuthenticationHeaderValue -ArgumentList @('Bearer', $Token)
            $request.Headers.Authorization = $auth
        }
        if (-not [string]::IsNullOrEmpty($Body)) {
            $content = New-Object System.Net.Http.StringContent -ArgumentList @($Body, [System.Text.Encoding]::UTF8, 'application/json')
            $request.Content = $content
        }

        $response = $Client.SendAsync($request).GetAwaiter().GetResult()
        $bodyText = ""
        $contentType = ""
        if ($null -ne $response.Content) {
            $bodyText = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
            if ($null -ne $response.Content.Headers.ContentType) {
                $contentType = [string]$response.Content.Headers.ContentType.MediaType
            }
        }
        return [pscustomobject]@{
            StatusCode  = [int]$response.StatusCode
            ContentType = $contentType
            Body        = $bodyText
        }
    }
    finally {
        if ($null -ne $response) {
            $response.Dispose()
        }
        $request.Dispose()
    }
}

function Assert-Status {
    param($Response, [int]$Expected, [string]$Label)
    if ($Response.StatusCode -ne $Expected) {
        $snippet = [string]$Response.Body
        if ($snippet.Length -gt 600) {
            $snippet = $snippet.Substring(0, 600)
        }
        throw "$Label 期望 HTTP $Expected，实际 $($Response.StatusCode)：$snippet"
    }
}

function Assert-Problem {
    param($Response, [int]$ExpectedStatus, [string]$ExpectedCode = "")
    Assert-Status $Response $ExpectedStatus "Problem Details"
    if (-not $Response.ContentType.ToLowerInvariant().StartsWith('application/problem+json')) {
        throw "错误响应 Content-Type 不是 application/problem+json：$($Response.ContentType)"
    }
    $problem = $Response.Body | ConvertFrom-Json
    if ([int]$problem.status -ne $ExpectedStatus -or [string]::IsNullOrWhiteSpace([string]$problem.code)) {
        throw "Problem Details 字段不完整：$($Response.Body)"
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedCode) -and [string]$problem.code -ne $ExpectedCode) {
        throw "Problem Details code=$($problem.code)，期望 $ExpectedCode"
    }
}

function Assert-NoForbiddenKeys {
    param($Node)
    if ($null -eq $Node) {
        return
    }
    if ($Node -is [System.Management.Automation.PSCustomObject]) {
        foreach ($prop in $Node.PSObject.Properties) {
            if ($prop.Name -eq 'password_hash' -or $prop.Name -eq 'jwt_secret' -or $prop.Name -eq 't5_auth') {
                throw "配置响应泄露敏感键：$($prop.Name)"
            }
            Assert-NoForbiddenKeys $prop.Value
        }
    }
    elseif ($Node -is [System.Collections.IEnumerable] -and $Node -isnot [string]) {
        foreach ($item in $Node) {
            Assert-NoForbiddenKeys $item
        }
    }
}

if (-not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) {
    throw "找不到 t5d.exe：$BinaryPath（先执行 cargo build --release -p t5-daemon）"
}
$binaryFullPath = (Resolve-Path -LiteralPath $BinaryPath).Path
$repoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent

$tempRoot = $env:RUNNER_TEMP
if ([string]::IsNullOrWhiteSpace($tempRoot)) {
    $tempRoot = [System.IO.Path]::GetTempPath()
}
$workDir = Join-Path $tempRoot ("t5d-smoke-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $workDir -Force | Out-Null
if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_OUTPUT)) {
    $utf8NoBomForOutput = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::AppendAllText($env:GITHUB_OUTPUT, "work_dir=$workDir`n", $utf8NoBomForOutput)
}

$webPort = Get-FreeTcpPort
do { $proxyPort = Get-FreeTcpPort } while ($proxyPort -eq $webPort)
do { $conflictProxyPort = Get-FreeTcpPort } while ($conflictProxyPort -eq $webPort -or $conflictProxyPort -eq $proxyPort)

$baseUrl = "http://127.0.0.1:$webPort"
$configPath = Join-Path $workDir 'config.toml'
Write-SmokeConfig -ConfigPath $configPath -ProxyPort $proxyPort -WebPort $webPort

$mainOut = Join-Path $workDir 'main.stdout.log'
$mainErr = Join-Path $workDir 'main.stderr.log'
$allProcesses = @()
$mainChild = $null
$httpClient = New-Object System.Net.Http.HttpClient
$httpClient.Timeout = [TimeSpan]::FromSeconds(15)
$exitCode = 0
$stoppedMain = $false

try {
    Write-Host "工作目录: $workDir"
    Write-Host "Web 端口: $webPort；SOCKS5 端口: $proxyPort"
    $mainArgs = '-f "{0}" -log info' -f $configPath
    $mainChild = [T5ChildProcess]::Start($binaryFullPath, $mainArgs, $repoRoot, $mainOut, $mainErr)
    Write-Host "t5d.exe 已在独立进程组启动，PID=$($mainChild.Pid)"

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $ready = $false
    while ($sw.Elapsed.TotalSeconds -lt $StartupTimeoutSeconds) {
        if ($mainChild.WaitExit(0)) {
            throw "t5d.exe 在监听就绪前退出，ExitCode=$($mainChild.GetExitCode())"
        }
        $isReady = $false
        try {
            $probe = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/readyz'
            if ($probe.StatusCode -eq 200 -and (Test-TcpOpen '127.0.0.1' $proxyPort)) {
                $isReady = $true
            }
        }
        catch {
            $isReady = $false
        }
        if ($isReady) {
            $ready = $true
            break
        }
        Start-Sleep -Milliseconds 300
    }
    if (-not $ready) {
        throw "t5d.exe 在 $StartupTimeoutSeconds 秒内未就绪"
    }

    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/healthz'
    Assert-Status $r 200 'GET /healthz'
    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/readyz'
    Assert-Status $r 200 'GET /readyz'
    Write-Host "✓ 健康检查与代理端口监听正常"

    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/'
    Assert-Status $r 200 'GET /'
    if ([string]::IsNullOrWhiteSpace($r.Body)) { throw "静态首页为空" }
    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/runtime-config.js'
    Assert-Status $r 200 'GET /runtime-config.js'
    if ([string]::IsNullOrWhiteSpace($r.Body)) { throw "runtime-config.js 为空" }
    Write-Host "✓ 静态资源可访问"

    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/api/v1/status'
    Assert-Problem $r 401

    $initPassword = ""
    $pwdDeadline = [DateTime]::UtcNow.AddSeconds(10)
    while ([DateTime]::UtcNow -lt $pwdDeadline -and [string]::IsNullOrWhiteSpace($initPassword)) {
        $initPassword = Get-InitialPassword -OutLog $mainOut -ErrLog $mainErr
        if ([string]::IsNullOrWhiteSpace($initPassword)) {
            Start-Sleep -Milliseconds 200
        }
    }
    if ([string]::IsNullOrWhiteSpace($initPassword)) {
        throw "未能从启动 stdout/stderr 日志解析初始密码"
    }

    $loginPayload = @{ username = 'admin'; password = $initPassword } | ConvertTo-Json -Compress
    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'POST' -Path '/api/v1/auth/login' -Body $loginPayload
    Assert-Status $r 200 'POST /api/v1/auth/login'
    $login = $r.Body | ConvertFrom-Json
    $token1 = [string]$login.token
    if ([string]::IsNullOrWhiteSpace($token1) -or $login.must_change_password -ne $true) {
        throw "登录响应 token 或 must_change_password 不符合预期"
    }

    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/api/v1/status' -Token $token1
    Assert-Problem $r 403 'password_change_required'

    $newPassword = 'Ci-Win-Smoke-Passw0rd-2026'
    $passwordPayload = @{ new_password = $newPassword } | ConvertTo-Json -Compress
    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'PUT' -Path '/api/v1/auth/password' -Token $token1 -Body $passwordPayload
    Assert-Status $r 200 'PUT /api/v1/auth/password'
    $changed = $r.Body | ConvertFrom-Json
    $token2 = [string]$changed.token
    if ([string]::IsNullOrWhiteSpace($token2) -or $token2 -eq $token1 -or $changed.must_change_password -ne $false) {
        throw "改密未返回有效新 token"
    }

    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/api/v1/status' -Token $token1
    Assert-Problem $r 401
    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/api/v1/status' -Token $token2
    Assert-Status $r 200 '改密后 GET /api/v1/status'
    Write-Host "✓ 登录、强制改密、旧 token 401、新 token 200 验证通过"

    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/api/v1/config' -Token $token2
    Assert-Status $r 200 'GET /api/v1/config'
    if ($r.Body.Contains($newPassword)) { throw "配置响应包含新密码明文" }
    Assert-NoForbiddenKeys ($r.Body | ConvertFrom-Json)

    # Occupy the first instance's Web port with a fresh config whose SOCKS5 port is different.
    # The second instance must fail specifically on Web binding and exit non-zero quickly.
    $conflictDir = Join-Path $workDir 'web-port-conflict'
    New-Item -ItemType Directory -Path $conflictDir -Force | Out-Null
    $conflictConfig = Join-Path $conflictDir 'config.toml'
    Write-SmokeConfig -ConfigPath $conflictConfig -ProxyPort $conflictProxyPort -WebPort $webPort
    $conflictOut = Join-Path $conflictDir 'conflict.stdout.log'
    $conflictErr = Join-Path $conflictDir 'conflict.stderr.log'
    $conflictProc = Start-Daemon -BinaryFullPath $binaryFullPath -RepoRoot $repoRoot -ConfigPath $conflictConfig -OutLog $conflictOut -ErrLog $conflictErr
    $allProcesses += $conflictProc

    $conflictSw = [System.Diagnostics.Stopwatch]::StartNew()
    $exited = $conflictProc.WaitForExit(10000)
    $conflictSw.Stop()
    if (-not $exited) {
        Stop-DaemonProcess $conflictProc
        throw "Web 端口 $webPort 被占用时，第二个 t5d.exe 未在 10 秒内退出"
    }
    $conflictExitCode = $conflictProc.ExitCode
    if ($conflictExitCode -eq 0) {
        throw "Web 端口被占用时第二个 t5d.exe 退出码为 0（期望非零）"
    }
    if ($conflictSw.Elapsed.TotalSeconds -ge 12) {
        throw "Web 端口冲突退出过慢：$($conflictSw.Elapsed.TotalSeconds.ToString('F2')) 秒"
    }
    Write-Host ("✓ Web 端口占用时第二实例快速非零退出（exit={0}，耗时 {1:F2}s）" -f $conflictExitCode, $conflictSw.Elapsed.TotalSeconds)

    $r = Invoke-Api -Client $httpClient -BaseUrl $baseUrl -Method 'GET' -Path '/readyz'
    Assert-Status $r 200 '端口冲突后原实例 GET /readyz'

    # Graceful shutdown: send CTRL_BREAK to the dedicated process group and require exit code 0 within 15s.
    if ($mainChild.WaitExit(0)) {
        throw "主 t5d.exe 在发送 CTRL_BREAK 前已提前退出，ExitCode=$($mainChild.GetExitCode())"
    }
    $mainChild.SendCtrlBreak()
    Write-Host "已发送 CTRL_BREAK 到进程组 PID=$($mainChild.Pid)，等待优雅退出（最多 15 秒）..."
    if (-not $mainChild.WaitExit(15000)) {
        throw "主 t5d.exe 收到 CTRL_BREAK 后 15 秒内未退出"
    }
    $mainExitCode = $mainChild.GetExitCode()
    if ($mainExitCode -ne 0) {
        throw "主 t5d.exe 优雅退出码为 $mainExitCode（期望 0）"
    }
    $stoppedMain = $true
    Write-Host "✓ 主 t5d.exe 收到 CTRL_BREAK 后优雅退出（exit=0）"
    Write-Host "Windows smoke 全部通过"
}
catch {
    $exitCode = 1
    [Console]::Error.WriteLine("SMOKE FAILED: " + $_.Exception.Message)
    [Console]::Error.WriteLine($_.ScriptStackTrace)
}
finally {
    if ($null -ne $mainChild) {
        try {
            if (-not $mainChild.WaitExit(0)) {
                Stop-Process -Id $mainChild.Pid -Force -ErrorAction SilentlyContinue
                $null = $mainChild.WaitExit(10000)
            }
        }
        catch {
            [Console]::Error.WriteLine("清理主进程警告: " + $_.Exception.Message)
        }
        finally {
            $mainChild.Dispose()
        }
    }
    $httpClient.Dispose()
    foreach ($childProcess in $allProcesses) {
        Stop-DaemonProcess $childProcess
    }

    # Redact initial passwords from logs before upload-artifact reads them.
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    $logFiles = Get-ChildItem -LiteralPath $workDir -Recurse -Filter '*.log' -ErrorAction SilentlyContinue
    foreach ($logFile in $logFiles) {
        try {
            $content = Read-SharedText $logFile.FullName
            $content = [regex]::Replace($content, '(初始密码\s*[:：]\s*)\S+', '${1}<redacted>')
            $content = [regex]::Replace($content, '((?:initial|random)\s+password\s*[:=]\s*)\S+', '${1}<redacted>', [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
            $content = [regex]::Replace($content, '(\bpassword=)\S+', '${1}<redacted>')
            [System.IO.File]::WriteAllText($logFile.FullName, $content, $utf8NoBom)
        }
        catch {
            # Never mask the original smoke result with best-effort log cleanup.
        }
    }

    if ($exitCode -ne 0) {
        foreach ($logPath in @($mainOut, $mainErr)) {
            if (Test-Path -LiteralPath $logPath) {
                [Console]::Error.WriteLine("--- $logPath (tail, redacted) ---")
                $tail = Get-Content -LiteralPath $logPath -Tail 60 | Out-String
                $tail = $tail -replace '(初始密码\s*[:：]\s*)\S+', '${1}<redacted>'
                [Console]::Error.WriteLine($tail)
            }
        }
    }
    elseif (-not $stoppedMain) {
        $exitCode = 1
    }

    if (Test-Path -LiteralPath $workDir) {
        Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

exit $exitCode
