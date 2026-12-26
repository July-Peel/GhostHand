using System.Collections.Concurrent;
using System.Globalization;
using System.IO;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Net.WebSockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace GhostHand.Helper;

/// 基于 Chrome DevTools Protocol 的受控浏览器桥接（对齐 Go 1.0 扩展桥的 browser.tabs/inspect/act/eval 语义）。
/// 当扩展原生消息通道不可用时，Helper 启动独立的受控浏览器（独立 user-data-dir + 9222 端口）并通过 CDP 执行。
/// 每个标签页以不可伪造的 target 句柄寻址；页面动作结果绑定到导航代（performance.timeOrigin），
/// 元素句柄（data-gh-id）在所属文档内有效，跨 frame 的句柄由 frame_id 隔离。
internal static class ChromeBridgeClient
{
    private const int DefaultDebugPort = 9222;
    private static volatile int _activeDebugPort = DefaultDebugPort;
    private const int MaxResultBytes = 256 * 1024;
    private static readonly HttpClient Http = new(new SocketsHttpHandler { UseProxy = false }) { Timeout = TimeSpan.FromSeconds(3) };
    private static readonly TimeSpan CallTimeout = TimeSpan.FromSeconds(58);
    private static readonly ConcurrentDictionary<string, CachedResponse> Responses = new(StringComparer.Ordinal);
    private static readonly ConcurrentDictionary<string, InFlightResponse> InFlight = new(StringComparer.Ordinal);
    private static readonly ConcurrentDictionary<int, ElementBinding> Elements = new();
    private static readonly ConcurrentDictionary<int, int> SelectedFrames = new();

    private sealed record CachedResponse(string Fingerprint, string Payload, long ExpiresAt);
    private sealed record InFlightResponse(string Fingerprint, Task<CachedResponse> Completion);
    private sealed record BridgeOwner(int ProcessId, long StartTicks, string Browser, int Port = DefaultDebugPort);
    private sealed record ElementBinding(string Target, string Url, long NavigationGeneration, string Selector, long ExpiresAt);
    private sealed record PageSnapshot(string Url, long NavigationGeneration);
    private sealed record TabSelection(string Endpoint, JsonElement Tab, string Handle);
    private sealed record FrameNode(int FrameId, int ParentFrameId, string Url, string DocumentId, string CdpId);

    /// 返回当前受控浏览器活跃的回环 DevTools 调试地址。
    private static string ActiveDebugEndpoint() => $"http://127.0.0.1:{_activeDebugPort}";

    /// 优先使用指定端口或默认 9222，被其他进程占用时向操作系统动态申请空闲回环端口。
    private static int AllocateFreeLoopbackPort()
    {
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        return ((IPEndPoint)listener.LocalEndpoint).Port;
    }

    /// 检查给定浏览器已登记的受控实例是否仍存活并返回其调试端口。
    private static bool TryGetAliveOwnerPort(string browser, out int port)
    {
        port = DefaultDebugPort;
        try
        {
            var path = OwnerPath(browser);
            if (!File.Exists(path)) return false;
            var owner = JsonSerializer.Deserialize<BridgeOwner>(File.ReadAllText(path));
            if (owner is null || owner.Browser != browser) return false;
            using var process = System.Diagnostics.Process.GetProcessById(owner.ProcessId);
            if (process.HasExited || process.StartTime.ToUniversalTime().Ticks != owner.StartTicks)
                return false;
            port = owner.Port is >= 1024 and <= 65535 ? owner.Port : DefaultDebugPort;
            return true;
        }
        catch
        {
            return false;
        }
    }

    public static bool IsAvailable()
    {
        foreach (var candidate in new[] { "chrome", "edge" })
        {
            if (TryGetAliveOwnerPort(candidate, out var port))
            {
                var version = ProbeVersionAsync(port, CancellationToken.None).GetAwaiter().GetResult();
                if (version is not null && ProductMatches(candidate, version.Value))
                {
                    _activeDebugPort = port;
                    return true;
                }
            }
        }
        return false;
    }

    /// <summary>判断指定浏览器的受控实例是否正在运行并已由本 Helper 接管。</summary>
    public static bool IsAvailableFor(string browser)
    {
        var canonical = NormalizeBrowser(browser);
        if (!TryGetAliveOwnerPort(canonical, out var port)) return false;
        using var cts = new CancellationTokenSource(TimeSpan.FromMilliseconds(1500));
        try
        {
            var version = ProbeVersionAsync(port, cts.Token).GetAwaiter().GetResult();
            if (version is not null && ProductMatches(canonical, version.Value))
            {
                _activeDebugPort = port;
                return true;
            }
        }
        catch (OperationCanceledException)
        {
        }
        return false;
    }

    /// 启动独立的受控浏览器（独立 user-data-dir 与回环 DevTools 端口），9222 冲突时自动切换空闲回环端口，不触碰用户正常浏览器会话。
    public static async Task<bool> EnsureControlledBrowserAsync(string browser, CancellationToken token)
    {
        var canonical = NormalizeBrowser(browser);
        if (TryGetAliveOwnerPort(canonical, out var existingPort))
        {
            var alive = await ProbeVersionAsync(existingPort, token);
            if (alive is not null && ProductMatches(canonical, alive.Value))
            {
                _activeDebugPort = existingPort;
                return true;
            }
        }
        var targetPort = DefaultDebugPort;
        var occupied = await ProbeVersionAsync(DefaultDebugPort, token);
        if (occupied is not null)
        {
            if (ProductMatches(canonical, occupied.Value) && OwnerIsAlive(canonical))
            {
                _activeDebugPort = DefaultDebugPort;
                return true;
            }
            // 默认 9222 端口被其他非本 Helper 进程占用时，动态分配独立回环端口避免冲突。
            targetPort = AllocateFreeLoopbackPort();
        }
        var executable = ChromeExtensionInstaller.FindExecutableForBridge(canonical);
        if (executable is null) throw new CaptureException("E_BROWSER_NOT_INSTALLED");
        var profile = ControlledProfile(canonical);
        Directory.CreateDirectory(profile);
        var psi = new System.Diagnostics.ProcessStartInfo(executable)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            WorkingDirectory = Path.GetDirectoryName(executable) ?? profile
        };
        foreach (var arg in new[]
                 {
                     "--remote-debugging-address=127.0.0.1",
                     $"--remote-debugging-port={targetPort}",
                     $"--user-data-dir={profile}",
                     "--no-first-run",
                     "--no-default-browser-check",
                     "--disable-background-networking",
                     "--disable-component-update",
                     "about:blank"
                 })
        {
            psi.ArgumentList.Add(arg);
        }
        using var process = System.Diagnostics.Process.Start(psi)
            ?? throw new CaptureException("E_BROWSER_LAUNCH_FAILED");
        try
        {
            var owner = new BridgeOwner(process.Id, process.StartTime.ToUniversalTime().Ticks, canonical, targetPort);
            await File.WriteAllTextAsync(OwnerPath(canonical), JsonSerializer.Serialize(owner), token);
            var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(15);
            while (DateTime.UtcNow < deadline)
            {
                token.ThrowIfCancellationRequested();
                var version = await ProbeVersionAsync(targetPort, token);
                if (version is not null)
                {
                    if (!ProductMatches(canonical, version.Value))
                        throw new CaptureException("E_BROWSER_ENDPOINT_CONFLICT");
                    _activeDebugPort = targetPort;
                    return true;
                }
                if (process.HasExited) throw new CaptureException("E_BROWSER_LAUNCH_FAILED");
                await Task.Delay(250, token);
            }
            throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        }
        catch
        {
            try
            {
                if (!process.HasExited) process.Kill(entireProcessTree: true);
            }
            catch
            {
            }
            try { File.Delete(OwnerPath(canonical)); } catch { }
            throw;
        }
    }

    public static async Task<object> ExecuteAsync(string name, JsonElement args, bool approved, CancellationToken token)
    {
        // Go `browserNeedsApproval`：仅 browser.eval 与 cookie 读写（含 steps 内）需要独立审批。
        if (!approved && IsMutatingRequest(name, args))
            throw new CaptureException("E_CONFIRM_REQUIRED");
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
        // Go `executeBrowserTool`：整个浏览器调用统一 58s 超时（页面内 wait 的 timeout_ms 由动作自身遵守）。
        timeout.CancelAfter(CallTimeout);
        var requestId = String(args, "request_id").Trim();
        var fingerprint = Fingerprint(name, args, approved);
        if (requestId.Length > 0)
        {
            if (requestId.Length > 128 || !requestId.All(ch => char.IsAsciiLetterOrDigit(ch) || ch is '-' or '_'))
                throw new CaptureException("E_TOOL_ARGUMENTS");
            if (Responses.TryGetValue(requestId, out var prior))
            {
                if (prior.ExpiresAt >= Environment.TickCount64)
                {
                    if (prior.Fingerprint != fingerprint)
                        throw new CaptureException("E_REQUEST_ID_CONFLICT");
                    return JsonSerializer.Deserialize<JsonElement>(prior.Payload).Clone();
                }
                Responses.TryRemove(requestId, out _);
            }
            var completion = new TaskCompletionSource<CachedResponse>(TaskCreationOptions.RunContinuationsAsynchronously);
            var candidate = new InFlightResponse(fingerprint, completion.Task);
            var active = InFlight.GetOrAdd(requestId, candidate);
            if (!ReferenceEquals(active, candidate))
            {
                if (active.Fingerprint != fingerprint)
                    throw new CaptureException("E_REQUEST_ID_CONFLICT");
                var shared = await active.Completion.WaitAsync(timeout.Token);
                if (shared.Fingerprint != fingerprint)
                    throw new CaptureException("E_REQUEST_ID_CONFLICT");
                return JsonSerializer.Deserialize<JsonElement>(shared.Payload).Clone();
            }
            try
            {
                var response = await ExecuteUncachedAsync(name, args, approved, timeout.Token);
                var cached = new CachedResponse(
                    fingerprint,
                    JsonSerializer.Serialize(response),
                    Environment.TickCount64 + 120_000);
                Responses[requestId] = cached;
                completion.TrySetResult(cached);
                return response;
            }
            catch (Exception ex)
            {
                completion.TrySetException(ex);
                _ = completion.Task.ContinueWith(
                    item => _ = item.Exception,
                    CancellationToken.None,
                    TaskContinuationOptions.OnlyOnFaulted | TaskContinuationOptions.ExecuteSynchronously,
                    TaskScheduler.Default);
                throw;
            }
            finally
            {
                if (InFlight.TryGetValue(requestId, out var current) && ReferenceEquals(current, candidate))
                    InFlight.TryRemove(requestId, out _);
            }
        }
        return await ExecuteUncachedAsync(name, args, approved, timeout.Token);
    }

    private static async Task<object> ExecuteUncachedAsync(
        string name, JsonElement args, bool approved, CancellationToken token)
    {
        var browser = NormalizeBrowser(String(args, "browser"));
        await EnsureControlledBrowserAsync(browser, token);
        var result = name switch
        {
            "browser.tabs" => await TabsAsync(args, token),
            "browser.inspect" => await InspectAsync(args, token),
            "browser.act" => await ActAsync(args, approved, token),
            "browser.eval" => await EvalAsync(args, approved, token),
            _ => throw new CaptureException("E_CAP_UNSUPPORTED")
        };
        // Go `executeBrowserTool`：非截图动作结果超过 256KiB 时拒绝（截图走 7MiB 上限）。
        var isScreenshot = name == "browser.act" && String(args, "action") is "screenshot_tab" or "screenshot_element";
        if (!isScreenshot && result is not null)
        {
            var size = Encoding.UTF8.GetByteCount(JsonSerializer.Serialize(result));
            if (size > MaxResultBytes - 19000) throw new CaptureException("浏览器结果超出大小上限，请缩小提取范围");
        }
        // Helper JSON-RPC result 统一为 Go `captureReply` 同形的 `{data: ...}` 封装（错误以 `{error}` 返回）。
        return new { data = result };
    }

    /// 判定一次浏览器调用是否需要独立审批（Go `browserNeedsApproval`）。
    private static bool IsMutatingRequest(string name, JsonElement args)
    {
        if (name == "browser.eval") return true;
        if (name != "browser.act") return false;
        var action = String(args, "action");
        if (action is "cookie_get" or "cookie_set") return true;
        if (args.TryGetProperty("steps", out var steps) && steps.ValueKind == JsonValueKind.Array)
        {
            foreach (var step in steps.EnumerateArray())
            {
                var stepAction = String(step, "action");
                if (stepAction is "cookie_get" or "cookie_set") return true;
            }
        }
        return false;
    }

    private static async Task<object> TabsAsync(JsonElement args, CancellationToken token, bool inBatch = false)
    {
        var tabs = await ListTabsAsync(token);
        var action = String(args, "action");
        if (action.Length == 0) action = "list";
        switch (action)
        {
            case "list":
            {
                // Go `Chrome.ListTabs` 直接 `chrome.tabs.query({})` 返回全部标签页的完整 tabInfo（含 index），
                // title_contains/url_contains/index 等过滤条件只用于定位目标标签页，不过滤 list 结果。
                return tabs.Select(SanitizeTab).ToArray();
            }
            case "activate":
            {
                var selection = await ResolveTargetForTabAsync(args, token);
                var targetId = selection.Tab.GetProperty("id").GetString() ?? "";
                using var response = await Http.GetAsync(
                    ActiveDebugEndpoint() + "/json/activate/" + Uri.EscapeDataString(targetId), token);
                if (!response.IsSuccessStatusCode) throw new CaptureException("E_BROWSER_TAB_NOT_FOUND");
                return SanitizeTab(selection.Tab);
            }
            case "open":
            {
                var url = String(args, "url");
                if (url.Length == 0) url = "about:blank";
                if (!IsAllowedTabUrl(url))
                    throw new CaptureException("E_TOOL_ARGUMENTS");
                // Go `openInNewTab = args.new_tab ?? (code === "Chrome.OpenUrl" && !inBatch && args.tab_id === undefined)`：
                // 显式 new_tab 优先；否则只有非批处理且未指定 tab_id 时才默认新开标签页。
                var hasExplicitNewTab = args.TryGetProperty("new_tab", out var openNewTab) &&
                    openNewTab.ValueKind is JsonValueKind.True or JsonValueKind.False;
                var openInNewTab = hasExplicitNewTab
                    ? openNewTab.GetBoolean()
                    : !inBatch && !args.TryGetProperty("tab_id", out _);
                if (!openInNewTab)
                {
                    var openSelection = await ResolveTargetForTabAsync(args, token);
                    var openTabId = TabId(openSelection.Tab);
                    var openPage = await SnapshotAsync(openSelection.Endpoint, token);
                    await NavigateAndWaitAsync(
                        openSelection.Endpoint, url, openPage, Bool(args, "wait_complete", true), token);
                    SelectedFrames.TryRemove(openTabId, out _);
                    return await RefreshSanitizedTabAsync(openSelection.Tab, token);
                }
                var (_, opened) = await OpenTabAsync(url, token);
                if (Bool(args, "wait_complete", true))
                {
                    var openedEndpoint = opened.TryGetProperty("webSocketDebuggerUrl", out var ws) && ws.ValueKind == JsonValueKind.String
                        ? ws.GetString()!
                        : "";
                    if (openedEndpoint.Length > 0)
                    {
                        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(10);
                        while (DateTime.UtcNow < deadline)
                        {
                            token.ThrowIfCancellationRequested();
                            try
                            {
                                var snap = await SnapshotAsync(openedEndpoint, token);
                                if (url == "about:blank" || snap.Url == url || snap.Url.StartsWith(url, StringComparison.Ordinal))
                                    break;
                            }
                            catch (CaptureException) { }
                            await Task.Delay(100, token);
                        }
                    }
                }
                SelectedFrames.TryRemove(TabId(opened), out _);
                return await RefreshSanitizedTabAsync(opened, token);
            }
            case "close":
            {
                var selection = await ResolveTargetForTabAsync(args, token);
                var targetId = selection.Tab.GetProperty("id").GetString() ?? "";
                using var response = await Http.GetAsync(
                    ActiveDebugEndpoint() + "/json/close/" + Uri.EscapeDataString(targetId), token);
                if (!response.IsSuccessStatusCode) throw new CaptureException("E_BROWSER_TAB_NOT_FOUND");
                SelectedFrames.TryRemove(TabId(selection.Tab), out _);
                return new { closed = TabId(selection.Tab) };
            }
            case "reload":
            case "back":
            case "forward":
            {
                var selection = await ResolveTargetForTabAsync(args, token);
                var method = action switch
                {
                    "reload" => "Page.reload",
                    "back" => "Page.goBack",
                    _ => "Page.goForward"
                };
                var page = await SnapshotAsync(selection.Endpoint, token);
                var result = await SendCdpAsync(selection.Endpoint, method, null, token);
                await WaitForNavigationGenerationAsync(selection.Endpoint, page, Bool(args, "wait_complete", true), token);
                SelectedFrames.TryRemove(TabId(selection.Tab), out _);
                return await RefreshSanitizedTabAsync(selection.Tab, token);
            }
            case "navigate":
            {
                var url = String(args, "url");
                if (!IsAllowedTabUrl(url))
                    throw new CaptureException("E_TOOL_ARGUMENTS");
                var hasExplicitNewTab = args.TryGetProperty("new_tab", out var navigateNewTab) &&
                    navigateNewTab.ValueKind is JsonValueKind.True or JsonValueKind.False;
                var navigateInNewTab = hasExplicitNewTab
                    ? navigateNewTab.GetBoolean()
                    : !inBatch && !args.TryGetProperty("tab_id", out _);
                if (navigateInNewTab)
                {
                    var (_, newTab) = await OpenTabAsync(url, token);
                    if (Bool(args, "wait_complete", true))
                    {
                        var newEndpoint = newTab.TryGetProperty("webSocketDebuggerUrl", out var nws) &&
                            nws.ValueKind == JsonValueKind.String ? nws.GetString() ?? "" : "";
                        if (newEndpoint.Length > 0)
                        {
                            var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(10);
                            while (DateTime.UtcNow < deadline)
                            {
                                token.ThrowIfCancellationRequested();
                                try
                                {
                                    var snap = await SnapshotAsync(newEndpoint, token);
                                    if (snap.Url == url || snap.Url.StartsWith(url, StringComparison.Ordinal)) break;
                                }
                                catch (CaptureException) { }
                                await Task.Delay(100, token);
                            }
                        }
                    }
                    SelectedFrames.TryRemove(TabId(newTab), out _);
                    return await RefreshSanitizedTabAsync(newTab, token);
                }
                var selection = await ResolveTargetForTabAsync(args, token);
                var page = await SnapshotAsync(selection.Endpoint, token);
                await NavigateAndWaitAsync(
                    selection.Endpoint, url, page, Bool(args, "wait_complete", true), token);
                SelectedFrames.TryRemove(TabId(selection.Tab), out _);
                return await RefreshSanitizedTabAsync(selection.Tab, token);
            }
            default:
                throw new CaptureException("E_TOOL_ARGUMENTS");
        }
    }

    /// 导航完成后重新查询标签页元数据；Go 扩展在提交/加载完成后返回最新的 tabInfo。
    private static async Task<object> RefreshSanitizedTabAsync(JsonElement previous, CancellationToken token)
    {
        var id = TabId(previous);
        var tabs = await ListTabsAsync(token);
        var current = tabs.FirstOrDefault(tab => TabId(tab) == id);
        if (current.ValueKind != JsonValueKind.Object)
            throw new CaptureException("E_BROWSER_TAB_NOT_FOUND");
        return SanitizeTab(current);
    }

    private static async Task<(string Endpoint, JsonElement Tab)> OpenTabAsync(string url, CancellationToken token)
    {
        using var response = await Http.PutAsync(
            ActiveDebugEndpoint() + "/json/new?" + Uri.EscapeDataString(url), null, token);
        if (!response.IsSuccessStatusCode) throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        using var document = JsonDocument.Parse(await response.Content.ReadAsStringAsync(token));
        var tab = document.RootElement.Clone();
        if (!tab.TryGetProperty("webSocketDebuggerUrl", out var ws) || ws.ValueKind != JsonValueKind.String)
            throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        return (ws.GetString()!, tab);
    }

    /// 可导航/打开的地址（Go `validBrowserURL`/`checkedUrl`）：http/https 或 file，禁止凭据。
    private static bool IsAllowedTabUrl(string url)
    {
        if (url == "about:blank") return true;
        if (url.Length > 4096) return false;
        if (!Uri.TryCreate(url, UriKind.Absolute, out var parsed)) return false;
        if (!string.IsNullOrEmpty(parsed.UserInfo)) return false;
        return parsed.Scheme switch
        {
            "http" or "https" => parsed.Host.Length > 0,
            "file" => string.IsNullOrEmpty(parsed.Host) && parsed.AbsolutePath.StartsWith('/'),
            _ => false
        };
    }

    /// Go `checkedUrl(raw, file)`：浏览器脚本与截图使用严格校验，不把 about:blank 当作可执行页面。
    private static bool IsCheckedUrl(string url, bool allowFile = true)
    {
        if (url.Length > 4096 || !Uri.TryCreate(url, UriKind.Absolute, out var parsed) ||
            !string.IsNullOrEmpty(parsed.UserInfo))
            return false;
        return parsed.Scheme switch
        {
            "http" or "https" => parsed.Host.Length > 0,
            "file" when allowFile => string.IsNullOrEmpty(parsed.Host) && parsed.AbsolutePath.StartsWith('/'),
            _ => false
        };
    }

    private static bool IsNavigableHttpUrl(string url) =>
        url.Length <= 4096 &&
        Uri.TryCreate(url, UriKind.Absolute, out var parsed) &&
        parsed.Scheme is "http" or "https" &&
        parsed.Host.Length > 0 &&
        string.IsNullOrEmpty(parsed.UserInfo);

    private static async Task<JsonElement[]> ListTabsAsync(CancellationToken token)
    {
        using var response = await Http.GetAsync(ActiveDebugEndpoint() + "/json/list", token);
        if (!response.IsSuccessStatusCode) throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        using var document = JsonDocument.Parse(await response.Content.ReadAsStringAsync(token));
        return document.RootElement.EnumerateArray()
            .Where(t => t.TryGetProperty("type", out var type) && type.GetString() == "page")
            .Select(t => t.Clone())
            .ToArray();
    }

    private static object SanitizeTab(JsonElement tab)
    {
        var rawTitle = tab.TryGetProperty("title", out var title) ? title.GetString() ?? "" : "";
        if (rawTitle.Length > 512) rawTitle = rawTitle[..512];
        var rawUrl = tab.TryGetProperty("url", out var url) ? url.GetString() ?? "" : "";
        var targetId = tab.TryGetProperty("id", out var id) ? id.GetString() ?? "" : "";
        return new
        {
            tab_id = TabId(tab),
            window_id = tab.TryGetProperty("windowId", out var win) && win.TryGetInt32(out var windowId) ? windowId : 0,
            index = tab.TryGetProperty("index", out var idx) && idx.TryGetInt32(out var tabIndex) ? tabIndex : 0,
            title = rawTitle,
            url = SanitizeUrl(rawUrl),
            active = tab.TryGetProperty("active", out var active) && active.ValueKind == JsonValueKind.True,
            status = tab.TryGetProperty("loading", out var loading) && loading.ValueKind == JsonValueKind.True ? "loading" : "complete",
            target = TargetHandle(targetId)
        };
    }

    private static string SanitizeUrl(string raw)
    {
        if (raw.Length > 4096) raw = raw[..4096];
        if (!Uri.TryCreate(raw, UriKind.Absolute, out var uri)) return raw;
        var builder = new UriBuilder(uri);
        var userInfoChanged = false;
        if (!string.IsNullOrEmpty(uri.UserInfo))
        {
            builder.UserName = string.Empty;
            builder.Password = string.Empty;
            userInfoChanged = true;
        }
        var queryChanged = false;
        var query = string.Join("&", uri.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries).Select(part =>
        {
            var split = part.Split('=', 2);
            var key = Uri.UnescapeDataString(split[0]);
            if (!IsSensitiveUrlKey(key)) return part;
            queryChanged = true;
            return Uri.EscapeDataString(key) + "=%5BREDACTED%5D";
        }));
        if (queryChanged) builder.Query = query;
        var fragment = uri.Fragment.TrimStart('#');
        var fragmentChanged = false;
        if (fragment.Contains('='))
        {
            var redactedFragment = string.Join("&", fragment.Split('&', StringSplitOptions.RemoveEmptyEntries).Select(part =>
            {
                var split = part.Split('=', 2);
                var key = Uri.UnescapeDataString(split[0]);
                if (!IsSensitiveUrlKey(key)) return part;
                fragmentChanged = true;
                return Uri.EscapeDataString(key) + "=%5BREDACTED%5D";
            }));
            if (fragmentChanged) builder.Fragment = redactedFragment;
        }
        return userInfoChanged || queryChanged || fragmentChanged ? builder.Uri.ToString() : raw;
    }

    private static bool IsSensitiveUrlKey(string key)
    {
        var normalized = key.Replace("-", "_", StringComparison.Ordinal).ToLowerInvariant();
        return normalized.Contains("token", StringComparison.Ordinal) ||
               normalized.Contains("password", StringComparison.Ordinal) ||
               normalized.Contains("secret", StringComparison.Ordinal) ||
               normalized.Contains("session", StringComparison.Ordinal) ||
               normalized is "code" or "key" or "auth" or "authorization" ||
               normalized.EndsWith("_key", StringComparison.Ordinal);
    }

    private static int TabId(JsonElement tab)
    {
        if (!tab.TryGetProperty("id", out var id)) return 0;
        if (id.TryGetInt32(out var number)) return number;
        var derived = (int)(TargetHash(id.GetString() ?? "") & 0x7fffffffUL);
        return derived == 0 ? 1 : derived;
    }

    private static ulong TargetHash(string targetId)
    {
        var digest = SHA256.HashData(Encoding.UTF8.GetBytes(targetId));
        ulong value = 0;
        for (var index = 0; index < 8; index++)
        {
            value = (value << 8) | digest[index];
        }
        return value;
    }

    private static string TargetHandle(string targetId) =>
        TargetHash(targetId).ToString("x16", CultureInfo.InvariantCulture);

    private static async Task<(string Endpoint, JsonElement Tab, string Handle)> ResolveTargetAsync(JsonElement args, CancellationToken token)
    {
        var tabs = await ListTabsAsync(token);
        JsonElement? tab = null;
        var handle = String(args, "target").Trim();
        if (handle.Length > 0)
        {
            var matched = tabs.FirstOrDefault(t =>
                t.TryGetProperty("id", out var id) && TargetHandle(id.GetString() ?? "") == handle);
            if (matched.ValueKind == JsonValueKind.Object) tab = matched;
        }
        else
        {
            var tabId = args.TryGetProperty("tab_id", out var id) && id.TryGetInt32(out var parsed) ? parsed : 0;
            if (tabId != 0)
            {
                var matched = tabs.FirstOrDefault(t => TabId(t) == tabId);
                if (matched.ValueKind == JsonValueKind.Object) tab = matched;
            }
            else
            {
                IEnumerable<JsonElement> candidates = tabs;
                var titleFilter = String(args, "title_contains");
                if (titleFilter.Length > 0)
                {
                    candidates = candidates.Where(candidate =>
                        (candidate.TryGetProperty("title", out var title) ? title.GetString() ?? "" : "")
                        .Contains(titleFilter, StringComparison.OrdinalIgnoreCase));
                }
                var titleRegex = String(args, "title_regex");
                if (titleRegex.Length > 0)
                {
                    var regex = new Regex(titleRegex, RegexOptions.IgnoreCase);
                    candidates = candidates.Where(candidate =>
                        regex.IsMatch(candidate.TryGetProperty("title", out var title) ? title.GetString() ?? "" : ""));
                }
                var urlFilter = String(args, "url_contains");
                if (urlFilter.Length > 0)
                {
                    candidates = candidates.Where(candidate =>
                        (candidate.TryGetProperty("url", out var url) ? url.GetString() ?? "" : "")
                        .Contains(urlFilter, StringComparison.OrdinalIgnoreCase));
                }
                if (args.TryGetProperty("index", out var indexValue) &&
                    indexValue.TryGetInt32(out var index) && index >= 0)
                {
                    candidates = candidates.Skip(index).Take(1);
                }
                // Go `resolveTab`：无过滤条件时取当前活动标签页，否则取首个匹配项。
                var filtered = candidates.ToList();
                var matched = filtered.FirstOrDefault(candidate =>
                    candidate.TryGetProperty("active", out var act) && act.ValueKind == JsonValueKind.True);
                if (matched.ValueKind != JsonValueKind.Object && filtered.Count > 0) matched = filtered[0];
                if (matched.ValueKind == JsonValueKind.Object) tab = matched;
            }
        }
        var selected = tab ?? throw new CaptureException("E_BROWSER_TAB_NOT_FOUND");
        if (!selected.TryGetProperty("webSocketDebuggerUrl", out var ws) || ws.ValueKind != JsonValueKind.String)
            throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        var selectedId = selected.TryGetProperty("id", out var selectedRaw) ? selectedRaw.GetString() ?? "" : "";
        return (ws.GetString()!, selected, TargetHandle(selectedId));
    }

    /// 标签页管理动作允许直接使用公开 `tab_id`，而页面级动作优先使用不可伪造的 `target` 句柄。
    private static async Task<TabSelection> ResolveTargetForTabAsync(
        JsonElement args, CancellationToken token)
    {
        var target = String(args, "target");
        if (target.Length > 0 || !args.TryGetProperty("tab_id", out var tabIdValue) ||
            !tabIdValue.TryGetInt32(out var tabId) || tabId == 0)
        {
            var (resolvedEndpoint, resolvedTab, resolvedHandle) = await ResolveTargetAsync(args, token);
            return new TabSelection(resolvedEndpoint, resolvedTab, resolvedHandle);
        }
        var tabs = await ListTabsAsync(token);
        var tab = tabs.FirstOrDefault(candidate => TabId(candidate) == tabId);
        if (tab.ValueKind != JsonValueKind.Object)
            throw new CaptureException("E_BROWSER_TAB_NOT_FOUND");
        if (!tab.TryGetProperty("webSocketDebuggerUrl", out var ws) || ws.ValueKind != JsonValueKind.String)
            throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        var rawId = tab.TryGetProperty("id", out var id) ? id.GetString() ?? "" : "";
        return new TabSelection(ws.GetString()!, tab, TargetHandle(rawId));
    }

    /// 读取标签页主文档的导航代快照（url + performance.timeOrigin）。
    private static async Task<PageSnapshot> SnapshotAsync(string endpoint, CancellationToken token)
    {
        var raw = await SendCdpAsync(endpoint, "Runtime.evaluate",
            new
            {
                expression = "({url:location.href, generation:performance.timeOrigin})",
                returnByValue = true
            }, token);
        var value = NormalizeEvaluation(raw);
        if (value is JsonElement obj && obj.ValueKind == JsonValueKind.Object)
        {
            var url = obj.TryGetProperty("url", out var u) ? u.GetString() ?? "" : "";
            var origin = obj.TryGetProperty("generation", out var g) && g.TryGetDouble(out var d)
                ? (long)Math.Round(d)
                : 0;
            return new PageSnapshot(url, origin);
        }
        throw new CaptureException("E_BROWSER_EVAL_FAILED");
    }

    /// 新开标签页在初始文档就绪前可能短暂暴露目标；仅重试瞬时目标/求值失败。
    private static async Task<PageSnapshot> SnapshotWithRetryAsync(
        string endpoint, CancellationToken token)
    {
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(5);
        CaptureException? last = null;
        while (DateTime.UtcNow < deadline)
        {
            token.ThrowIfCancellationRequested();
            try
            {
                return await SnapshotAsync(endpoint, token);
            }
            catch (CaptureException ex)
            {
                last = ex;
                if (ex.Message == "E_BROWSER_DISCONNECTED") throw;
            }
            catch (WebSocketException)
            {
            }
            catch (IOException)
            {
            }
            await Task.Delay(100, token);
        }
        throw last ?? new CaptureException("E_BROWSER_NAVIGATION_TIMEOUT");
    }

    /// 探测指定回环端口上的 DevTools `/json/version` 接口。
    private static async Task<JsonElement?> ProbeVersionAsync(int port, CancellationToken token)
    {
        try
        {
            using var response = await Http.GetAsync($"http://127.0.0.1:{port}/json/version", token);
            if (!response.IsSuccessStatusCode) return null;
            using var doc = JsonDocument.Parse(await response.Content.ReadAsStringAsync(token));
            return doc.RootElement.Clone();
        }
        catch (OperationCanceledException) { throw; }
        catch { return null; }
    }

    /// 归一化 CDP 求值结果：异常→E_BROWSER_EVAL_FAILED，按值返回并限制 256KiB。
    private static object NormalizeEvaluation(object raw)
    {
        if (raw is not JsonElement value) return raw;
        if (value.TryGetProperty("exceptionDetails", out _)) throw new CaptureException("E_BROWSER_EVAL_FAILED");
        if (value.TryGetProperty("result", out var result))
        {
            if (result.TryGetProperty("value", out var output))
            {
                var json = output.GetRawText();
                if (json.Length > MaxResultBytes) throw new CaptureException("E_BROWSER_RESULT_TOO_LARGE");
                return output.Clone();
            }
            if (result.TryGetProperty("unserializableValue", out var special)) return special.GetString() ?? "";
            if (result.TryGetProperty("description", out var description)) return description.GetString() ?? "";
        }
        return value.Clone();
    }

    /// 单次 CDP 命令（每次新建 WebSocket 连接），只接受固定方法名，返回 `result` 载荷。
    private static async Task<JsonElement> SendCdpAsync(string endpoint, string method, object? parameters, CancellationToken token)
    {
        await using var session = await CdpSession.ConnectAsync(endpoint, token);
        return await session.SendAsync(method, parameters, token);
    }

    /// 复用同一 CDP 会话（同一 WebSocket）执行多条命令；执行上下文 ID（contextId）只在所属会话内有效，
    /// 因此 frame 定位 + 隔离世界创建 + 求值必须在同一会话内完成。
    private sealed class CdpSession : IAsyncDisposable
    {
        private readonly ClientWebSocket socket = new();
        private int nextId;

        public static async Task<CdpSession> ConnectAsync(string endpoint, CancellationToken token)
        {
            var session = new CdpSession();
            session.socket.Options.KeepAliveInterval = TimeSpan.FromSeconds(5);
            try
            {
                await session.socket.ConnectAsync(new Uri(endpoint), token);
                return session;
            }
            catch
            {
                session.socket.Dispose();
                throw;
            }
        }

        public async Task<JsonElement> SendAsync(string method, object? parameters, CancellationToken token)
        {
            var id = Interlocked.Increment(ref nextId);
            var request = JsonSerializer.SerializeToUtf8Bytes(new { id, method, @params = parameters ?? new { } });
            await socket.SendAsync(request, WebSocketMessageType.Text, true, token);
            var buffer = new byte[64 * 1024];
            using var message = new MemoryStream();
            while (true)
            {
                var received = await socket.ReceiveAsync(buffer.AsMemory(), token);
                if (received.MessageType == WebSocketMessageType.Close)
                    throw new CaptureException("E_BROWSER_DISCONNECTED");
                if (received.Count > 0) message.Write(buffer, 0, received.Count);
                if (!received.EndOfMessage) continue;
                using var doc = JsonDocument.Parse(message.ToArray());
                message.SetLength(0);
                if (!doc.RootElement.TryGetProperty("id", out var rid) || !rid.TryGetInt32(out var responseId) ||
                    responseId != id) continue;
                if (doc.RootElement.TryGetProperty("error", out _))
                    throw new CaptureException("E_BROWSER_EVAL_FAILED");
                return doc.RootElement.TryGetProperty("result", out var value)
                    ? value.Clone()
                    : doc.RootElement.Clone();
            }
        }

        public async ValueTask DisposeAsync()
        {
            try
            {
                if (socket.State == WebSocketState.Open)
                    await socket.CloseAsync(WebSocketCloseStatus.NormalClosure, "", CancellationToken.None);
            }
            catch
            {
            }
            socket.Dispose();
        }
    }

    private static string NormalizeBrowser(string browser)
    {
        var normalized = browser.Trim().ToLowerInvariant();
        if (normalized.Length == 0 || normalized == "chrome") return "chrome";
        if (normalized is "edge" or "msedge") return "edge";
        throw new CaptureException("E_BROWSER_UNSUPPORTED");
    }

    private static string ControlledProfile(string browser)
    {
        var folder = browser == "edge" ? "browser-profile-edge" : "browser-profile";
        return Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData),
            "GhostHand",
            folder);
    }

    private static string OwnerPath(string browser) =>
        Path.Combine(ControlledProfile(browser), "bridge-owner.json");

    private static bool OwnerIsAlive(string browser)
    {
        try
        {
            var path = OwnerPath(browser);
            if (!File.Exists(path)) return false;
            var owner = JsonSerializer.Deserialize<BridgeOwner>(File.ReadAllText(path));
            if (owner is null || owner.Browser != browser) return false;
            using var process = System.Diagnostics.Process.GetProcessById(owner.ProcessId);
            return !process.HasExited &&
                   process.StartTime.ToUniversalTime().Ticks == owner.StartTicks;
        }
        catch
        {
            return false;
        }
    }

    private static bool ProductMatches(string browser, JsonElement version)
    {
        var product = version.TryGetProperty("Browser", out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString() ?? string.Empty
            : string.Empty;
        return browser == "edge"
            ? product.Contains("Edg/", StringComparison.OrdinalIgnoreCase) ||
              product.Contains("Edge/", StringComparison.OrdinalIgnoreCase)
            : product.Contains("Chrome/", StringComparison.OrdinalIgnoreCase) &&
              !product.Contains("Edg/", StringComparison.OrdinalIgnoreCase);
    }

    private static string String(JsonElement args, string name) =>
        args.ValueKind == JsonValueKind.Object && args.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString() ?? ""
            : "";

    private static bool Bool(JsonElement args, string name, bool fallback) =>
        args.ValueKind == JsonValueKind.Object && args.TryGetProperty(name, out var value) &&
        value.ValueKind is JsonValueKind.True or JsonValueKind.False
            ? value.GetBoolean()
            : fallback;

    private static int Number(JsonElement args, string name, int fallback) =>
        args.ValueKind == JsonValueKind.Object && args.TryGetProperty(name, out var value) &&
        value.ValueKind == JsonValueKind.Number && value.TryGetInt32(out var number)
            ? number
            : fallback;

    private static string Fingerprint(string name, JsonElement args, bool approved)
    {
        var raw = name + "\0" + approved + "\0" + args.GetRawText();
        return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(raw)));
    }

    // ───────────────────────── 页面脚本（对齐 content-script.js / background.js） ─────────────────────────

    /// 页面 DOM 桥接脚本：在目标文档（含子 frame）内注入，提供 inspect/locate/read/wait/click/fill/select/check/
    /// hover/focus/scroll/switch_frame/list_frames/exists/get_*/similar 等动作，语义与 Go 1.0 扩展 content-script.js 一致。
    private const string DomBridgeScript = """
(() => {
  if (globalThis.__ghBridge) return globalThis.__ghBridge;
  const ids = new WeakMap();
  const elements = new Map();
  // 每次 CDP 求值可能位于新的隔离世界，元素编号必须持久化在文档上以避免跨调用冲突。
  function nextElementId() {
    const root = document.documentElement;
    const current = Number(root?.getAttribute("data-gh-next-id") || "0") + 1;
    root?.setAttribute("data-gh-next-id", String(current));
    return current;
  }
  function shorten(value, size = 200) {
    return String(value ?? "").replace(/\s+/g, " ").trim().slice(0, size);
  }
  function clipLargeText(value, maxChars = 60000) {
    const text = String(value ?? "");
    return text.length > maxChars ? text.slice(0, maxChars) + "\n...[truncated]" : text;
  }
  function visible(el) {
    if (!el.getClientRects().length || el.closest("[hidden],[inert],[aria-hidden='true']")) return false;
    const style = getComputedStyle(el);
    return style.visibility === "visible" && style.display !== "none" && style.opacity !== "0";
  }
  function roots() {
    const result = [document];
    for (const root of result) {
      for (const el of root.querySelectorAll("*")) {
        if (el.shadowRoot) result.push(el.shadowRoot);
      }
    }
    return result;
  }
  function xpath(el) {
    if (el.getRootNode() !== document) return null;
    const parts = [];
    for (let node = el; node; node = node.parentElement) {
      const tag = node.localName;
      let index = 1;
      for (let sibling = node.previousElementSibling; sibling; sibling = sibling.previousElementSibling) {
        if (sibling.localName === tag) index++;
      }
      parts.unshift((node.namespaceURI === "http://www.w3.org/1999/xhtml" ? tag : "*[local-name()='" + tag + "']") + "[" + index + "]");
    }
    return "/" + parts.join("/");
  }
  function identify(el) {
    let id = ids.get(el);
    if (!id) {
      const existing = el.getAttribute("data-gh-id");
      id = existing ? Number(existing) : nextElementId();
      ids.set(el, id);
      elements.set(id, new WeakRef(el));
    }
    if (el.getAttribute("data-gh-id") !== String(id)) el.setAttribute("data-gh-id", id);
    return id;
  }
  function rect(el) {
    const {x, y, width, height} = el.getBoundingClientRect();
    return {x, y, width, height};
  }
  function value(el) {
    if (el instanceof HTMLInputElement && el.type === "password") return null;
    if (el instanceof HTMLSelectElement && el.multiple) return Array.from(el.selectedOptions, option => option.value);
    return el.value ?? (el.isContentEditable ? el.innerText : null);
  }
  function label(el) {
    return el.getAttribute("aria-label") || el.innerText || Array.from(el.labels ?? [], item => item.innerText).join(" ") ||
      el.getAttribute("alt") || el.getAttribute("title") || el.textContent;
  }
  function describe(el, compact = false) {
    const id = identify(el);
    const path = xpath(el);
    const current = value(el);
    return {
      gh_id: id,
      xpath: compact && path?.length > 320 ? null : path,
      selector: '[data-gh-id="' + id + '"]',
      tag: shorten(el.localName, 40), type: shorten(el.getAttribute("type"), 40) || null, role: shorten(el.getAttribute("role"), 40) || null,
      text: shorten(label(el)), placeholder: shorten(el.getAttribute("placeholder")),
      value: Array.isArray(current) ? current.slice(0, 8).map(item => shorten(item)) : current == null ? null : shorten(current),
      checked: typeof el.checked === "boolean" ? el.checked : undefined,
      rect: rect(el)
    };
  }
  const interactive = [
    "a[href]", "button", "input:not([type=hidden])", "textarea", "select", "summary", "label", "iframe", "frame", "[onclick]",
    "[tabindex]:not([tabindex='-1'])", "[contenteditable]:not([contenteditable=false])",
    "[role=button]", "[role=link]", "[role=checkbox]", "[role=radio]", "[role=tab]", "[role=option]", "[role=menuitem]",
    "[role=textbox]", "[role=combobox]", "[role=switch]", "[role=slider]", "[role=searchbox]"
  ].join(",");
  function inspect(data) {
    if (window !== window.top && (!innerWidth || !innerHeight)) return snapshot([], false, data);
    for (const [id, ref] of elements) {
      if (!ref.deref()?.isConnected) elements.delete(id);
    }
    const limit = Math.min(400, data.max_elements ?? 150);
    const filter = String(data.filter_text ?? "").toLocaleLowerCase();
    const found = [];
    let size = 0;
    for (const root of roots()) {
      for (const el of root.querySelectorAll(interactive)) {
        if (!visible(el) || (filter && ![label(el), el.getAttribute("placeholder"), el.getAttribute("role"), value(el)]
          .some(item => shorten(item, 1000).toLocaleLowerCase().includes(filter)))) continue;
        if (found.length === limit) return snapshot(found, true, data);
        const item = describe(el, true);
        size += new TextEncoder().encode(JSON.stringify(item)).length + 1;
        if (size > 170000) return snapshot(found, true, data);
        found.push(item);
      }
    }
    return snapshot(found, false, data);
  }
  function snapshot(found, truncated, data) {
    return {
      url: location.href.slice(0, 4096), title: document.title.slice(0, 512), scroll: {x: scrollX, y: scrollY}, elements: found, truncated,
      text: data.include_text === false ? undefined : shorten(document.body?.innerText, 1500)
    };
  }
  function locate(data, onlyLinks = false) {
    if (data.gh_id != null) {
      const id = Number(data.gh_id);
      const el = elements.get(id)?.deref();
      if (el?.isConnected) return [el];
      return roots().flatMap(root => Array.from(root.querySelectorAll('[data-gh-id="' + id + '"]')));
    }
    if (data.xpath) {
      const result = document.evaluate(data.xpath, document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
      return Array.from({length: result.snapshotLength}, (_, i) => result.snapshotItem(i)).filter(item => item instanceof Element);
    }
    if (data.selector) return roots().flatMap(root => Array.from(root.querySelectorAll(data.selector)));
    if (data.text) {
      const query = shorten(data.text, 1000).toLocaleLowerCase();
      const candidates = roots().flatMap(root => Array.from(root.querySelectorAll(onlyLinks ? "a[href]" :
        interactive + ",p,li,td,th,h1,h2,h3,h4,h5,h6,span")));
      const matches = candidates.filter(el => visible(el) && shorten(label(el), 2000).toLocaleLowerCase().includes(query));
      const exact = matches.filter(el => shorten(label(el), 2000).toLocaleLowerCase() === query);
      const preferred = (exact.length ? exact : matches).filter(el => el.matches(interactive));
      return preferred.length ? preferred : (exact.length ? exact : matches);
    }
    throw new Error("需要 gh_id、xpath、selector 或 text 定位元素");
  }
  function target(data, onlyLinks = false) {
    const el = locate(data, onlyLinks)[0];
    if (!el) throw new Error("找不到目标元素");
    return el;
  }
  function read(data, getter) {
    const found = locate(data).slice(0, 400);
    if (data.all) return found.map(getter);
    if (!found.length) throw new Error("找不到目标元素");
    return getter(found[0]);
  }
  function wait(data, signal) {
    const state = data.state || "appear";
    const matches = () => {
      if (state === "complete") return document.readyState === "complete";
      const found = locate(data);
      if (state === "text_contains") return found.some(el => (el.innerText ?? el.textContent ?? "").includes(data.text_contains));
      return state === "disappear" ? found.length === 0 : found.length > 0;
    };
    return new Promise((resolve, reject) => {
      const observer = new MutationObserver(check);
      const timer = setTimeout(() => finish(new Error("等待条件超时")), data.timeout_ms ?? 10000);
      const poll = setInterval(check, 100);
      function abort() { finish(new Error("浏览器操作已取消")); }
      function finish(error) {
        observer.disconnect();
        clearTimeout(timer);
        clearInterval(poll);
        signal.removeEventListener("abort", abort);
        if (error) reject(error);
        else resolve({matched: true, state});
      }
      function check() {
        try { if (matches()) finish(); }
        catch (error) { finish(error); }
      }
      signal.addEventListener("abort", abort, {once: true});
      observer.observe(document, {attributes: true, childList: true, characterData: true, subtree: true});
      if (signal.aborted) abort();
      else check();
    });
  }
  function bringIntoView(el) {
    el.scrollIntoView({behavior: "instant", block: "center", inline: "nearest"});
  }
  function mouse(el, names) {
    const {x, y, width, height} = rect(el);
    for (const type of names) {
      el.dispatchEvent(new MouseEvent(type, {
        view: window, bubbles: type !== "mouseenter", cancelable: true, composed: true,
        clientX: x + width / 2, clientY: y + height / 2, buttons: type === "mousedown" ? 1 : 0
      }));
    }
  }
  function fill(el, data) {
    const contentEditable = el.isContentEditable;
    const host = contentEditable ? el.closest("[contenteditable]") ?? el : el;
    const proto = host instanceof HTMLInputElement ? HTMLInputElement.prototype :
      host instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : null;
    if (!proto && !contentEditable) throw new Error("目标不是可编辑元素");
    if (host.disabled || host.readOnly) throw new Error("目标字段不可编辑");
    const text = String(data.value ?? "");
    const set = value => {
      if (contentEditable) host.textContent = value;
      else Object.getOwnPropertyDescriptor(proto, "value").set.call(host, value);
    };
    const input = (kind, payload) => host.dispatchEvent(new InputEvent("input", {
      inputType: kind, data: payload, bubbles: true, composed: true
    }));
    bringIntoView(host);
    host.focus();
    const key = (type, key, code) => host.dispatchEvent(new KeyboardEvent(type, {key, code, bubbles: true, cancelable: true, composed: true}));
    const last = Array.from(text).at(-1) ?? "Unidentified";
    key("keydown", last);
    if (data.clear_first) {
      set("");
      input("deleteContentBackward", null);
    }
    set(text);
    input("insertText", text);
    host.dispatchEvent(new Event("change", {bubbles: true}));
    key("keyup", last);
    if (data.submit) {
      const unhandled = key("keydown", "Enter", "Enter");
      key("keyup", "Enter", "Enter");
      if (unhandled && host instanceof HTMLInputElement && host.form) {
        const submitter = Array.from(host.form.elements).find(control =>
          (control instanceof HTMLButtonElement || control instanceof HTMLInputElement) && control.type === "submit" && !control.disabled);
        host.form.requestSubmit(submitter);
      }
    }
    return {filled: true};
  }
  function selectElement(el) {
    if (!(el instanceof HTMLSelectElement)) throw new Error("目标不是 select 元素");
    return el;
  }
  function select(el, data) {
    selectElement(el);
    if (el.disabled) throw new Error("目标下拉框不可编辑");
    const options = Array.from(el.options);
    const values = Array.isArray(data.value) ? data.value.map(String) : [String(data.value)];
    const selected = Number.isInteger(data.index) ? [options[data.index]] :
      values.map(item => options.find(option => option.value === item) ?? options.find(option => option.text === item));
    if (!selected.length || selected.some(option => !option || option.disabled || option.closest("optgroup[disabled]"))) {
      throw new Error("找不到可选择的选项");
    }
    if (!el.multiple && selected.length > 1) throw new Error("目标下拉框只允许单选");
    if (el.multiple) {
      const setter = Object.getOwnPropertyDescriptor(HTMLOptionElement.prototype, "selected").set;
      for (const option of options) setter.call(option, selected.includes(option));
    } else {
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "selectedIndex").set.call(el, selected[0].index);
    }
    el.dispatchEvent(new Event("input", {bubbles: true, composed: true}));
    el.dispatchEvent(new Event("change", {bubbles: true}));
    return value(el);
  }
  function clickElement(el) {
    bringIntoView(el);
    mouse(el, ["mouseover", "mousedown", "mouseup"]);
    if (typeof el.click === "function") el.click();
    else mouse(el, ["click"]);
  }
  function checkbox(el, data, write) {
    const desired = data.value === undefined ? true : Boolean(data.value);
    if (el instanceof HTMLInputElement && ["radio", "checkbox"].includes(el.type)) {
      if (write && el.checked !== desired) {
        if (el.disabled) throw new Error("目标选项不可编辑");
        if (el.type === "radio" && !desired) {
          Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "checked").set.call(el, false);
          el.dispatchEvent(new Event("input", {bubbles: true, composed: true}));
          el.dispatchEvent(new Event("change", {bubbles: true}));
        } else {
          el.click();
        }
      }
      return {checked: el.checked};
    }
    const role = el.getAttribute("role");
    if (["checkbox", "radio", "switch"].includes(role)) {
      const current = el.getAttribute("aria-checked") === "true";
      if (write && current !== desired) {
        if (el.matches(":disabled,[aria-disabled='true']")) throw new Error("目标选项不可编辑");
        clickElement(el);
      }
      return {checked: el.getAttribute("aria-checked") === "true"};
    }
    throw new Error("目标不是单选框或复选框");
  }
  function similar(el) {
    let branch = el;
    const path = [];
    const listItem = el.closest("tr,li,[role=row],[role=listitem]");
    let withinItem = listItem && listItem !== el;
    while (branch.parentElement && branch.parentElement !== document.body) {
      const matches = Array.from(branch.parentElement.children).filter(node => node.localName === branch.localName);
      if (!withinItem && matches.length > 1) {
        return matches.slice(0, 80).map(node => path.reduceRight((parent, step) =>
          parent && Array.from(parent.children).filter(child => child.localName === step.tag)[step.index], node))
          .filter(Boolean).map(node => describe(node, true));
      }
      path.push({tag: branch.localName, index: matches.indexOf(branch)});
      branch = branch.parentElement;
      if (branch === listItem) withinItem = false;
    }
    return [describe(el, true)];
  }
  const actions = {
    "Chrome.InspectDOM": inspect,
    "Chrome.GetTitle": () => document.title,
    "Chrome.GetUrl": () => location.href,
    "Chrome.GetViewSource": () => clipLargeText(document.documentElement?.outerHTML ?? ""),
    "Chrome.Exists": data => locate(data).length > 0,
    "Chrome.Wait": wait,
    "Chrome.GetText": data => read(data, el => clipLargeText(el.innerText ?? el.textContent, data.all ? 4000 : 60000)),
    "Chrome.GetValue": data => read(data, value),
    "Chrome.GetinnerHTML": data => read(data, el => clipLargeText(el.outerHTML, data.all ? 4000 : 60000)),
    "Chrome.GetAttributes": data => read(data, el => Object.fromEntries(
      (data.attributes ?? (data.attribute ? [data.attribute] : el.getAttributeNames())).map(name => [name, el.getAttribute(name)]))),
    "Chrome.GetRectangleByXpath": data => read(data, rect),
    "Chrome.GetParentElement": data => { const el = target(data); return el.parentElement ? describe(el.parentElement) : null; },
    "Chrome.GetChildElement": data => Array.from(target(data).children).slice(0, 80).map(el => describe(el, true)),
    "Chrome.GetSiblingElement": data => {
      const el = target(data);
      return Array.from(el.parentElement?.children ?? []).filter(node => node !== el).slice(0, 80).map(node => describe(node, true));
    },
    "Chrome.GetSimilar": data => similar(target(data)),
    "Chrome.Click": data => { const el = target(data); if (el.matches(":disabled")) throw new Error("目标元素已禁用"); clickElement(el); return {clicked: true}; },
    "Chrome.ClickByLinkText": data => { const el = target(data, true); if (!el.matches("a[href]")) throw new Error("目标不是链接"); clickElement(el); return {clicked: true}; },
    "Chrome.SetValue": data => fill(target(data), data),
    "Chrome.GetSelect": data => read(data, el => value(selectElement(el))),
    "Chrome.SetSelect": data => select(target(data), data),
    "Chrome.GetSelectOptions": data => Array.from(selectElement(target(data)).options, option =>
      ({value: option.value, text: option.text, selected: option.selected, disabled: option.disabled})),
    "Chrome.setRadioCheckBox": data => checkbox(target(data), data, true),
    "Chrome.getRadioCheckBoxStatus": data => checkbox(target(data), data, false),
    "Chrome.ScrollToView": data => { bringIntoView(target(data)); return {x: scrollX, y: scrollY}; },
    "Chrome.ScrollPage": data => {
      const distance = data.distance ?? (data.pages ?? 1) * (["left", "right"].includes(data.direction) ? innerWidth : innerHeight);
      const direction = data.direction ?? "down";
      scrollBy({left: direction === "left" ? -distance : direction === "right" ? distance : 0,
        top: direction === "up" ? -distance : direction === "down" ? distance : 0, behavior: "instant"});
      return {x: scrollX, y: scrollY};
    },
    "Chrome.Focus": data => { target(data).focus(); return {focused: true}; },
    "Chrome.Hover": data => { const el = target(data); bringIntoView(el); mouse(el, ["mouseover", "mouseenter", "mousemove"]); return {hovered: true}; },
    "Chrome.FrameSrc": data => {
      const el = target(data);
      if (!el.matches("iframe,frame")) throw new Error("目标不是可访问的 iframe");
      return {src: el.src || el.getAttribute("src") || ""};
    }
  };
  const api = { actions, describe, rect, target };
  globalThis.__ghBridge = api;
  return api;
})()
""";

    /// 在指定 frame 的页面上下文中运行 CDP 求值：注入 DOM 桥接脚本后调用 `__ghBridge.actions[code](data)`。
    /// frame_id 为 `Page.getFrameTree` 深度优先遍历序号（主文档为 0），子 frame 通过 `Page.createIsolatedWorld`
    /// 取得执行上下文后以 `contextId` 求值（对齐 Go 扩展桥按 frameId 投递到子 frame 文档的语义）。
    private static async Task<object> RunDomActionAsync(
        string endpoint, int frameId, string code, JsonElement data, CancellationToken token)
    {
        var payload = data.ValueKind == JsonValueKind.Object ? data.GetRawText() : "{}";
        var expression = "(async () => {" +
            "const api = globalThis.__ghBridge ?? (" + DomBridgeScript + ");" +
            "const code = " + JsonSerializer.Serialize(code) + ";" +
            "const data = " + payload + ";" +
            "const fn = api.actions[code];" +
            "if (!fn) return {__ghError: 'unsupported'} ;" +
            "try { const value = await fn(data); return {__ghOk: true, value: value === undefined ? null : JSON.parse(JSON.stringify(value))}; }" +
            "catch (e) { return {__ghOk: false, error: String(e && e.message || e)}; }" +
            "})()";
        var parameters = new Dictionary<string, object?>
        {
            ["expression"] = expression,
            ["returnByValue"] = true,
            ["awaitPromise"] = true,
            ["userGesture"] = true,
        };
        // 所有 DOM 动作都在隔离世界中执行（对齐扩展 content-script 的隔离世界语义），不污染页面全局。
        // contextId 仅在所属 CDP 会话内有效，故 frame 定位、隔离世界创建与求值在同一连接完成。
        await using var session = await CdpSession.ConnectAsync(endpoint, token);
        parameters["contextId"] = await ResolveFrameContextAsync(session, frameId, token);
        var raw = await session.SendAsync("Runtime.evaluate", parameters, token);
        var normalized = NormalizeEvaluation(raw);
        if (normalized is JsonElement obj && obj.ValueKind == JsonValueKind.Object)
        {
            if (obj.TryGetProperty("__ghError", out _)) throw new CaptureException("E_TOOL_ARGUMENTS");
            if (obj.TryGetProperty("__ghOk", out var ok) && ok.ValueKind == JsonValueKind.False)
            {
                var message = obj.TryGetProperty("error", out var err) ? err.GetString() ?? "浏览器操作失败" : "浏览器操作失败";
                throw new CaptureException(message);
            }
            if (obj.TryGetProperty("__ghOk", out ok) && ok.ValueKind == JsonValueKind.True)
            {
                return obj.TryGetProperty("value", out var val) ? val.Clone() : (object)JsonValueKind.Null;
            }
        }
        return normalized;
    }

    /// 解析 frame 的 CDP 执行上下文：按深度优先序号定位 frame，创建隔离世界返回 contextId。
    private static async Task<int> ResolveFrameContextAsync(CdpSession session, int frameId, CancellationToken token)
    {
        var raw = await session.SendAsync("Page.getFrameTree", null, token);
        var frames = FlattenFrameTree(raw);
        if (frameId < 0 || frameId >= frames.Count)
            throw new CaptureException("E_BROWSER_FRAME_NOT_FOUND");
        var target = frames[frameId];
        var world = await session.SendAsync("Page.createIsolatedWorld",
            new { frameId = target.CdpId, worldName = "ghosthand-dom", grantUniveralAccess = false }, token);
        if (world.TryGetProperty("executionContextId", out var ctx) && ctx.TryGetInt32(out var id))
            return id;
        throw new CaptureException("E_BROWSER_FRAME_NOT_FOUND");
    }

    /// 深度优先展开 CDP frame 树，返回 (帧序号 → FrameNode)，主文档序号为 0。
    private static List<FrameNode> FlattenFrameTree(JsonElement raw)
    {
        var list = new List<FrameNode>();
        void Walk(JsonElement node, int parentFrameId)
        {
            if (node.TryGetProperty("frame", out var frame))
            {
                var cdpId = frame.TryGetProperty("id", out var id) && id.ValueKind == JsonValueKind.String ? id.GetString() ?? "" : "";
                var url = frame.TryGetProperty("url", out var u) && u.ValueKind == JsonValueKind.String ? u.GetString() ?? "" : "";
                var numericId = list.Count;
                list.Add(new FrameNode(numericId, parentFrameId, url, cdpId, cdpId));
            }
            var currentId = list.Count > 0 ? list[^1].FrameId : 0;
            if (node.TryGetProperty("childFrames", out var children) && children.ValueKind == JsonValueKind.Array)
                foreach (var child in children.EnumerateArray()) Walk(child, currentId);
        }
        if (raw.TryGetProperty("frameTree", out var tree)) Walk(tree, -1);
        return list;
    }

    /// 浏览器结果统一归一化：超过 256KiB（截图除外）拒绝。
    private static void EnsureResultSize(object value, bool screenshot)
    {
        if (screenshot) return;
        var json = JsonSerializer.Serialize(value);
        if (Encoding.UTF8.GetByteCount(json) > MaxResultBytes - 19000)
            throw new CaptureException("浏览器结果超出大小上限，请缩小提取范围");
    }

    /// 读取标签页 DOM 快照（Go `inspectTab`）：返回 `{data:{...snapshot, tab_id, frame_id, elements, truncated,
    /// frames, skipped_frames}, navigation_generation, url}`。指定 frame_id 时只读该 frame 并在 data 中带 frame_id。
    private static async Task<object> InspectAsync(JsonElement args, CancellationToken token)
    {
        var (endpoint, tab, _) = await ResolveTargetAsync(args, token);
        var page = await SnapshotAsync(endpoint, token);
        var requestedFrame = args.TryGetProperty("frame_id", out var fid) && fid.TryGetInt32(out var frame) ? frame : -1;
        if (requestedFrame >= 0)
        {
            var data = await RunDomActionAsync(endpoint, requestedFrame, "Chrome.InspectDOM", args, token);
            var doc = data is JsonElement el ? el.Clone() : JsonSerializer.SerializeToElement(data);
            return WithFields(doc, ("tab_id", TabId(tab)), ("frame_id", requestedFrame));
        }
        var raw = await SendCdpAsync(endpoint, "Page.getFrameTree", null, token);
        var frames = FlattenFrameTree(raw);
        var remaining = args.TryGetProperty("max_elements", out var me) && me.TryGetInt32(out var max) ? Math.Clamp(max, 1, 400) : 150;
        var skipped = new List<int>();
        JsonElement? top = null;
        var observed = new List<JsonElement>();
        var truncated = false;
        var size = 0;
        foreach (var frameNode in frames.Take(32))
        {
            token.ThrowIfCancellationRequested();
            if (remaining <= 0) { truncated = true; break; }
            var stepArgs = CloneArgs(args, ("max_elements", remaining), ("include_text", frameNode.FrameId == 0 && Bool(args, "include_text", true)));
            try
            {
                var result = await RunDomActionAsync(endpoint, frameNode.FrameId, "Chrome.InspectDOM", stepArgs, token);
                var doc = result is JsonElement e ? e.Clone() : JsonSerializer.SerializeToElement(result);
                if (frameNode.FrameId == 0) top = doc;
                if (doc.TryGetProperty("truncated", out var tr) && tr.ValueKind == JsonValueKind.True) truncated = true;
                if (doc.TryGetProperty("elements", out var elements) && elements.ValueKind == JsonValueKind.Array)
                {
                    foreach (var element in elements.EnumerateArray())
                    {
                        var entry = WithFields(element, ("frame_id", frameNode.FrameId));
                        var json = entry.GetRawText();
                        size += Encoding.UTF8.GetByteCount(json) + 1;
                        if (size > 170000) { truncated = true; remaining = 0; break; }
                        observed.Add(entry);
                        remaining--;
                    }
                }
            }
            catch (CaptureException)
            {
                if (frameNode.FrameId == 0) throw;
                skipped.Add(frameNode.FrameId);
            }
        }
        var topDoc = top ?? throw new CaptureException("无法读取标签页主文档");
        var frameInfo = frames.Take(32).Select(f => new { frame_id = f.FrameId, parent_frame_id = f.ParentFrameId, url = f.Url.Length > 160 ? f.Url[..160] : f.Url }).ToArray();
        var merged = WithFields(topDoc,
            ("tab_id", TabId(tab)), ("frame_id", 0), ("elements", observed), ("truncated", truncated),
            ("frames", frameInfo), ("skipped_frames", skipped));
        return merged;
    }

    private static JsonElement CloneArgs(JsonElement args, params (string Key, object? Value)[] overrides)
    {
        var dict = new Dictionary<string, object?>();
        if (args.ValueKind == JsonValueKind.Object)
            foreach (var prop in args.EnumerateObject()) dict[prop.Name] = prop.Value.Clone();
        foreach (var (key, value) in overrides) dict[key] = value;
        return JsonSerializer.SerializeToElement(dict);
    }

    private static JsonElement WithFields(JsonElement source, params (string Key, object? Value)[] fields)
    {
        var dict = new Dictionary<string, object?>();
        if (source.ValueKind == JsonValueKind.Object)
            foreach (var prop in source.EnumerateObject()) dict[prop.Name] = prop.Value.Clone();
        foreach (var (key, value) in fields) dict[key] = value;
        return JsonSerializer.SerializeToElement(dict);
    }

    private static async Task<object> ActAsync(JsonElement args, bool approved, CancellationToken token)
    {
        // Go `browserNeedsApproval`：仅 cookie 读写（含 steps 内）需要审批，其余页面动作不要求。
        if (!approved && IsMutatingRequest("browser.act", args))
            throw new CaptureException("E_CONFIRM_REQUIRED");
        var action = String(args, "action");
        if (action.Length == 0) throw new CaptureException("E_TOOL_ARGUMENTS");
        // 标签页级动作不依赖既有页面：可先 open 新标签页（Go 批处理首个动作常见）。
        if (action == "open")
        {
            var opened = JsonSerializer.SerializeToElement(await TabsAsync(args, token));
            return new
            {
                tab_id = opened.TryGetProperty("tab_id", out var oid) && oid.TryGetInt32(out var openedTabId) ? openedTabId : 0,
                url = opened.TryGetProperty("url", out var ourl) ? ourl.GetString() ?? "" : "",
                title = opened.TryGetProperty("title", out var otitle) ? otitle.GetString() ?? "" : "",
                data = opened
            };
        }
        if (action == "list_frames")
        {
            var (listEndpoint, listTab, _) = await ResolveTargetAsync(args, token);
            return new
            {
                tab_id = TabId(listTab),
                url = SanitizeUrl(listTab.TryGetProperty("url", out var lu) ? lu.GetString() ?? "" : ""),
                title = listTab.TryGetProperty("title", out var lt) ? lt.GetString() ?? "" : "",
                data = await ListFramesAsync(listEndpoint, token)
            };
        }
        var (endpoint, tab, _) = await ResolveTargetAsync(args, token);
        var page = await SnapshotAsync(endpoint, token);
        if (args.TryGetProperty("navigation_generation", out var gen) && gen.ValueKind == JsonValueKind.Number &&
            gen.TryGetInt64(out var expected) && expected != page.NavigationGeneration)
            throw new CaptureException("E_BROWSER_NAVIGATION_CHANGED");
        if (action is "screenshot_tab" or "screenshot_element")
        {
            var jpeg = await ScreenshotAsync(endpoint, action == "screenshot_element", args, token);
            return new { jpeg };
        }
        var data = await ActCoreAsync(endpoint, action, args, approved, TabId(tab), token);
        return new
        {
            tab_id = TabId(tab),
            url = SanitizeUrl(page.Url),
            title = tab.TryGetProperty("title", out var t) ? t.GetString() ?? "" : "",
            data
        };
    }

    /// 执行单步动作并返回动作结果（不含 tab 包装），供 batch 与顶层复用。
    private static async Task<object> ActCoreAsync(string endpoint, string action, JsonElement args, bool approved, int tabId, CancellationToken token)
    {
        if (action is "navigate" or "activate" or "close" or "reload" or "back" or "forward")
            return await TabsAsync(args, token);
        if (action == "batch")
        {
            if (!args.TryGetProperty("steps", out var steps) || steps.ValueKind != JsonValueKind.Array ||
                steps.GetArrayLength() == 0 || steps.GetArrayLength() > 32)
                throw new CaptureException("E_TOOL_ARGUMENTS");
            var results = new List<object>();
            var index = 0;
            var currentTabId = tabId;
            var currentFrameId = args.TryGetProperty("frame_id", out var bfid) && bfid.TryGetInt32(out var bframe) ? bframe : -1;
            var totalSize = 0;
            foreach (var step in steps.EnumerateArray())
            {
                try
                {
                    // Go 批处理上下文：步骤未显式指定 tab_id/frame_id 时沿用上一步的上下文。
                    var stepArgs = step;
                    if (currentTabId != 0 && !step.TryGetProperty("tab_id", out _))
                        stepArgs = CloneArgs(stepArgs, ("tab_id", currentTabId));
                    if (currentFrameId >= 0 && !step.TryGetProperty("frame_id", out _))
                        stepArgs = CloneArgs(stepArgs, ("frame_id", currentFrameId));
                    var stepResult = await ActAsync(stepArgs, approved, token);
                    var stepJson = JsonSerializer.SerializeToElement(stepResult);
                    var stepAction = String(step, "action");
                    if (stepJson.TryGetProperty("tab_id", out var stid) && stid.TryGetInt32(out var newTabId) && newTabId != 0)
                    {
                        // 切换标签页后旧标签页的 frame 选择不再适用（Go `context.frameId = undefined`）。
                        if (newTabId != currentTabId) currentFrameId = -1;
                        currentTabId = newTabId;
                    }
                    if (stepJson.TryGetProperty("data", out var inner) && inner.ValueKind == JsonValueKind.Object &&
                        inner.TryGetProperty("frame_id", out var sfi) && sfi.TryGetInt32(out var newFrameId))
                        currentFrameId = newFrameId;
                    // 导航类动作会清空当前 frame 选择（Go `selectedFrames.delete(tab.id); context.frameId = undefined`）。
                    if (stepAction is "navigate" or "open" or "reload" or "back" or "forward" or "close")
                        currentFrameId = -1;
                    var entry = new { index, action = stepAction, data = UnwrapActData(stepResult) };
                    totalSize += Encoding.UTF8.GetByteCount(JsonSerializer.Serialize(entry)) + 1;
                    if (totalSize > MaxResultBytes - 20000)
                        throw new CaptureException("批处理结果超出大小上限");
                    results.Add(entry);
                }
                catch (Exception ex) when (ex is not OperationCanceledException)
                {
                    throw new CaptureException("第 " + (index + 1) + " 步 " + String(step, "action") + " 失败：" + ex.Message);
                }
                index++;
            }
            return new { results };
        }
        if (action == "inspect")
        {
            // Go `Chrome.InspectDOM` → `inspectTab`：`frame = context.frameId ?? selectedFrames.get(tab.id)`，
            // 指定 frame（或此前 switch_frame 选中）时只读该 frame，否则跨 frame 聚合。
            var inspectFrame = args.TryGetProperty("frame_id", out var ifid) && ifid.TryGetInt32(out var inf) ? inf : -1;
            if (inspectFrame < 0 && tabId != 0 && SelectedFrames.TryGetValue(tabId, out var inspectSelected))
                inspectFrame = inspectSelected;
            if (inspectFrame >= 0)
            {
                var doc = await RunDomActionAsync(endpoint, inspectFrame, "Chrome.InspectDOM", args, token);
                var element = doc is JsonElement el ? el.Clone() : JsonSerializer.SerializeToElement(doc);
                return WithFields(element, ("tab_id", tabId), ("frame_id", inspectFrame));
            }
            return await InspectAsync(args, token);
        }
        if (action is "cookie_get" or "cookie_set")
            return await CookieActionAsync(endpoint, action, args, token);
        if (action == "switch_top_frame")
        {
            SelectedFrames.TryRemove(tabId, out _);
            return new { tab_id = tabId, frame_id = 0 };
        }
        if (action == "switch_frame")
        {
            var frames = FlattenFrameTree(await SendCdpAsync(endpoint, "Page.getFrameTree", null, token));
            // 探测父文档为当前选中的 frame（Go `context.frameId ?? selectedFrames.get(tab.id) ?? 0`）。
            var parentId = args.TryGetProperty("frame_id", out var sfid) && sfid.TryGetInt32(out var sf) ? sf : 0;
            if (!args.TryGetProperty("frame_id", out _) && tabId != 0 && SelectedFrames.TryGetValue(tabId, out var selFrame))
                parentId = selFrame;
            var children = frames.Where(f => f.ParentFrameId == parentId).ToList();
            if (children.Count == 0) throw new CaptureException("当前文档下没有 iframe");
            // Go `Chrome.SwitchToFrame` 必须通过定位符找到 iframe 元素，否则报"需要 gh_id、xpath、selector 或 text 定位元素"。
            if (!HasLocator(args)) throw new CaptureException("需要 gh_id、xpath、selector 或 text 定位元素");
            var chosen = children[0];
            var srcResult = await RunDomActionAsync(endpoint, parentId, "Chrome.FrameSrc", args, token);
            var src = srcResult is JsonElement se && se.TryGetProperty("src", out var sv) ? sv.GetString() ?? "" : "";
            if (src.Length > 0)
            {
                var matched = children.FirstOrDefault(c => c.Url == src || c.Url.EndsWith(src, StringComparison.Ordinal));
                if (matched is not null) chosen = matched;
            }
            SelectedFrames[tabId] = chosen.FrameId;
            return new { tab_id = tabId, frame_id = chosen.FrameId };
        }
        var effectiveFrame = args.TryGetProperty("frame_id", out var efid) && efid.TryGetInt32(out var ef) ? ef : 0;
        if (!args.TryGetProperty("frame_id", out _) && tabId != 0 && SelectedFrames.TryGetValue(tabId, out var sel)) effectiveFrame = sel;
        if (action is "get_title" or "get_url" or "get_source")
        {
            var code = action switch
            {
                "get_title" => "Chrome.GetTitle",
                "get_url" => "Chrome.GetUrl",
                _ => "Chrome.GetViewSource"
            };
            return await RunDomActionAsync(endpoint, effectiveFrame, code, args, token);
        }
        if (action == "scroll" && HasLocator(args)) action = "scroll_to_view";
        var domCode = action switch
        {
            "click" => "Chrome.Click",
            "click_link" => "Chrome.ClickByLinkText",
            "fill" => "Chrome.SetValue",
            "select" => "Chrome.SetSelect",
            "check" => "Chrome.setRadioCheckBox",
            "hover" => "Chrome.Hover",
            "focus" => "Chrome.Focus",
            "scroll" => "Chrome.ScrollPage",
            "scroll_to_view" => "Chrome.ScrollToView",
            "wait" => "Chrome.Wait",
            "exists" => "Chrome.Exists",
            "get_text" => "Chrome.GetText",
            "get_html" => "Chrome.GetinnerHTML",
            "get_attr" => "Chrome.GetAttributes",
            "get_similar" => "Chrome.GetSimilar",
            "get_value" => "Chrome.GetValue",
            "get_select" => "Chrome.GetSelect",
            "get_options" => "Chrome.GetSelectOptions",
            "get_checked" => "Chrome.getRadioCheckBoxStatus",
            "get_rect" => "Chrome.GetRectangleByXpath",
            "get_parent" => "Chrome.GetParentElement",
            "get_children" => "Chrome.GetChildElement",
            "get_siblings" => "Chrome.GetSiblingElement",
            _ => throw new CaptureException("E_TOOL_ARGUMENTS")
        };
        return await RunDomActionAsync(endpoint, effectiveFrame, domCode, args, token);
    }

    private static bool HasLocator(JsonElement args) =>
        args.TryGetProperty("gh_id", out var gh) && gh.ValueKind == JsonValueKind.Number ||
        String(args, "xpath").Length > 0 ||
        String(args, "selector").Length > 0 ||
        String(args, "text").Length > 0;

    /// 从 ActAsync 返回的 `{data:{tab_id,url,title,data}}` 中取出动作结果，供 batch 结果条目使用。
    private static object UnwrapActData(object result)
    {
        var json = JsonSerializer.SerializeToElement(result);
        if (json.ValueKind == JsonValueKind.Object && json.TryGetProperty("data", out var inner))
            return inner.Clone();
        return json;
    }

    private static async Task<string> ScreenshotAsync(string endpoint, bool element, JsonElement args, CancellationToken token)
    {
        if (!element)
        {
            var shot = await SendCdpAsync(endpoint, "Page.captureScreenshot",
                new { format = "jpeg", quality = 82 }, token);
            if (shot.TryGetProperty("data", out var data) && data.ValueKind == JsonValueKind.String)
                return "data:image/jpeg;base64," + data.GetString();
            throw new CaptureException("浏览器截图格式无效");
        }
        var frameId = args.TryGetProperty("frame_id", out var fid) && fid.TryGetInt32(out var frame) ? frame : 0;
        var rect = await RunDomActionAsync(endpoint, frameId, "Chrome.GetRectangleByXpath", args, token);
        if (rect is not JsonElement r || r.ValueKind != JsonValueKind.Object)
            throw new CaptureException("元素没有可截图区域");
        var x = r.TryGetProperty("x", out var xv) && xv.ValueKind == JsonValueKind.Number ? xv.GetDouble() : 0;
        var y = r.TryGetProperty("y", out var yv) && yv.ValueKind == JsonValueKind.Number ? yv.GetDouble() : 0;
        var width = r.TryGetProperty("width", out var w) && w.ValueKind == JsonValueKind.Number ? w.GetDouble() : 0;
        var height = r.TryGetProperty("height", out var h) && h.ValueKind == JsonValueKind.Number ? h.GetDouble() : 0;
        if (width <= 0 || height <= 0) throw new CaptureException("元素没有可截图区域");
        // 将元素滚动到视口中心后再截取，避免元素在视口外时 clip 得到空白图。
        await RunDomActionAsync(endpoint, frameId, "Chrome.ScrollToView", args, token);
        rect = await RunDomActionAsync(endpoint, frameId, "Chrome.GetRectangleByXpath", args, token);
        if (rect is JsonElement rr && rr.ValueKind == JsonValueKind.Object)
        {
            x = rr.TryGetProperty("x", out xv) && xv.ValueKind == JsonValueKind.Number ? xv.GetDouble() : x;
            y = rr.TryGetProperty("y", out yv) && yv.ValueKind == JsonValueKind.Number ? yv.GetDouble() : y;
            width = rr.TryGetProperty("width", out w) && w.ValueKind == JsonValueKind.Number ? w.GetDouble() : width;
            height = rr.TryGetProperty("height", out h) && h.ValueKind == JsonValueKind.Number ? h.GetDouble() : height;
        }
        var shot2 = await SendCdpAsync(endpoint, "Page.captureScreenshot",
            new { format = "jpeg", quality = 82, captureBeyondViewport = true, clip = new { x, y, width, height, scale = 1 } }, token);
        if (shot2.TryGetProperty("data", out var data2) && data2.ValueKind == JsonValueKind.String)
            return "data:image/jpeg;base64," + data2.GetString();
        throw new CaptureException("浏览器截图格式无效");
    }

    private static async Task<object> CookieActionAsync(string endpoint, string action, JsonElement args, CancellationToken token)
    {
        var page = await SnapshotAsync(endpoint, token);
        var url = String(args, "url");
        if (url.Length == 0) url = page.Url;
        // Go `checkedUrl(raw, false)`：仅 http/https，禁止凭据；页面为 file 等非 http 协议时同源校验失败。
        if (!IsNavigableHttpUrl(url) || !Uri.TryCreate(page.Url, UriKind.Absolute, out var pageUri) ||
            !Uri.TryCreate(url, UriKind.Absolute, out var targetUri) ||
            pageUri.GetLeftPart(UriPartial.Authority) != targetUri.GetLeftPart(UriPartial.Authority))
            throw new CaptureException("Cookie 操作必须与目标文档同源");
        if (action == "cookie_get")
        {
            var name = String(args, "name");
            var result = await SendCdpAsync(endpoint, "Network.getCookies", new { urls = new[] { url } }, token);
            var cookies = result.TryGetProperty("cookies", out var arr) ? arr.EnumerateArray().ToList() : new List<JsonElement>();
            if (name.Length > 0)
            {
                var match = cookies.FirstOrDefault(c => String(c, "name") == name);
                if (match.ValueKind != JsonValueKind.Object) return (object)JsonValueKind.Null;
                return match.Clone();
            }
            var list = new List<object>();
            foreach (var c in cookies)
            {
                var obj = new Dictionary<string, object?>
                {
                    ["name"] = String(c, "name"),
                    ["domain"] = String(c, "domain"),
                    ["path"] = String(c, "path"),
                    ["secure"] = Bool(c, "secure", false),
                    ["httpOnly"] = Bool(c, "httpOnly", false),
                    ["sameSite"] = String(c, "sameSite"),
                    ["session"] = Bool(c, "session", true),
                };
                if (c.TryGetProperty("expires", out var exp) && exp.ValueKind == JsonValueKind.Number) obj["expirationDate"] = exp.GetDouble();
                if (!Bool(c, "httpOnly", false)) obj["value"] = String(c, "value");
                list.Add(obj);
            }
            return list;
        }
        var cookieName = String(args, "name");
        if (cookieName.Trim().Length == 0) throw new CaptureException("E_TOOL_ARGUMENTS");
        var value = args.TryGetProperty("value", out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() ?? "" : v.GetRawText();
        var cookieParam = new Dictionary<string, object?>
        {
            ["name"] = cookieName,
            ["value"] = value,
            ["url"] = url,
            ["path"] = String(args, "path").Length > 0 ? String(args, "path") : "/",
        };
        if (args.TryGetProperty("http_only", out var ho) && ho.ValueKind is JsonValueKind.True or JsonValueKind.False) cookieParam["httpOnly"] = ho.GetBoolean();
        if (args.TryGetProperty("secure", out var sc) && sc.ValueKind is JsonValueKind.True or JsonValueKind.False) cookieParam["secure"] = sc.GetBoolean();
        var sameSite = String(args, "same_site");
        if (sameSite.Length > 0) cookieParam["sameSite"] = sameSite switch { "strict" => "Strict", "lax" => "Lax", _ => "None" };
        if (args.TryGetProperty("expiration_date", out var ed) && ed.ValueKind == JsonValueKind.Number) cookieParam["expires"] = ed.GetDouble();
        var set = await SendCdpAsync(endpoint, "Network.setCookie", cookieParam, token);
        if (!set.TryGetProperty("success", out var ok) || ok.ValueKind != JsonValueKind.True)
            throw new CaptureException("Cookie 设置失败");
        return new
        {
            name = cookieName,
            value,
            domain = targetUri.Host,
            path = cookieParam["path"],
            httpOnly = cookieParam.ContainsKey("httpOnly") && cookieParam["httpOnly"] is true,
            secure = cookieParam.ContainsKey("secure") && cookieParam["secure"] is true,
            sameSite = sameSite switch { "strict" => "Strict", "lax" => "Lax", "no_restriction" => "None", _ => "Unspecified" }
        };
    }

    private static async Task<object> ListFramesAsync(string endpoint, CancellationToken token)
    {
        var raw = await SendCdpAsync(endpoint, "Page.getFrameTree", null, token);
        return FlattenFrameTree(raw)
            .Select(f => new { frame_id = f.FrameId, parent_frame_id = f.ParentFrameId, url = f.Url, document_id = f.DocumentId })
            .ToArray();
    }

    private static async Task<object> EvalAsync(JsonElement args, bool approved, CancellationToken token)
    {
        if (!approved) throw new CaptureException("E_CONFIRM_REQUIRED");
        var (endpoint, tab, _) = await ResolveTargetAsync(args, token);
        var page = await SnapshotAsync(endpoint, token);
        if (!IsAllowedTabUrl(page.Url)) throw new CaptureException("此网址协议或凭据格式不受支持");
        var script = String(args, "script");
        if (script.Trim().Length == 0 || script.Length > 64000) throw new CaptureException("E_TOOL_ARGUMENTS");
        JsonElement callArgs = default;
        var hasArgs = args.TryGetProperty("args", out callArgs) && callArgs.ValueKind != JsonValueKind.Null;
        if (hasArgs && (callArgs.ValueKind != JsonValueKind.Array || callArgs.GetArrayLength() > 64))
            throw new CaptureException("E_TOOL_ARGUMENTS");
        var argsJson = hasArgs ? callArgs.GetRawText() : "[]";
        // 优先按表达式求值（自动 return），语法错误时回退为语句体（对齐 background.js pageScript）。
        string Evaluate(string body)
        {
            var wrapped = "(async (args) => {\n\"use strict\"; try {\nconst value = await (async () => {\n" + body +
                "\n})();\nreturn {ok:true,value: value === undefined ? null : JSON.parse(JSON.stringify(value))};\n" +
                "} catch (error) { return {ok:false,error:String(error)}; }\n})(JSON.parse(" +
                JsonSerializer.Serialize(argsJson) + "))";
            return wrapped;
        }
        var expressionBody = "return (\n" + script + "\n);";
        var frameId = args.TryGetProperty("frame_id", out var fid) && fid.TryGetInt32(out var frame) ? frame : 0;
        await using var session = await CdpSession.ConnectAsync(endpoint, token);
        var contextId = frameId > 0 ? await ResolveFrameContextAsync(session, frameId, token) : 0;
        Dictionary<string, object?> Parameters(string expr)
        {
            var parameters = new Dictionary<string, object?>
            {
                ["expression"] = expr,
                ["awaitPromise"] = true,
                ["returnByValue"] = true,
                ["userGesture"] = true,
            };
            if (frameId > 0) parameters["contextId"] = contextId;
            return parameters;
        }
        // 优先按表达式求值（自动 return）；语法错误时回退为语句体（对齐 Go 扩展桥 pageScript 的两段式）。
        JsonElement raw;
        try
        {
            var first = await session.SendAsync("Runtime.evaluate", Parameters(Evaluate(expressionBody)), token);
            if (first.TryGetProperty("exceptionDetails", out _))
                throw new CaptureException("E_BROWSER_EVAL_FAILED");
            raw = first;
        }
        catch (CaptureException)
        {
            raw = await session.SendAsync("Runtime.evaluate", Parameters(Evaluate(script)), token);
        }
        var normalized = NormalizeEvaluation(raw);
        if (normalized is JsonElement res && res.ValueKind == JsonValueKind.Object)
        {
            if (res.TryGetProperty("ok", out var ok) && ok.ValueKind == JsonValueKind.False)
            {
                var msg = res.TryGetProperty("error", out var e) ? e.GetString() ?? "E_BROWSER_EVAL_FAILED" : "E_BROWSER_EVAL_FAILED";
                throw new CaptureException(msg);
            }
            if (res.TryGetProperty("ok", out ok) && ok.ValueKind == JsonValueKind.True)
            {
                var val = res.TryGetProperty("value", out var v) ? v.Clone() : (object)JsonValueKind.Null;
                return val;
            }
        }
        return normalized;
    }

    private static async Task<(JsonElement Result, PageSnapshot Snapshot)> NavigateAndWaitAsync(
        string endpoint,
        string url,
        PageSnapshot previous,
        bool waitComplete,
        CancellationToken token)
    {
        var result = await SendCdpAsync(endpoint, "Page.navigate", new { url }, token);
        if (result.TryGetProperty("errorText", out var error) &&
            error.ValueKind == JsonValueKind.String &&
            !string.IsNullOrWhiteSpace(error.GetString()))
        {
            throw new CaptureException("E_BROWSER_NAVIGATION_FAILED");
        }
        if (!waitComplete)
        {
            try
            {
                return (result, await SnapshotAsync(endpoint, token));
            }
            catch (CaptureException)
            {
                return (result, previous);
            }
        }
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(8);
        while (DateTime.UtcNow < deadline)
        {
            token.ThrowIfCancellationRequested();
            try
            {
                var current = await SnapshotAsync(endpoint, token);
                if (current.Url != previous.Url ||
                    current.NavigationGeneration != previous.NavigationGeneration)
                {
                    return (result, current);
                }
            }
            catch (CaptureException)
            {
            }
            await Task.Delay(100, token);
        }
        throw new CaptureException("E_BROWSER_NAVIGATION_TIMEOUT");
    }

    private static async Task<PageSnapshot> WaitForNavigationGenerationAsync(
        string endpoint, PageSnapshot previous, bool waitComplete, CancellationToken token)
    {
        if (!waitComplete) return await SnapshotAsync(endpoint, token);
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(8);
        while (DateTime.UtcNow < deadline)
        {
            token.ThrowIfCancellationRequested();
            try
            {
                var current = await SnapshotAsync(endpoint, token);
                if (current.Url != previous.Url || current.NavigationGeneration != previous.NavigationGeneration)
                    return current;
            }
            catch (CaptureException) { }
            await Task.Delay(100, token);
        }
        return await SnapshotAsync(endpoint, token);
    }
}
