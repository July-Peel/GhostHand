// Windows 原生 Helper 运维 RPC、Chrome 扩展状态检查、RDP 预检/FreeRDP 解锁/会话转移及电源控制实现（对齐 Doc 08 第 4/5/6 节）。

using Microsoft.Win32;
using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Net.Security;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Security.Principal;
using System.Text;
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

    private sealed record RdpLoginOutcome(
        string Code,
        string Stage,
        string Message,
        uint SessionId = 0,
        uint ConsoleSessionId = 0,
        string UserSid = "",
        bool SessionLocked = true,
        bool Transferred = false,
        bool ShellStarted = false);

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
        "browser.launch",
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
        "browser.read",
        "browser.act",
        "browser.eval",
        "shell.exec",
        "device.get_status"
    ];

    /// <summary>
    /// 在活跃交互桌面以当前用户身份拉起日常 Chrome/Edge 浏览器，以便激活已安装的 GhostHand 扩展。
    /// </summary>
    public static object HandleBrowserLaunch(JsonElement data)
    {
        var browser = data.TryGetProperty("browser", out var bProp) && bProp.ValueKind == JsonValueKind.String
            ? (bProp.GetString() ?? "chrome").Trim().ToLowerInvariant()
            : "chrome";
        if (string.IsNullOrEmpty(browser)) browser = "chrome";
        if (browser is "msedge") browser = "edge";
        if (!DesktopCapture.IsDefaultDesktop())
        {
            return FailOutcome("E_DESKTOP_LOCKED", "locked", "Desktop session is locked.");
        }
        try
        {
            return ChromeExtensionInstaller.LaunchUserBrowser(browser);
        }
        catch (CaptureException ex)
        {
            return FailOutcome(ex.Message, "failed", ex.Message);
        }
        catch (Exception ex)
        {
            return FailOutcome("E_BROWSER_LAUNCH_FAILED", "failed", ex.Message);
        }
    }

    /// <summary>
    /// 只读查询本地 Chrome 或 Edge 扩展的安装、注册表项与离线扩展包状态，绝不修改浏览器状态。
    /// </summary>
    public static BrowserExtStatusReport HandleBrowserExtStatus(JsonElement data)
    {
        var browser = data.TryGetProperty("browser", out var bProp) && bProp.ValueKind == JsonValueKind.String
            ? (bProp.GetString() ?? "chrome").Trim().ToLowerInvariant()
            : "chrome";
        if (string.IsNullOrEmpty(browser)) browser = "chrome";
        if (browser is "msedge") browser = "edge";
        if (browser is not ("chrome" or "edge"))
        {
            return new BrowserExtStatusReport
            {
                Browser = browser,
                Error = "unsupported_browser"
            };
        }

        var isEdge = browser == "edge";
        var report = new BrowserExtStatusReport { Browser = browser };
        try
        {
            report.Connected = ChromeBridgeClient.IsAvailableFor(browser);
            // 1. 检查受控目录中的本地扩展包及 manifest.json（不做全盘扫描）。
            var programData = Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData);
            var candidateDirs = new[]
            {
                Path.Combine(programData, "GhostHand", isEdge ? "edge-extension" : "chrome-extension", "1.0.0"),
                Path.Combine(programData, "GhostHand", "browser-ext", browser),
                Path.Combine(AppContext.BaseDirectory, "browser-ext", browser),
                Path.Combine(programData, "GhostHand", isEdge ? "edge-extension" : "chrome-extension"),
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

            // 2. 检查 NativeMessagingHosts 注册表登记状态（Chrome 与 Edge 分属不同注册表路径）。
            var hostKey = isEdge
                ? @"Software\Microsoft\Edge\NativeMessagingHosts\com.ghosthand.nativemessage"
                : @"Software\Google\Chrome\NativeMessagingHosts\com.ghosthand.nativemessage";
            using (var hkcu = Registry.CurrentUser.OpenSubKey(hostKey))
            using (var hklm = Registry.LocalMachine.OpenSubKey(hostKey))
            {
                report.Registered = hkcu is not null || hklm is not null;
            }

            // 3. 检查受控浏览器扩展策略注册表项。
            var extensionsKey = isEdge ? @"Software\Microsoft\Edge\Extensions" : @"Software\Google\Chrome\Extensions";
            using (var extKey = Registry.CurrentUser.OpenSubKey(extensionsKey))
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
            // 4. 检查用户配置目录中的扩展安装记录（对齐 Go `browserInstalled`：Preferences / Secure Preferences）。
            if (!report.Installed)
            {
                var local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
                var userData = isEdge
                    ? Path.Combine(local, "Microsoft", "Edge", "User Data")
                    : Path.Combine(local, "Google", "Chrome", "User Data");
                report.Installed = BrowserProfileHasExtension(userData);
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

    /// <summary>扫描浏览器用户配置目录，判断 GhostHand 扩展是否已安装（只读，容忍单个文件被占用）。</summary>
    private static bool BrowserProfileHasExtension(string userData)
    {
        try
        {
            if (!Directory.Exists(userData)) return false;
            foreach (var profile in Directory.EnumerateDirectories(userData))
            {
                var name = Path.GetFileName(profile);
                if (name != "Default" && !name.StartsWith("Profile ", StringComparison.Ordinal)) continue;
                foreach (var file in new[] { "Preferences", "Secure Preferences" })
                {
                    var path = Path.Combine(profile, file);
                    if (!File.Exists(path)) continue;
                    try
                    {
                        using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite);
                        using var doc = JsonDocument.Parse(stream);
                        if (doc.RootElement.TryGetProperty("extensions", out var extensions) &&
                            extensions.TryGetProperty("settings", out var settings) &&
                            settings.TryGetProperty(ChromeExtensionInstaller.ExtensionId, out var setting) &&
                            setting.ValueKind == JsonValueKind.Object &&
                            ((setting.TryGetProperty("path", out var p) && p.ValueKind == JsonValueKind.String &&
                              !string.IsNullOrEmpty(p.GetString())) ||
                             (setting.TryGetProperty("manifest", out var m) && m.ValueKind == JsonValueKind.Object)))
                        {
                            return true;
                        }
                    }
                    catch (IOException)
                    {
                    }
                    catch (UnauthorizedAccessException)
                    {
                    }
                    catch (JsonException)
                    {
                    }
                }
            }
        }
        catch (Exception)
        {
        }
        return false;
    }

    /// <summary>
    /// 执行 Windows RDP 预检：校验注册表允许状态、TermService 运行状态、防火墙放行规则及控制台会话与用户 SID。
    /// </summary>
    public static RdpPreflightReport HandleRdpPreflight() => HandleRdpPreflight(3389);

    public static RdpPreflightReport HandleRdpPreflight(JsonElement data)
    {
        var port = data.ValueKind == JsonValueKind.Object &&
                   data.TryGetProperty("port", out var portValue) &&
                   portValue.TryGetInt32(out var parsedPort) &&
                   parsedPort is >= 1 and <= 65535
            ? parsedPort
            : 3389;
        return HandleRdpPreflight(port);
    }

    public static RdpPreflightReport HandleRdpPreflight(int port)
    {
        var report = new RdpPreflightReport
        {
            CurrentSessionId = Process.GetCurrentProcess().SessionId,
            ConsoleSessionId = WTSGetActiveConsoleSessionId()
        };
        report.UserSid = report.ConsoleSessionId == 0xFFFFFFFF
            ? string.Empty
            : SessionUserSid(report.ConsoleSessionId);
        report.ServiceMode = report.CurrentSessionId == 0 && WindowsIdentity.GetCurrent().IsSystem;
        report.ServiceCapable = report.ServiceMode;
        report.InteractiveCapable = report.CurrentSessionId > 0 && !string.IsNullOrEmpty(report.UserSid);

        try
        {
            using var versionKey = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
            var edition = Convert.ToString(versionKey?.GetValue("EditionID")) ?? string.Empty;
            report.Supported = edition.Length > 0 &&
                               !edition.StartsWith("core", StringComparison.OrdinalIgnoreCase) &&
                               !edition.StartsWith("starter", StringComparison.OrdinalIgnoreCase);
            using var tsKey = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Terminal Server");
            var denyVal = tsKey?.GetValue("fDenyTSConnections");
            report.RdpEnabled = denyVal is int i && i == 0;
        }
        catch
        {
            report.Supported = false;
            report.RdpEnabled = false;
        }

        report.ServiceRunning = QueryWindowsServiceRunning("TermService");
        report.FirewallOk = port is >= 1 and <= 65535 && QueryRdpFirewallRuleEnabled(port);
        report.NlaRequired = QueryRdpNlaRequired();
        report.BlankPasswordRestricted = QueryBlankPasswordRestricted();
        report.SingleSessionPerUser = QuerySingleSessionPerUser();
        report.PortReachable = port is >= 1 and <= 65535 && ProbeTcpPort(port);
        var freerdpPath = ResolveFreeRdpPath();
        report.ClientAvailable = freerdpPath is not null;
        if (freerdpPath is not null)
        {
            try
            {
                report.ClientSha256 = ComputeFileSha256(freerdpPath);
                report.ClientVersion = QueryFreeRdpVersion(freerdpPath);
                if (report.ClientVersion.Length == 0) report.ClientAvailable = false;
            }
            catch
            {
                report.ClientAvailable = false;
            }
        }
        if (report.PortReachable &&
            TryGetRdpCertificateFingerprint(port, out var fingerprint))
        {
            report.CertificateAvailable = true;
            report.CertificateSha256 = fingerprint;
        }
        report.PreflightOk = report.Supported && report.ServiceMode && report.RdpEnabled &&
                             report.ServiceRunning && report.FirewallOk && report.NlaRequired &&
                             report.BlankPasswordRestricted && report.PortReachable &&
                             report.ClientAvailable && report.CertificateAvailable;
        report.Ok = report.PreflightOk;
        report.Stage = report.PreflightOk ? "preflight_ok" : "preflight_failed";

        if (!report.Supported) report.Error = "E_RDP_NOT_SUPPORTED";
        else if (!report.ServiceMode) report.Error = "E_RDP_NOT_SERVICE_MODE";
        else if (!report.RdpEnabled) report.Error = "E_RDP_DISABLED";
        else if (!report.ServiceRunning) report.Error = "E_RDP_DISABLED";
        else if (!report.FirewallOk) report.Error = "E_RDP_FIREWALL";
        else if (!report.NlaRequired) report.Error = "E_RDP_DISABLED";
        else if (!report.BlankPasswordRestricted) report.Error = "E_RDP_BLANK_PASSWORD_RESTRICTED";
        else if (!report.PortReachable) report.Error = "E_RDP_PORT_CLOSED";
        else if (!report.ClientAvailable) report.Error = "E_RDP_CLIENT_UNAVAILABLE";
        else if (!report.CertificateAvailable) report.Error = "E_RDP_CERTIFICATE";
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
            return FailOutcome("E_TOOL_ARGUMENTS", "failed", "缺少 RDP 操作标识或一次性票据。");
        }
        if (expiresAt > 0 && DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() > expiresAt)
        {
            return FailOutcome("E_RDP_TICKET_EXPIRED", "failed", "RDP 一次性票据已过期。");
        }

        var preflight = HandleRdpPreflight(port);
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
                return FailOutcome("E_RDP_CONNECTION", "preflight_ok", "缺少控制端安全凭据兑换上下文，拒绝继续登录。");
            }

            // 2. 定位并校验受信任的 wfreerdp.exe 摘要（若提供预期 SHA-256 则强制校验）。
            var freerdpPath = ResolveFreeRdpPath();
            if (freerdpPath is null)
            {
                return FailOutcome("E_RDP_CLIENT_UNAVAILABLE", "credential_redeemed", "未找到受信任的 wfreerdp.exe 组件。");
            }
            var actualSha = ComputeFileSha256(freerdpPath);
            if (!actualSha.Equals(preflight.ClientSha256, StringComparison.OrdinalIgnoreCase))
            {
                return FailOutcome("E_RDP_CLIENT_UNAVAILABLE", "credential_redeemed", "FreeRDP 组件在预检后发生变化，已阻断启动。");
            }
            if (data.TryGetProperty("freerdp_sha256", out var shaProp) && shaProp.ValueKind == JsonValueKind.String)
            {
                var expectedSha = (shaProp.GetString() ?? string.Empty).Trim();
                if (!string.IsNullOrEmpty(expectedSha))
                {
                    if (!actualSha.Equals(expectedSha, StringComparison.OrdinalIgnoreCase))
                    {
                        return FailOutcome("E_RDP_CLIENT_UNAVAILABLE", "credential_redeemed", "FreeRDP 二进制摘要校验失败，已阻断启动。");
                    }
                }
            }

            // 3. 使用真实 RDP 登录建立会话，再按凭据 SID 校验并接管活动控制台。
            var execution = await LoginAndTransferRdpAsync(
                freerdpPath, preflight, cred, port, workDir, token);
            if (execution.Code.Length > 0)
            {
                return FailOutcome(execution.Code, execution.Stage, execution.Message);
            }

            return new HelperRpcOutcome
            {
                Ok = true,
                Success = true,
                Code = "ok",
                Stage = "session_attached",
                Message = "Windows RDP 登录、SID 校验与会话接管已完成。",
                Data = new
                {
                    console_session_id = execution.ConsoleSessionId,
                    session_id = execution.SessionId,
                    user_sid = execution.UserSid,
                    session_locked = execution.SessionLocked,
                    session_transferred = execution.Transferred,
                    user_shell_started = execution.ShellStarted,
                    single_session_per_user = preflight.SingleSessionPerUser
                }
            };
        }
        catch (OperationCanceledException)
        {
            return FailOutcome("E_CANCELLED", "cancelled", "RDP 解锁操作已取消或超时。");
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

    private static async Task<RdpLoginOutcome> LoginAndTransferRdpAsync(
        string freerdpPath,
        RdpPreflightReport preflight,
        RdpCredentialPayload credential,
        int port,
        string workDir,
        CancellationToken token)
    {
        var consoleId = WTSGetActiveConsoleSessionId();
        if (consoleId == 0xFFFFFFFF)
        {
            return new RdpLoginOutcome(
                "E_RDP_CONNECTION", "preflight_ok", "当前没有可接管的活动控制台会话。");
        }

        if (!TryQueryWtsSessionString(consoleId, 5, out var consoleUser))
        {
            return new RdpLoginOutcome(
                "E_RDP_CONNECTION", "preflight_ok", "无法查询当前控制台会话的登录用户，已拒绝接管。",
                ConsoleSessionId: consoleId);
        }
        var consoleSid = consoleUser.Length == 0 ? string.Empty : SessionUserSid(consoleId);
        if (consoleUser.Length > 0 && string.IsNullOrWhiteSpace(consoleSid))
        {
            return new RdpLoginOutcome(
                "E_RDP_USER_MISMATCH", "preflight_ok", "无法解析当前控制台登录用户的 SID，已拒绝接管。",
                ConsoleSessionId: consoleId);
        }
        var userSid = ResolveCredentialSid(credential);
        if (string.IsNullOrWhiteSpace(userSid))
        {
            return new RdpLoginOutcome(
                "E_RDP_USER_UNRESOLVED", "login_started", "无法解析 RDP 凭据对应的 Windows SID。",
                ConsoleSessionId: consoleId);
        }
        if (!string.IsNullOrWhiteSpace(consoleSid) &&
            !consoleSid.Equals(userSid, StringComparison.OrdinalIgnoreCase))
        {
            return new RdpLoginOutcome(
                "E_RDP_USER_MISMATCH", "session_attached", "RDP 凭据 SID 与当前控制台登录用户不一致。",
                ConsoleSessionId: consoleId, UserSid: userSid);
        }
        var account = BuildRdpAccount(credential);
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
        psi.Environment["SDL_VIDEODRIVER"] = "dummy";
        psi.Environment["SDL_AUDIODRIVER"] = "dummy";
        psi.ArgumentList.Add($"/v:127.0.0.1:{port}");
        psi.ArgumentList.Add($"/u:{account}");
        psi.ArgumentList.Add("/sec:nla");
        psi.ArgumentList.Add("/cert:deny,fingerprint:sha256:" + preflight.CertificateSha256);
        psi.ArgumentList.Add("/proxy:ignore");
        psi.ArgumentList.Add("/log-level:ERROR");
        psi.ArgumentList.Add("/size:1024x768");
        psi.ArgumentList.Add("/bpp:16");
        psi.ArgumentList.Add("/audio-mode:2");
        psi.ArgumentList.Add("-clipboard");
        psi.ArgumentList.Add("-auto-reconnect");
        if (IsSdlFreeRdp(freerdpPath)) psi.ArgumentList.Add("-sdl-connection-dialog");
        if (credential.Password.Length == 0) psi.ArgumentList.Add("/p");
        else psi.ArgumentList.Add("/from-stdin:force");

        Process? process;
        try
        {
            process = Process.Start(psi);
        }
        catch
        {
            return new RdpLoginOutcome(
                "E_RDP_CLIENT_UNAVAILABLE", "login_started", "无法拉起 FreeRDP 客户端进程。",
                ConsoleSessionId: consoleId, UserSid: userSid);
        }
        if (process is null)
        {
            return new RdpLoginOutcome(
                "E_RDP_CLIENT_UNAVAILABLE", "login_started", "无法拉起 FreeRDP 客户端进程。",
                ConsoleSessionId: consoleId, UserSid: userSid);
        }

        using (process)
        {
            var output = new StringBuilder();
            var outputLock = new object();
            void AppendOutput(object sender, DataReceivedEventArgs args)
            {
                if (args.Data is null) return;
                lock (outputLock)
                {
                    output.AppendLine(args.Data);
                    if (output.Length > 8192) output.Remove(0, output.Length - 4096);
                }
            }
            process.OutputDataReceived += AppendOutput;
            process.ErrorDataReceived += AppendOutput;
            process.BeginOutputReadLine();
            process.BeginErrorReadLine();

            try
            {
                if (credential.Password.Length > 0)
                {
                    await process.StandardInput.WriteLineAsync(credential.Password);
                    await process.StandardInput.FlushAsync(token);
                }
                process.StandardInput.Close();
            }
            catch (Exception ex) when (ex is IOException or ObjectDisposedException)
            {
                return new RdpLoginOutcome(
                    "E_RDP_CLIENT_UNAVAILABLE", "login_started", "无法向 FreeRDP 安全输入凭据。",
                    ConsoleSessionId: consoleId, UserSid: userSid);
            }

            try
            {
                var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(20);
                var sessionId = 0u;
                var transferred = false;
                while (DateTime.UtcNow < deadline)
                {
                    token.ThrowIfCancellationRequested();
                    sessionId = FindActiveRdpSession(
                        userSid, consoleId, consoleSid, preflight.SingleSessionPerUser, out var sessionError);
                    if (sessionError.Length > 0)
                    {
                        var message = sessionError == "E_RDP_ACTIVE_SESSION_EXISTS"
                            ? "同一用户已占用活动控制台会话，拒绝重复登录。"
                            : "检测到冲突的活动 RDP 会话，已拒绝错误接管。";
                        return new RdpLoginOutcome(
                            sessionError, "login_started", message,
                            ConsoleSessionId: consoleId, UserSid: userSid);
                    }
                    if (sessionId != 0)
                    {
                        if (sessionId == consoleId)
                        {
                            transferred = true;
                            break;
                        }
                        if (string.IsNullOrWhiteSpace(consoleSid))
                        {
                            transferred = await TransferRdpSessionAsync(
                                sessionId, consoleId, credential.Password, token);
                            if (!transferred)
                            {
                                return new RdpLoginOutcome(
                                    "E_RDP_TSCON_FAILED", "login_started",
                                    "WTSConnectSession 与 tscon 均未能将会话接管到控制台。",
                                    sessionId, consoleId, userSid);
                            }
                            break;
                        }
                    }
                    if (process.HasExited)
                    {
                        string errorText;
                        lock (outputLock) errorText = output.ToString();
                        return ClassifyRdpClientFailure(
                            errorText, process.ExitCode, consoleId, userSid);
                    }
                    await Task.Delay(200, token);
                }

                if (sessionId == 0 || !transferred)
                {
                    return new RdpLoginOutcome(
                        "E_RDP_TIMEOUT", "login_started", "等待 FreeRDP 登录或会话接管超时。",
                        ConsoleSessionId: consoleId, UserSid: userSid);
                }

                var activeConsole = WTSGetActiveConsoleSessionId();
                if (activeConsole == 0xFFFFFFFF) activeConsole = consoleId;
                var activeSid = SessionUserSid(activeConsole);
                if (!string.IsNullOrWhiteSpace(activeSid) &&
                    !activeSid.Equals(userSid, StringComparison.OrdinalIgnoreCase))
                {
                    return new RdpLoginOutcome(
                        "E_RDP_USER_MISMATCH", "session_attached",
                        "会话接管后的控制台用户与 RDP 凭据 SID 不一致。",
                        activeConsole, consoleId, userSid, SessionIsLocked(activeConsole), transferred);
                }

                var shellStarted = false;
                var locked = SessionIsLocked(activeConsole);
                var unlockDeadline = DateTime.UtcNow + TimeSpan.FromSeconds(6);
                while (locked && DateTime.UtcNow < unlockDeadline)
                {
                    token.ThrowIfCancellationRequested();
                    if (!shellStarted) shellStarted = TryStartUserShell(activeConsole);
                    await Task.Delay(250, token);
                    locked = SessionIsLocked(activeConsole);
                }
                if (locked)
                {
                    return new RdpLoginOutcome(
                        "E_RDP_CONNECTION", "session_transfer", "会话已转移，但控制台仍处于锁屏状态。",
                        activeConsole, consoleId, userSid, true, transferred, shellStarted);
                }
                return new RdpLoginOutcome(
                    "", "session_attached", "Windows RDP 登录、SID 校验与会话接管已完成。",
                    activeConsole, consoleId, userSid, false, transferred, shellStarted);
            }
            finally
            {
                try
                {
                    if (!process.HasExited) process.Kill(entireProcessTree: true);
                }
                catch
                {
                }
            }
        }
    }

    private static RdpLoginOutcome ClassifyRdpClientFailure(
        string output, int exitCode, uint consoleId, string userSid)
    {
        var code = "E_RDP_CONNECTION";
        if (output.Contains("ERRCONNECT_LOGON_FAILURE", StringComparison.OrdinalIgnoreCase) ||
            output.Contains("ERRCONNECT_WRONG_PASSWORD", StringComparison.OrdinalIgnoreCase) ||
            output.Contains("ERRCONNECT_AUTHENTICATION_FAILED", StringComparison.OrdinalIgnoreCase) ||
            output.Contains("STATUS_LOGON_FAILURE", StringComparison.OrdinalIgnoreCase) ||
            exitCode == 131)
        {
            code = "E_RDP_AUTH_FAILED";
        }
        else if (output.Contains("ERRCONNECT_ACCOUNT_", StringComparison.OrdinalIgnoreCase) ||
                 output.Contains("ERRCONNECT_PASSWORD_", StringComparison.OrdinalIgnoreCase) ||
                 output.Contains("ERRCONNECT_CLIENT_REVOKED", StringComparison.OrdinalIgnoreCase))
        {
            code = "E_RDP_ACCOUNT_LOCKED";
        }
        else if (output.Contains("ERRCONNECT_LOGON_TYPE_NOT_GRANTED", StringComparison.OrdinalIgnoreCase) ||
                 output.Contains("ERRCONNECT_ACCESS_DENIED", StringComparison.OrdinalIgnoreCase) ||
                 output.Contains("ERRCONNECT_INSUFFICIENT_PRIVILEGES", StringComparison.OrdinalIgnoreCase))
        {
            code = "E_RDP_ACCESS_DENIED";
        }
        else if (output.Contains("ERRCONNECT_TLS_CONNECT_FAILED", StringComparison.OrdinalIgnoreCase))
        {
            code = "E_RDP_CERTIFICATE";
        }
        return new RdpLoginOutcome(
            code, "login_failed", $"FreeRDP 登录未完成（退出码 {exitCode}）。",
            ConsoleSessionId: consoleId, UserSid: userSid);
    }

    private static string ResolveCredentialSid(RdpCredentialPayload credential)
    {
        var account = BuildRdpAccount(credential);
        var candidates = new List<string> { account };
        if (!account.Contains('\\'))
        {
            candidates.Add(Environment.MachineName + "\\" + credential.Username);
            if (credential.Username.Contains('@'))
                candidates.Add("MicrosoftAccount\\" + credential.Username);
        }
        foreach (var candidate in candidates)
        {
            try
            {
                return (new NTAccount(candidate).Translate(typeof(SecurityIdentifier)) as SecurityIdentifier)?.Value
                       ?? string.Empty;
            }
            catch
            {
            }
        }
        return string.Empty;
    }

    private static string BuildRdpAccount(RdpCredentialPayload credential)
    {
        var username = credential.Username.Trim();
        if (username.Contains('\\') || username.Contains('@')) return username;
        var domain = string.IsNullOrWhiteSpace(credential.Domain) ? "." : credential.Domain.Trim();
        if (domain == ".") domain = Environment.MachineName;
        return domain + "\\" + username;
    }

    private static uint FindActiveRdpSession(
        string userSid,
        uint consoleId,
        string consoleSid,
        bool singleSessionPerUser,
        out string error)
    {
        error = string.Empty;
        var found = 0u;
        foreach (var sessionId in ActiveRdpSessions())
        {
            var sid = SessionUserSid(sessionId);
            if (string.IsNullOrWhiteSpace(sid) ||
                !sid.Equals(userSid, StringComparison.OrdinalIgnoreCase))
            {
                continue;
            }
            if (sessionId == consoleId) return sessionId;
            if (found != 0 && found != sessionId)
            {
                error = "E_BUSY";
                return 0;
            }
            found = sessionId;
        }
        if (found == 0) return 0;
        if (!string.IsNullOrWhiteSpace(consoleSid))
        {
            if (!singleSessionPerUser)
            {
                error = "E_RDP_ACCESS_DENIED";
                return 0;
            }
            // A same-SID user already owns the console. There is no safe
            // second console target to transfer to, so fail deterministically
            // instead of letting the login loop wait until its timeout.
            error = "E_RDP_ACTIVE_SESSION_EXISTS";
            return 0;
        }
        return found;
    }

    private static List<uint> ActiveRdpSessions()
    {
        var result = new List<uint>();
        if (!WTSEnumerateSessionsW(IntPtr.Zero, 0, 1, out var buffer, out var count) ||
            buffer == IntPtr.Zero)
        {
            return result;
        }
        try
        {
            var size = Marshal.SizeOf<WTS_SESSION_INFOW>();
            for (var index = 0; index < count; index++)
            {
                var session = Marshal.PtrToStructure<WTS_SESSION_INFOW>(
                    IntPtr.Add(buffer, index * size));
                if (session.SessionId == 0 || session.State != 0) continue;
                if (QuerySessionProtocol(session.SessionId) == 2) result.Add(session.SessionId);
            }
        }
        finally
        {
            WTSFreeMemory(buffer);
        }
        return result;
    }

    private static ushort QuerySessionProtocol(uint sessionId)
    {
        const int WTSClientProtocolType = 16;
        if (!WTSQuerySessionInformationW(
                IntPtr.Zero, sessionId, WTSClientProtocolType, out var buffer, out var bytes) ||
            buffer == IntPtr.Zero)
        {
            return 0;
        }
        try
        {
            return bytes >= 2 ? (ushort)Marshal.ReadInt16(buffer) : (ushort)0;
        }
        finally
        {
            WTSFreeMemory(buffer);
        }
    }

    private static async Task<bool> TransferRdpSessionAsync(
        uint sessionId, uint consoleId, string password, CancellationToken token)
    {
        try
        {
            if (await Task.Run(
                    () => WTSConnectSessionW(sessionId, consoleId, password, true), token))
            {
                var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(2);
                while (DateTime.UtcNow < deadline)
                {
                    if (WTSGetActiveConsoleSessionId() == sessionId) return true;
                    await Task.Delay(100, token);
                }
            }
        }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch
        {
        }

        var tscon = Path.Combine(Environment.SystemDirectory, "tscon.exe");
        if (!File.Exists(tscon)) return false;
        var psi = new ProcessStartInfo
        {
            FileName = tscon,
            UseShellExecute = false,
            CreateNoWindow = true
        };
        psi.ArgumentList.Add(sessionId.ToString());
        psi.ArgumentList.Add("/dest:console");
        try
        {
            using var process = Process.Start(psi);
            if (process is null) return false;
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
            timeout.CancelAfter(TimeSpan.FromSeconds(10));
            await process.WaitForExitAsync(timeout.Token);
            if (process.ExitCode != 0) return false;
        }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch
        {
            return false;
        }
        var settled = DateTime.UtcNow + TimeSpan.FromSeconds(5);
        while (DateTime.UtcNow < settled)
        {
            if (WTSGetActiveConsoleSessionId() == sessionId) return true;
            await Task.Delay(100, token);
        }
        return false;
    }

    private static bool IsSdlFreeRdp(string path)
    {
        try
        {
            return Encoding.ASCII.GetString(File.ReadAllBytes(path))
                .Contains("sdl-connection-dialog", StringComparison.Ordinal);
        }
        catch
        {
            return false;
        }
    }

    /// <summary>
    /// 执行 Windows 锁屏并返回结构化结果。
    /// </summary>
    public static HelperRpcOutcome HandleRdpLock()
    {
        if (ActiveConsoleLocked() == true)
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
        var called = LockWorkStation();
        var err = Marshal.GetLastWin32Error();
        var deadline = DateTime.UtcNow + TimeSpan.FromMilliseconds(700);
        while (DateTime.UtcNow < deadline)
        {
            if (ActiveConsoleLocked() == true)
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
            Thread.Sleep(100);
        }
        var consoleId = WTSGetActiveConsoleSessionId();
        if (consoleId != 0xFFFFFFFF && TryLockWorkstationInConsole(consoleId))
        {
            deadline = DateTime.UtcNow + TimeSpan.FromSeconds(3);
            while (DateTime.UtcNow < deadline)
            {
                if (ActiveConsoleLocked() == true)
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
                Thread.Sleep(100);
            }
        }
        return FailOutcome(
            "E_RDP_CONNECTION", "lock_failed",
            called
                ? "锁屏指令已发送，但未能确认控制台进入锁定状态。"
                : $"LockWorkStation 调用失败（Win32={err}）。");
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

    private static bool ProbeTcpPort(int port)
    {
        try
        {
            using var client = new TcpClient();
            using var timeout = new CancellationTokenSource(TimeSpan.FromMilliseconds(1500));
            client.ConnectAsync("127.0.0.1", port, timeout.Token).AsTask().GetAwaiter().GetResult();
            return client.Connected;
        }
        catch
        {
            return false;
        }
    }

    private static string QueryFreeRdpVersion(string path)
    {
        try
        {
            var psi = new ProcessStartInfo
            {
                FileName = path,
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true
            };
            psi.ArgumentList.Add("/version");
            using var process = Process.Start(psi);
            if (process is null) return string.Empty;
            var stdout = process.StandardOutput.ReadToEndAsync();
            var stderr = process.StandardError.ReadToEndAsync();
            if (!process.WaitForExit(3000))
            {
                try { process.Kill(entireProcessTree: true); } catch { }
                process.WaitForExit();
            }
            var output = stdout.GetAwaiter().GetResult() + "\n" + stderr.GetAwaiter().GetResult();
            var line = output.Split(['\r', '\n'], StringSplitOptions.RemoveEmptyEntries)
                .Select(value => value.Trim())
                .FirstOrDefault(value => value.Contains("FreeRDP", StringComparison.OrdinalIgnoreCase));
            if (string.IsNullOrWhiteSpace(line)) return string.Empty;
            return line.Length > 200 ? line[..200] : line;
        }
        catch
        {
            return string.Empty;
        }
    }

    private static bool TryGetRdpCertificateFingerprint(int port, out string fingerprint)
    {
        if (TryGetLocalRdpCertificateFingerprint(out fingerprint))
        {
            return true;
        }
        fingerprint = string.Empty;
        try
        {
            using var client = new TcpClient();
            using (var connect = new CancellationTokenSource(TimeSpan.FromMilliseconds(1500)))
            {
                client.ConnectAsync("127.0.0.1", port, connect.Token).AsTask().GetAwaiter().GetResult();
            }
            // `out` parameters cannot be captured by a lambda, so the peer
            // certificate digest is staged in a local and copied afterwards.
            var observed = string.Empty;
            using var stream = new SslStream(
                client.GetStream(),
                false,
                new RemoteCertificateValidationCallback((_, certificate, _, _) =>
                {
                    if (certificate is not null)
                    {
                        observed = Convert.ToHexString(
                            SHA256.HashData(certificate.GetRawCertData())).ToLowerInvariant();
                    }
                    return true;
                }));
            using var timeout = new CancellationTokenSource(TimeSpan.FromMilliseconds(2500));
            try
            {
                stream.AuthenticateAsClientAsync(new SslClientAuthenticationOptions
                {
                    TargetHost = "localhost",
                    EnabledSslProtocols = SslProtocols.Tls12 | SslProtocols.Tls13
                }, timeout.Token).GetAwaiter().GetResult();
            }
            catch (AuthenticationException)
            {
                // NLA/CredSSP may reject the unauthenticated probe after presenting the server certificate.
            }
            catch (OperationCanceledException)
            {
            }
            catch (IOException)
            {
            }
            fingerprint = observed;
            return fingerprint.Length == 64;
        }
        catch
        {
            fingerprint = string.Empty;
            return false;
        }
    }

    /// <summary>
    /// 从本机 RDP 侦听器配置或 Remote Desktop 证书存储读取 TLS 证书 SHA-256 指纹。
    /// </summary>
    private static bool TryGetLocalRdpCertificateFingerprint(out string fingerprint)
    {
        fingerprint = string.Empty;
        try
        {
            var thumbprint = ReadRdpCertificateThumbprint();
            var certificate = thumbprint is null
                ? null
                : FindMachineCertificate("My", thumbprint) ?? FindMachineCertificate("Remote Desktop", thumbprint);
            if (certificate is null)
            {
                using var store = new X509Store("Remote Desktop", StoreLocation.LocalMachine);
                store.Open(OpenFlags.ReadOnly | OpenFlags.OpenExistingOnly);
                var now = DateTime.Now;
                certificate = store.Certificates
                    .Where(candidate => candidate.NotBefore <= now && candidate.NotAfter > now)
                    .OrderByDescending(candidate => candidate.NotAfter)
                    .FirstOrDefault();
                if (certificate is not null)
                {
                    certificate = new X509Certificate2(certificate.RawData);
                }
            }
            if (certificate is null) return false;
            using (certificate)
            {
                var now = DateTime.Now;
                if (certificate.NotBefore > now || certificate.NotAfter <= now) return false;
                fingerprint = Convert.ToHexString(SHA256.HashData(certificate.RawData)).ToLowerInvariant();
            }
            return fingerprint.Length == 64;
        }
        catch
        {
            fingerprint = string.Empty;
            return false;
        }
    }

    private static byte[]? ReadRdpCertificateThumbprint()
    {
        try
        {
            using var key = Registry.LocalMachine.OpenSubKey(
                @"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp");
            return key?.GetValue("SSLCertificateSHA1Hash") switch
            {
                byte[] raw when raw.Length == 20 => raw,
                string text when text.Length == 40 => Convert.FromHexString(text),
                _ => null
            };
        }
        catch
        {
            return null;
        }
    }

    private static X509Certificate2? FindMachineCertificate(string storeName, byte[] thumbprint)
    {
        try
        {
            using var store = new X509Store(storeName, StoreLocation.LocalMachine);
            store.Open(OpenFlags.ReadOnly | OpenFlags.OpenExistingOnly);
            var now = DateTime.Now;
            var found = store.Certificates.Find(
                X509FindType.FindByThumbprint, Convert.ToHexString(thumbprint), false);
            foreach (var candidate in found)
            {
                if (candidate.NotBefore <= now && candidate.NotAfter > now)
                {
                    return new X509Certificate2(candidate.RawData);
                }
            }
            return null;
        }
        catch
        {
            return null;
        }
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
    private static bool QueryRdpFirewallRuleEnabled(int port)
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
            psi.ArgumentList.Add("protocol=TCP");
            psi.ArgumentList.Add("localport=" + port.ToString());
            using var proc = Process.Start(psi);
            if (proc is null) return false;
            var output = proc.StandardOutput.ReadToEnd();
            proc.WaitForExit(4000);
            var enabled = output.Contains("Enabled: Yes", StringComparison.OrdinalIgnoreCase);
            var inbound = output.Contains("Direction: In", StringComparison.OrdinalIgnoreCase);
            var matchesPort = output.Contains(port.ToString(), StringComparison.Ordinal);
            return enabled && inbound && matchesPort;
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

    /// Query the logged-on user SID for a WTS session. Returns an empty string
    /// when the session has no user or the query is unavailable.
    private static bool TryQueryWtsSessionString(uint sessionId, int infoClass, out string value)
    {
        value = string.Empty;
        var ok = WTSQuerySessionInformationW(
            IntPtr.Zero, sessionId, infoClass, out var buffer, out var bytes);
        try
        {
            if (!ok || buffer == IntPtr.Zero) return false;
            if (bytes > 2)
            {
                value = Marshal.PtrToStringUni(buffer) ?? string.Empty;
            }
            return true;
        }
        finally
        {
            if (buffer != IntPtr.Zero) WTSFreeMemory(buffer);
        }
    }

    private static string QueryWtsSessionString(uint sessionId, int infoClass)
    {
        return TryQueryWtsSessionString(sessionId, infoClass, out var value) ? value : string.Empty;
    }

    /// Query the logged-on user SID for a WTS session, including domain accounts.
    private static string SessionUserSid(uint sessionId)
    {
        const int WTSUserName = 5;
        const int WTSDomainName = 7;
        var user = QueryWtsSessionString(sessionId, WTSUserName);
        if (user.Length == 0) return string.Empty;
        var domain = QueryWtsSessionString(sessionId, WTSDomainName);
        try
        {
            var account = new NTAccount(
                string.IsNullOrWhiteSpace(domain) ? Environment.MachineName : domain,
                user);
            return (account.Translate(typeof(SecurityIdentifier)) as SecurityIdentifier)?.Value ?? string.Empty;
        }
        catch
        {
            return string.Empty;
        }
    }

    /// Detect the target WTS session lock state without relying on the helper's
    /// own window station (services run in session 0 and cannot open WinSta0).
    private static bool SessionIsLocked(uint sessionId)
    {
        const int WTSSessionInfoEx = 25;
        var ok = WTSQuerySessionInformationW(
            IntPtr.Zero, sessionId, WTSSessionInfoEx, out var buffer, out var bytes);
        try
        {
            if (ok && buffer != IntPtr.Zero)
            {
                // WTSINFOEXW: Level(4) + 4 bytes alignment padding + SessionId(4) +
                // SessionState(4) + SessionFlags(4). The union holds LARGE_INTEGER
                // members, so it starts on an eight-byte boundary and SessionFlags
                // lands at offset 16.
                // WTS_SESSIONSTATE_LOCK == 0, WTS_SESSIONSTATE_UNLOCK == 1, UNKNOWN == -1.
                if (bytes >= 20 && Marshal.ReadInt32(buffer, 0) == 1)
                {
                    var flags = Marshal.ReadInt32(buffer, 16);
                    if (flags is 0 or 1) return flags == 0;
                }
            }
        }
        finally
        {
            if (buffer != IntPtr.Zero) WTSFreeMemory(buffer);
        }
        if (!ok) return true;
        try
        {
            return !DesktopCapture.IsDefaultDesktop();
        }
        catch
        {
            return true;
        }
    }

    /// 返回活动控制台会话的锁屏状态；没有活动控制台时返回 null。
    internal static bool? ActiveConsoleLocked()
    {
        var sessionId = WTSGetActiveConsoleSessionId();
        if (sessionId == 0xFFFFFFFF) return null;
        return SessionIsLocked(sessionId);
    }

    /// Start the console user's shell through WTSQueryUserToken +
    /// CreateProcessAsUser when the helper runs as SYSTEM. A normal user helper
    /// cannot impersonate another account and therefore returns false.
    private static bool TryStartUserShell(uint sessionId)
    {
        try
        {
            foreach (var existing in Process.GetProcessesByName("explorer"))
            {
                using (existing)
                {
                    try
                    {
                        if (existing.SessionId == (int)sessionId) return true;
                    }
                    catch (InvalidOperationException)
                    {
                    }
                }
            }
            using var identity = WindowsIdentity.GetCurrent();
            if (!identity.IsSystem) return false;
            if (!WTSQueryUserToken(sessionId, out var userToken) || userToken == IntPtr.Zero) return false;
            try
            {
                const uint MAXIMUM_ALLOWED = 0x02000000;
                if (!DuplicateTokenEx(userToken, MAXIMUM_ALLOWED, IntPtr.Zero, 2, 1, out var primary) ||
                    primary == IntPtr.Zero)
                {
                    return false;
                }
                try
                {
                    if (!CreateEnvironmentBlock(out var environment, primary, false))
                    {
                        return false;
                    }
                    try
                    {
                        var startup = new STARTUPINFOW
                        {
                            cb = (uint)Marshal.SizeOf<STARTUPINFOW>(),
                            lpDesktop = "winsta0\\default"
                        };
                        var windows = Environment.GetFolderPath(Environment.SpecialFolder.Windows);
                        var command = new StringBuilder(windows + "\\explorer.exe");
                        const uint CREATE_UNICODE_ENVIRONMENT = 0x00000400;
                        if (!CreateProcessAsUserW(primary, null, command, IntPtr.Zero, IntPtr.Zero,
                                false, CREATE_UNICODE_ENVIRONMENT, environment, windows,
                                ref startup, out var process))
                        {
                            return false;
                        }
                        CloseHandle(process.hThread);
                        CloseHandle(process.hProcess);
                        return true;
                    }
                    finally
                    {
                        DestroyEnvironmentBlock(environment);
                    }
                }
                finally
                {
                    CloseHandle(primary);
                }
            }
            finally
            {
                CloseHandle(userToken);
            }
        }
        catch
        {
            return false;
        }
    }

    private static bool TryLockWorkstationInConsole(uint sessionId)
    {
        try
        {
            using var identity = WindowsIdentity.GetCurrent();
            if (!identity.IsSystem) return false;
            if (!WTSQueryUserToken(sessionId, out var userToken) || userToken == IntPtr.Zero) return false;
            try
            {
                const uint MAXIMUM_ALLOWED = 0x02000000;
                if (!DuplicateTokenEx(userToken, MAXIMUM_ALLOWED, IntPtr.Zero, 2, 1, out var primary) ||
                    primary == IntPtr.Zero)
                {
                    return false;
                }
                try
                {
                    if (!CreateEnvironmentBlock(out var environment, primary, false)) return false;
                    try
                    {
                        var windows = Environment.GetFolderPath(Environment.SpecialFolder.Windows);
                        var executable = Path.Combine(windows, "System32", "rundll32.exe");
                        var startup = new STARTUPINFOW
                        {
                            cb = (uint)Marshal.SizeOf<STARTUPINFOW>(),
                            lpDesktop = "winsta0\\default"
                        };
                        var command = new StringBuilder($"\"{executable}\" user32.dll,LockWorkStation");
                        const uint CREATE_UNICODE_ENVIRONMENT = 0x00000400;
                        if (!CreateProcessAsUserW(primary, executable, command, IntPtr.Zero, IntPtr.Zero,
                                false, CREATE_UNICODE_ENVIRONMENT, environment, windows,
                                ref startup, out var process))
                        {
                            return false;
                        }
                        CloseHandle(process.hThread);
                        CloseHandle(process.hProcess);
                        return true;
                    }
                    finally
                    {
                        DestroyEnvironmentBlock(environment);
                    }
                }
                finally
                {
                    CloseHandle(primary);
                }
            }
            finally
            {
                CloseHandle(userToken);
            }
        }
        catch
        {
            return false;
        }
    }

    [DllImport("kernel32.dll")]
    private static extern uint WTSGetActiveConsoleSessionId();

    [DllImport("wtsapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool WTSQuerySessionInformationW(
        IntPtr server, uint sessionId, int infoClass, out IntPtr buffer, out uint bytesReturned);

    [DllImport("wtsapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool WTSEnumerateSessionsW(
        IntPtr server, uint reserved, uint version, out IntPtr sessionInfo, out uint count);

    [DllImport("wtsapi32.dll")]
    private static extern void WTSFreeMemory(IntPtr memory);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ProcessIdToSessionId(uint processId, out uint sessionId);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool OpenProcessToken(IntPtr process, uint desiredAccess, out IntPtr token);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetTokenInformation(
        IntPtr token, int infoClass, IntPtr info, uint length, out uint returned);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool DuplicateTokenEx(
        IntPtr existing, uint desiredAccess, IntPtr attributes, int impersonationLevel,
        int tokenType, out IntPtr primary);

    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CreateProcessAsUserW(
        IntPtr token, string? application, System.Text.StringBuilder commandLine, IntPtr processAttributes,
        IntPtr threadAttributes, [MarshalAs(UnmanagedType.Bool)] bool inheritHandles,
        uint creationFlags, IntPtr environment, string? currentDirectory,
        ref STARTUPINFOW startup, out PROCESS_INFORMATION process);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr handle);

    [DllImport("wtsapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool WTSQueryUserToken(uint sessionId, out IntPtr token);

    [DllImport("userenv.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CreateEnvironmentBlock(
        out IntPtr environment, IntPtr token, [MarshalAs(UnmanagedType.Bool)] bool inherit);

    [DllImport("userenv.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool DestroyEnvironmentBlock(IntPtr environment);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct STARTUPINFOW
    {
        public uint cb;
        public string? lpReserved;
        public string? lpDesktop;
        public string? lpTitle;
        public uint dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public ushort wShowWindow, cbReserved2;
        public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct PROCESS_INFORMATION
    {
        public IntPtr hProcess, hThread;
        public uint dwProcessId, dwThreadId;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct WTS_SESSION_INFOW
    {
        public uint SessionId;
        public IntPtr WinStationName;
        public int State;
    }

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
