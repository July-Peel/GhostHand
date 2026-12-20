// Windows 原生 Helper 运维 RPC、Chrome 扩展状态检查、RDP 预检/FreeRDP 解锁/会话转移及电源控制实现（对齐 Doc 08 第 4/5/6 节）。

using Microsoft.Win32;
using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text.Json;

namespace GhostHand.Helper;

/// <summary>
/// 封装 Windows 平台原生运维、浏览器扩展状态查询与 RDP/WTS 会话控制方法。
/// </summary>
internal static class HelperOpsHandlers
{
    private const uint EsContinuous = 0x80000000;
    private const uint EsSystemRequired = 0x00000001;
    private const uint EsDisplayRequired = 0x00000002;
    private const uint WmSysCommand = 0x0112;
    private const nint ScMonitorPower = 0xF170;
    private const nint HwndBroadcast = 0xFFFF;
    private const uint EwxReboot = 0x00000002;
    private const uint ShtdnReasonMajorApplication = 0x00040000;

    /// <summary>
    /// 声明当前 Windows Helper 真实支持的全部 JSON-RPC 运维与工具方法清单。
    /// </summary>
    public static readonly string[] SupportedRpcMethods =
    [
        "task.overlay",
        "desktop.lock",
        "screen.capture",
        "screen.cancel",
        "mcp.call",
        "audio.play",
        "audio.control",
        "browser.ext_status",
        "browser.ext_manage",
        "browser.ext_install",
        "browser.ext_remove_uia",
        "browser.ext_close_uia",
        "rdp.preflight",
        "rdp.unlock",
        "rdp.lock",
        "helper.restart",
        "device.reboot",
        "device.wake",
        "device.screen_off"
    ];

    /// <summary>
    /// 声明当前 Windows Helper 真实可执行的 MCP 工具名称列表（用于 Core 精准能力上报）。
    /// </summary>
    public static readonly string[] SupportedMcpTools =
    [
        "ui.inspect",
        "screen.observe",
        "ui.click",
        "ui.input_text",
        "ui.press_key",
        "ui.scroll_swipe",
        "ui.wait_for",
        "app.launch",
        "window.list",
        "window.control",
        "clipboard.manage",
        "device.power_screen",
        "terminal.open",
        "browser.ext_manage",
        "browser.tabs",
        "browser.inspect",
        "browser.act",
        "browser.eval"
    ];

    /// <summary>
    /// 只读查询本地 Chrome 扩展的安装、注册表项与离线扩展包状态，绝不修改浏览器状态。
    /// </summary>
    public static BrowserExtStatusReport HandleBrowserExtStatus(JsonElement data)
    {
        var browser = data.TryGetProperty("browser", out var bProp) && bProp.ValueKind == JsonValueKind.String
            ? (bProp.GetString() ?? "chrome").Trim().ToLowerInvariant()
            : "chrome";
        if (!string.IsNullOrEmpty(browser) && browser != "chrome")
        {
            return new BrowserExtStatusReport
            {
                Browser = browser,
                Error = "unsupported_browser"
            };
        }

        var report = new BrowserExtStatusReport { Browser = "chrome" };
        try
        {
            report.Connected = ChromeBridgeClient.IsAvailable();
            // 1. 检查受控目录中的本地扩展包及 manifest.json（不做全盘扫描）。
            var programData = Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData);
            var candidateDirs = new[]
            {
                Path.Combine(programData, "GhostHand", "browser-ext", "chrome"),
                Path.Combine(AppContext.BaseDirectory, "browser-ext", "chrome")
            };
            foreach (var dir in candidateDirs)
            {
                var manifestPath = Path.Combine(dir, "manifest.json");
                if (File.Exists(manifestPath))
                {
                    report.BundlePresent = true;
                    using var doc = JsonDocument.Parse(File.ReadAllText(manifestPath));
                    if (doc.RootElement.TryGetProperty("version", out var v) && v.ValueKind == JsonValueKind.String)
                    {
                        report.Version = v.GetString() ?? string.Empty;
                    }
                    break;
                }
            }

            // 2. 检查 NativeMessagingHosts 注册表登记状态。
            using (var hkcu = Registry.CurrentUser.OpenSubKey(@"Software\Google\Chrome\NativeMessagingHosts\com.ghosthand.nativemessage"))
            using (var hklm = Registry.LocalMachine.OpenSubKey(@"Software\Google\Chrome\NativeMessagingHosts\com.ghosthand.nativemessage"))
            {
                report.Registered = hkcu is not null || hklm is not null;
            }

            // 3. 检查受控 Chrome 扩展策略注册表项或当前用户默认配置目录。
            using (var extKey = Registry.CurrentUser.OpenSubKey(@"Software\Google\Chrome\Extensions"))
            {
                if (extKey is not null)
                {
                    foreach (var sub in extKey.GetSubKeyNames())
                    {
                        using var subKey = extKey.OpenSubKey(sub);
                        var pathVal = subKey?.GetValue("path") as string ?? string.Empty;
                        if (pathVal.Contains("GhostHand", StringComparison.OrdinalIgnoreCase))
                        {
                            report.Installed = true;
                            report.ExtensionId = sub;
                            if (string.IsNullOrEmpty(report.Version) && subKey?.GetValue("version") is string regVer)
                            {
                                report.Version = regVer;
                            }
                            break;
                        }
                    }
                }
            }

            report.AlreadyInstalled = report.Installed || report.Connected;
            report.AlreadyUninstalled = !(report.Installed || report.Registered || report.BundlePresent || report.Connected);
        }
        catch (Exception ex)
        {
            report.Error = $"ext_status_error: {ex.Message}";
        }
        return report;
    }

    /// <summary>
    /// 执行 Windows RDP 预检：校验注册表允许状态、TermService 运行状态、防火墙放行规则及控制台会话与用户 SID。
    /// </summary>
    public static RdpPreflightReport HandleRdpPreflight()
    {
        var report = new RdpPreflightReport
        {
            CurrentSessionId = Process.GetCurrentProcess().SessionId,
            ConsoleSessionId = WTSGetActiveConsoleSessionId(),
            UserSid = WindowsIdentity.GetCurrent().User?.Value ?? string.Empty
        };

        try
        {
            using var tsKey = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Terminal Server");
            var denyVal = tsKey?.GetValue("fDenyTSConnections");
            report.RdpEnabled = denyVal is int i && i == 0;
        }
        catch
        {
            report.RdpEnabled = false;
        }

        report.ServiceRunning = QueryWindowsServiceRunning("TermService");
        report.FirewallOk = QueryRdpFirewallRuleEnabled();
        report.NlaRequired = QueryRdpNlaRequired();
        report.BlankPasswordRestricted = QueryBlankPasswordRestricted();
        report.SingleSessionPerUser = QuerySingleSessionPerUser();
        report.PreflightOk = report.RdpEnabled && report.ServiceRunning && report.FirewallOk && report.NlaRequired && report.BlankPasswordRestricted;
        report.Ok = report.PreflightOk;
        report.Stage = report.PreflightOk ? "preflight_ok" : "preflight_failed";

        if (!report.RdpEnabled)
        {
            report.Error = "rdp_policy_disabled";
        }
        else if (!report.ServiceRunning)
        {
            report.Error = "termservice_not_running";
        }
        else if (!report.FirewallOk)
        {
            report.Error = "firewall_blocked";
        }
        else if (!report.NlaRequired) report.Error = "nla_disabled";
        else if (!report.BlankPasswordRestricted) report.Error = "blank_password_policy_unsafe";
        return report;
    }

    /// <summary>
    /// 执行 Windows RDP 解锁流程：校验有效期、兑换一次性凭据、校验 FreeRDP 摘要、隔离参数数组启动并尝试 WTS 会话转移，结束后彻底清理临时文件与凭据。
    /// </summary>
    public static async Task<HelperRpcOutcome> HandleRdpUnlockAsync(JsonElement data, CancellationToken token)
    {
        var opId = data.TryGetProperty("operation_id", out var opProp) ? opProp.GetString() ?? string.Empty : string.Empty;
        var ticket = data.TryGetProperty("ticket", out var tkProp) ? tkProp.GetString() ?? string.Empty : string.Empty;
        var expiresAt = data.TryGetProperty("expires_at", out var expProp) && expProp.TryGetInt64(out var expMs) ? expMs : 0L;
        var port = data.TryGetProperty("port", out var portProp) && portProp.TryGetInt32(out var pVal) && pVal > 0 ? pVal : 3389;

        if (string.IsNullOrWhiteSpace(opId) || string.IsNullOrWhiteSpace(ticket))
        {
            return FailOutcome("invalid_arguments", "failed", "缺少 RDP 操作标识或一次性票据。");
        }
        if (expiresAt > 0 && DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() > expiresAt)
        {
            return FailOutcome("E_RDP_TICKET_EXPIRED", "failed", "RDP 一次性票据已过期。");
        }

        var preflight = HandleRdpPreflight();
        if (!preflight.PreflightOk)
        {
            return FailOutcome(preflight.Error, "preflight_failed", $"RDP 环境预检未通过：{preflight.Error}");
        }

        var workDir = Path.Combine(Path.GetTempPath(), $"gh-rdp-{opId}");
        RdpCredentialPayload? cred = null;
        try
        {
            Directory.CreateDirectory(workDir);

            // 1. 若传入控制端兑换上下文则通过 HTTPS 单次换取凭据；否则回退检查是否已由安全通道注入。
            var serverUrl = data.TryGetProperty("server_url", out var sProp) ? sProp.GetString() ?? string.Empty : string.Empty;
            var deviceId = data.TryGetProperty("device_id", out var dProp) ? dProp.GetString() ?? string.Empty : string.Empty;
            var deviceToken = data.TryGetProperty("device_token", out var dtProp) ? dtProp.GetString() ?? string.Empty : string.Empty;

            if (!string.IsNullOrWhiteSpace(serverUrl) && !string.IsNullOrWhiteSpace(deviceId) && !string.IsNullOrWhiteSpace(deviceToken))
            {
                cred = await RedeemOneTimeCredentialAsync(serverUrl, opId, deviceId, deviceToken, ticket, token);
                if (cred is null || string.IsNullOrWhiteSpace(cred.Username))
                {
                    return FailOutcome("E_RDP_TICKET_EXPIRED", "credential_failed", "一次性 RDP 凭据兑换失败或已失效。");
                }
                if (cred.RdpPort > 0)
                {
                    port = cred.RdpPort;
                }
            }
            else
            {
                return FailOutcome("credential_context_missing", "preflight_ok", "缺少控制端安全凭据兑换上下文，拒绝继续登录。");
            }

            // 2. 定位并校验受信任的 wfreerdp.exe 摘要（若提供预期 SHA-256 则强制校验）。
            var freerdpPath = ResolveFreeRdpPath();
            if (freerdpPath is null)
            {
                return FailOutcome("freerdp_not_installed", "credential_redeemed", "未找到受信任的 wfreerdp.exe 组件。");
            }
            if (data.TryGetProperty("freerdp_sha256", out var shaProp) && shaProp.ValueKind == JsonValueKind.String)
            {
                var expectedSha = (shaProp.GetString() ?? string.Empty).Trim();
                if (!string.IsNullOrEmpty(expectedSha))
                {
                    var actualSha = ComputeFileSha256(freerdpPath);
                    if (!actualSha.Equals(expectedSha, StringComparison.OrdinalIgnoreCase))
                    {
                        return FailOutcome("freerdp_sha256_mismatch", "credential_redeemed", "FreeRDP 二进制摘要校验失败，已阻断启动。");
                    }
                }
            }

            // 3. 使用 ArgumentList 隔离传参启动 FreeRDP（禁止命令行字符串拼接，避免凭据注入与日志外泄）。
            var psi = new ProcessStartInfo
            {
                FileName = freerdpPath,
                WorkingDirectory = workDir,
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardInput = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true
            };
            psi.ArgumentList.Add($"/v:127.0.0.1:{port}");
            psi.ArgumentList.Add($"/u:{cred.Username}");
            if (!string.IsNullOrWhiteSpace(cred.Domain))
            {
                psi.ArgumentList.Add($"/d:{cred.Domain}");
            }
            psi.ArgumentList.Add("/from-stdin");
            psi.ArgumentList.Add("/cert:ignore");
            psi.ArgumentList.Add("+auth-only");

            using var proc = Process.Start(psi);
            if (proc is null)
            {
                return FailOutcome("freerdp_spawn_failed", "login_started", "无法拉起 FreeRDP 客户端进程。");
            }
            await proc.StandardInput.WriteLineAsync(cred.Password);
            await proc.StandardInput.FlushAsync();
            proc.StandardInput.Close();

            using var loginTimeout = CancellationTokenSource.CreateLinkedTokenSource(token);
            loginTimeout.CancelAfter(TimeSpan.FromSeconds(25));
            await proc.WaitForExitAsync(loginTimeout.Token);

            if (proc.ExitCode != 0)
            {
                var errText = await proc.StandardError.ReadToEndAsync();
                var isAuth = errText.Contains("LOGON", StringComparison.OrdinalIgnoreCase) ||
                             errText.Contains("CREDENTIAL", StringComparison.OrdinalIgnoreCase) ||
                             proc.ExitCode == 131;
                return FailOutcome(isAuth ? "auth_failed" : "login_failed", "failed",
                    isAuth ? "Windows RDP 凭据认证失败。" : $"FreeRDP 登录未完成（退出码 {proc.ExitCode}）。");
            }

            // 4. 校验目标控制台会话与用户 SID，需要时执行 WTSConnectSessionW 会话转移。
            var currentSid = WindowsIdentity.GetCurrent().User?.Value ?? string.Empty;
            if (!string.IsNullOrWhiteSpace(cred.UserSid) && !string.Equals(cred.UserSid, currentSid, StringComparison.OrdinalIgnoreCase))
            {
                return FailOutcome("E_RDP_USER_MISMATCH", "session_attached", "RDP 凭据 SID 与当前桌面用户不一致。");
            }
            var consoleId = WTSGetActiveConsoleSessionId();
            var selfSession = (uint)Process.GetCurrentProcess().SessionId;
            if (consoleId != 0xFFFFFFFF && selfSession != consoleId)
            {
                var transferred = WTSConnectSessionW(selfSession, consoleId, cred.Password, true);
                if (!transferred)
                {
                    var winErr = Marshal.GetLastWin32Error();
                    return FailOutcome("session_transfer_failed", "login_started",
                        $"WTSConnectSession 会话转移失败（Win32={winErr}）。");
                }
            }

            return new HelperRpcOutcome
            {
                Ok = true,
                Success = true,
                Code = "ok",
                Stage = "session_attached",
                Message = "Windows RDP 登录与会话接管已完成。",
                Data = new { console_session_id = consoleId, session_id = selfSession, user_sid = currentSid }
            };
        }
        catch (OperationCanceledException)
        {
            return FailOutcome("cancelled", "cancelled", "RDP 解锁操作已取消或超时。");
        }
        catch (Exception ex)
        {
            return FailOutcome("rdp_unlock_failed", "failed", ex.Message);
        }
        finally
        {
            if (cred is not null)
            {
                cred.Password = string.Empty;
            }
            try
            {
                if (Directory.Exists(workDir))
                {
                    Directory.Delete(workDir, recursive: true);
                }
            }
            catch
            {
                // 清理临时目录失败不覆盖主结果。
            }
        }
    }

    /// <summary>
    /// 执行 Windows 锁屏并返回结构化结果。
    /// </summary>
    public static HelperRpcOutcome HandleRdpLock()
    {
        if (LockWorkStation())
        {
            return new HelperRpcOutcome
            {
                Ok = true,
                Success = true,
                Code = "ok",
                Stage = "locked",
                Message = "工作站已锁定。"
            };
        }
        var err = Marshal.GetLastWin32Error();
        return FailOutcome("lock_failed", "failed", $"LockWorkStation 调用失败（Win32={err}）。");
    }

    /// <summary>
    /// 受理 Helper 优雅重启：先返回确认结果，再异步退出当前 Helper 进程由拉起器重建。
    /// </summary>
    public static HelperRpcOutcome HandleHelperRestart(JsonElement data, Action scheduleExit)
    {
        var opId = data.TryGetProperty("operation_id", out var op) ? op.GetString() ?? string.Empty : string.Empty;
        _ = Task.Run(async () =>
        {
            await Task.Delay(200);
            scheduleExit();
        });
        return new HelperRpcOutcome
        {
            Ok = true,
            Success = true,
            Code = "accepted",
            Stage = "restarting",
            Message = "Helper 已受理重启指令，正在优雅退出。",
            Data = new { operation_id = opId }
        };
    }

    /// <summary>
    /// 执行 Windows 原生设备重启（要求具备关机特权，缺少权限时返回结构化 permission_denied）。
    /// </summary>
    public static HelperRpcOutcome HandleDeviceReboot(JsonElement data)
    {
        var opId = data.TryGetProperty("operation_id", out var op) ? op.GetString() ?? string.Empty : string.Empty;
        if (!ExitWindowsEx(EwxReboot, ShtdnReasonMajorApplication))
        {
            var err = Marshal.GetLastWin32Error();
            var code = err == 1314 || err == 5 ? "permission_denied" : "reboot_failed";
            return FailOutcome(code, "failed", $"系统重启调用被拒绝或失败（Win32={err}）。");
        }
        return new HelperRpcOutcome
        {
            Ok = true,
            Success = true,
            Code = "accepted",
            Stage = "rebooting",
            Message = "已向 Windows 发起系统重启。",
            Data = new { operation_id = opId }
        };
    }

    /// <summary>
    /// 唤醒 Windows 显示器与系统会话状态。
    /// </summary>
    public static HelperRpcOutcome HandleDeviceWake()
    {
        var prev = SetThreadExecutionState(EsSystemRequired | EsDisplayRequired);
        if (prev == 0)
        {
            return FailOutcome("wake_failed", "failed", "SetThreadExecutionState 唤醒失败。");
        }
        return new HelperRpcOutcome
        {
            Ok = true,
            Success = true,
            Code = "ok",
            Stage = "awake",
            Message = "已触发系统与屏幕唤醒。"
        };
    }

    /// <summary>
    /// 关闭 Windows 显示器电源（不伪造锁屏）。
    /// </summary>
    public static HelperRpcOutcome HandleDeviceScreenOff()
    {
        if (!PostMessageW(HwndBroadcast, WmSysCommand, ScMonitorPower, 2))
        {
            var err = Marshal.GetLastWin32Error();
            return FailOutcome("screen_off_failed", "failed", $"熄屏消息发送失败（Win32={err}）。");
        }
        return new HelperRpcOutcome
        {
            Ok = true,
            Success = true,
            Code = "ok",
            Stage = "screen_off",
            Message = "已发送显示器熄屏指令。"
        };
    }

    /// <summary>
    /// 构造统一的失败响应对象。
    /// </summary>
    public static HelperRpcOutcome FailOutcome(string code, string stage, string message) => new()
    {
        Ok = false,
        Success = false,
        Code = code,
        Stage = stage,
        Message = message,
        Error = code
    };

    /// <summary>
    /// 向控制端单次兑换 RDP 凭据（仅接受 HTTPS 或本机回环地址）。
    /// </summary>
    private static async Task<RdpCredentialPayload?> RedeemOneTimeCredentialAsync(
        string serverUrl, string opId, string deviceId, string deviceToken, string ticket, CancellationToken token)
    {
        var baseUrl = serverUrl.TrimEnd('/');
        if (!baseUrl.StartsWith("https://", StringComparison.OrdinalIgnoreCase) &&
            !baseUrl.StartsWith("http://127.0.0.1", StringComparison.OrdinalIgnoreCase))
        {
            return null;
        }
        using var handler = new HttpClientHandler { AllowAutoRedirect = false };
        using var client = new HttpClient(handler) { Timeout = TimeSpan.FromSeconds(10) };
        using var req = new HttpRequestMessage(HttpMethod.Post, $"{baseUrl}/api/agent/rdp/{opId}/credential");
        req.Headers.Add("X-GhostHand-Device", deviceId);
        req.Headers.Add("X-GhostHand-Token", deviceToken);
        req.Headers.Authorization = new AuthenticationHeaderValue("Bearer", ticket);

        using var resp = await client.SendAsync(req, token);
        if (!resp.IsSuccessStatusCode)
        {
            return null;
        }
        var body = await resp.Content.ReadAsStringAsync(token);
        return JsonSerializer.Deserialize<RdpCredentialPayload>(body);
    }

    /// <summary>
    /// 仅从受信任安装目录解析 `wfreerdp.exe` 路径。
    /// </summary>
    private static string? ResolveFreeRdpPath()
    {
        var programData = Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData);
        var candidates = new[]
        {
            Path.Combine(programData, "GhostHand", "bin", "wfreerdp.exe"),
            Path.Combine(AppContext.BaseDirectory, "wfreerdp.exe")
        };
        return candidates.FirstOrDefault(File.Exists);
    }

    /// <summary>
    /// 计算本地二进制文件的 SHA-256 十六进制小写摘要。
    /// </summary>
    private static string ComputeFileSha256(string path)
    {
        using var fs = File.OpenRead(path);
        var hash = SHA256.HashData(fs);
        return Convert.ToHexString(hash).ToLowerInvariant();
    }

    /// <summary>
    /// 通过 `sc.exe query` 检查目标 Windows 服务是否处于 RUNNING 状态。
    /// </summary>
    private static bool QueryWindowsServiceRunning(string serviceName)
    {
        try
        {
            var psi = new ProcessStartInfo("sc.exe")
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardOutput = true
            };
            psi.ArgumentList.Add("query");
            psi.ArgumentList.Add(serviceName);
            using var proc = Process.Start(psi);
            if (proc is null) return false;
            var output = proc.StandardOutput.ReadToEnd();
            proc.WaitForExit(3000);
            return output.Contains("RUNNING", StringComparison.OrdinalIgnoreCase);
        }
        catch
        {
            return false;
        }
    }

    /// <summary>
    /// 通过 Windows 防火墙注册表或规则状态检查是否放行 3389/RDP。
    /// </summary>
    private static bool QueryRdpFirewallRuleEnabled()
    {
        try
        {
            var psi = new ProcessStartInfo("netsh.exe")
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardOutput = true
            };
            psi.ArgumentList.Add("advfirewall");
            psi.ArgumentList.Add("firewall");
            psi.ArgumentList.Add("show");
            psi.ArgumentList.Add("rule");
            psi.ArgumentList.Add("name=all");
            psi.ArgumentList.Add("dir=in");
            using var proc = Process.Start(psi);
            if (proc is null) return false;
            var output = proc.StandardOutput.ReadToEnd();
            proc.WaitForExit(4000);
            var enabled = output.Contains("Enabled: Yes", StringComparison.OrdinalIgnoreCase);
            var inbound = output.Contains("Direction: In", StringComparison.OrdinalIgnoreCase);
            var port = output.Contains("LocalPort: 3389", StringComparison.OrdinalIgnoreCase) || output.Contains("3389", StringComparison.OrdinalIgnoreCase);
            return enabled && inbound && port;
        }
        catch
        {
            return false;
        }
    }

    private static bool QueryRdpNlaRequired()
    {
        try
        {
            using var key = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp");
            return Convert.ToInt32(key?.GetValue("UserAuthentication") ?? 0) == 1;
        }
        catch { return false; }
    }

    private static bool QueryBlankPasswordRestricted()
    {
        try
        {
            using var key = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Lsa");
            return Convert.ToInt32(key?.GetValue("LimitBlankPasswordUse") ?? 1) != 0;
        }
        catch { return false; }
    }

    private static bool QuerySingleSessionPerUser()
    {
        try
        {
            using var key = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Terminal Server");
            return Convert.ToInt32(key?.GetValue("fSingleSessionPerUser") ?? 1) != 0;
        }
        catch { return true; }
    }

    [DllImport("kernel32.dll")]
    private static extern uint WTSGetActiveConsoleSessionId();

    [DllImport("wtsapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool WTSConnectSessionW(uint logonId, uint targetLogonId, string password, [MarshalAs(UnmanagedType.Bool)] bool wait);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool LockWorkStation();

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ExitWindowsEx(uint flags, uint reason);

    [DllImport("kernel32.dll")]
    private static extern uint SetThreadExecutionState(uint flags);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool PostMessageW(nint hwnd, uint msg, nint wParam, nint lParam);
}
