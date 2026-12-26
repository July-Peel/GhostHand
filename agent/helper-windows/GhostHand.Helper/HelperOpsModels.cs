// Windows 原生 Helper 运维 RPC、浏览器扩展状态查询与 RDP/FreeRDP 执行结果的数据模型定义（对齐 Doc 08 第 4/5/6 节）。

using System.Text.Json.Serialization;

namespace GhostHand.Helper;

/// <summary>
/// 统一的 Windows Helper 结构化 RPC 响应模型，防止未知方法或异常中断命名管道。
/// </summary>
internal sealed class HelperRpcOutcome
{
    /// <summary>操作是否成功完成当前阶段。</summary>
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    /// <summary>与跨平台契约对齐的成功标志。</summary>
    [JsonPropertyName("success")]
    public bool Success { get; set; }

    /// <summary>稳定机器可读状态或错误码（如 ok / method_not_supported / permission_denied）。</summary>
    [JsonPropertyName("code")]
    public string Code { get; set; } = "ok";

    /// <summary>人类可读状态说明。</summary>
    [JsonPropertyName("message")]
    public string Message { get; set; } = string.Empty;

    /// <summary>执行阶段标识（如 preflight_ok / credential_redeemed / session_attached / locked / failed）。</summary>
    [JsonPropertyName("stage")]
    public string Stage { get; set; } = string.Empty;

    /// <summary>可选的结构化附加数据载荷。</summary>
    [JsonPropertyName("data")]
    public object? Data { get; set; }

    /// <summary>兼容旧 Core 字段的错误文本（成功时为空）。</summary>
    [JsonPropertyName("error")]
    public string Error { get; set; } = string.Empty;
}

/// <summary>
/// Windows RDP 预检结果数据模型（涵盖注册表、TermService、防火墙与当前控制台会话信息）。
/// </summary>
internal sealed class RdpPreflightReport
{
    /// <summary>整体预检是否通过。</summary>
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    /// <summary>显式预检通过标志。</summary>
    [JsonPropertyName("preflight_ok")]
    public bool PreflightOk { get; set; }

    /// <summary>当前阶段标识。</summary>
    [JsonPropertyName("stage")]
    public string Stage { get; set; } = "preflight_ok";

    /// <summary>远程桌面注册表是否允许连接（fDenyTSConnections == 0）。</summary>
    [JsonPropertyName("rdp_enabled")]
    public bool RdpEnabled { get; set; }
    [JsonPropertyName("supported")]
    public bool Supported { get; set; }
    [JsonPropertyName("service_mode")]
    public bool ServiceMode { get; set; }
    [JsonPropertyName("service_capable")]
    public bool ServiceCapable { get; set; }
    [JsonPropertyName("interactive_capable")]
    public bool InteractiveCapable { get; set; }

    /// <summary>TermService 远程桌面服务是否处于运行态。</summary>
    [JsonPropertyName("service_running")]
    public bool ServiceRunning { get; set; }

    /// <summary>Windows 防火墙远程桌面规则是否已放行。</summary>
    [JsonPropertyName("firewall_ok")]
    public bool FirewallOk { get; set; }
    [JsonPropertyName("nla_required")]
    public bool NlaRequired { get; set; }
    [JsonPropertyName("blank_password_restricted")]
    public bool BlankPasswordRestricted { get; set; }
    [JsonPropertyName("single_session_per_user")]
    public bool SingleSessionPerUser { get; set; }
    [JsonPropertyName("port_reachable")]
    public bool PortReachable { get; set; }
    [JsonPropertyName("client_available")]
    public bool ClientAvailable { get; set; }
    [JsonPropertyName("client_version")]
    public string ClientVersion { get; set; } = string.Empty;
    [JsonPropertyName("client_sha256")]
    public string ClientSha256 { get; set; } = string.Empty;
    [JsonPropertyName("certificate_available")]
    public bool CertificateAvailable { get; set; }
    [JsonPropertyName("certificate_sha256")]
    public string CertificateSha256 { get; set; } = string.Empty;

    /// <summary>当前活动物理控制台会话 ID。</summary>
    [JsonPropertyName("console_session_id")]
    public uint ConsoleSessionId { get; set; }

    /// <summary>Helper 进程当前所在会话 ID。</summary>
    [JsonPropertyName("current_session_id")]
    public int CurrentSessionId { get; set; }

    /// <summary>当前桌面用户的 Windows SID。</summary>
    [JsonPropertyName("user_sid")]
    public string UserSid { get; set; } = string.Empty;

    /// <summary>失败时的稳定错误码与摘要。</summary>
    [JsonPropertyName("error")]
    public string Error { get; set; } = string.Empty;
}

/// <summary>
/// Chrome 浏览器扩展只读状态查询结果模型（对齐 gh-protocol BrowserExtensionStatus）。
/// </summary>
internal sealed class BrowserExtStatusReport
{
    /// <summary>目标浏览器类型（chrome 或 edge）。</summary>
    [JsonPropertyName("browser")]
    public string Browser { get; set; } = "chrome";

    /// <summary>检测到的扩展 ID。</summary>
    [JsonPropertyName("extension_id")]
    public string ExtensionId { get; set; } = string.Empty;

    /// <summary>检测到的扩展清单版本号。</summary>
    [JsonPropertyName("version")]
    public string Version { get; set; } = string.Empty;

    /// <summary>扩展桥接是否已建立活跃连接。</summary>
    [JsonPropertyName("connected")]
    public bool Connected { get; set; }

    /// <summary>浏览器扩展是否已在配置文件或策略中安装。</summary>
    [JsonPropertyName("installed")]
    public bool Installed { get; set; }

    /// <summary>NativeMessagingHost 注册表项是否存在。</summary>
    [JsonPropertyName("registered")]
    public bool Registered { get; set; }

    /// <summary>本地打包扩展目录及 manifest.json 是否存在。</summary>
    [JsonPropertyName("bundle_present")]
    public bool BundlePresent { get; set; }

    /// <summary>用于安装幂等检查的兼容标志。</summary>
    [JsonPropertyName("already_installed")]
    public bool AlreadyInstalled { get; set; }

    /// <summary>用于卸载幂等检查的兼容标志。</summary>
    [JsonPropertyName("already_uninstalled")]
    public bool AlreadyUninstalled { get; set; }

    /// <summary>错误信息（正常时为空字符串）。</summary>
    [JsonPropertyName("error")]
    public string Error { get; set; } = string.Empty;
}

/// <summary>
/// 节点凭一次性票据从控制端兑换的临时 RDP 登录凭据模型（仅驻留内存并在使用后立即清理）。
/// </summary>
internal sealed class RdpCredentialPayload
{
    /// <summary>目标 Windows 登录用户名。</summary>
    [JsonPropertyName("username")]
    public string Username { get; set; } = string.Empty;

    /// <summary>可选域或本机名。</summary>
    [JsonPropertyName("domain")]
    public string Domain { get; set; } = string.Empty;
    [JsonPropertyName("user_sid")]
    public string UserSid { get; set; } = string.Empty;

    /// <summary>明文登录密码（严禁记录到任何日志或命令行拼接字符串）。</summary>
    [JsonPropertyName("password")]
    public string Password { get; set; } = string.Empty;

    /// <summary>目标 RDP 服务端口。</summary>
    [JsonPropertyName("rdp_port")]
    public int RdpPort { get; set; } = 3389;
}
