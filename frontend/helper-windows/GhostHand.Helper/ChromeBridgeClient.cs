using System.Collections.Concurrent;
using System.Globalization;
using System.IO;
using System.Net.WebSockets;
using System.Net.Http;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace GhostHand.Helper;

/// A bounded Chrome DevTools bridge used when the extension native-messaging
/// connection is unavailable. It never accepts arbitrary protocol method names.
///
/// Every tab is addressed by an opaque target handle and every inspect/act
/// result is bound to the page navigation generation. A document navigation
/// invalidates previously returned element handles, preventing a stale element
/// id from acting on a different page after a redirect or reload.
internal static class ChromeBridgeClient
{
    private const string DebugEndpoint = "http://127.0.0.1:9222";
    private static readonly HttpClient Http = new() { Timeout = TimeSpan.FromSeconds(8) };
    private static readonly TimeSpan CallTimeout = TimeSpan.FromSeconds(12);
    private static readonly ConcurrentDictionary<string, CachedResponse> Responses = new(StringComparer.Ordinal);
    private static readonly ConcurrentDictionary<string, InFlightResponse> InFlight = new(StringComparer.Ordinal);
    private static readonly ConcurrentDictionary<int, ElementBinding> Elements = new();

    private sealed record CachedResponse(string Fingerprint, string Payload, long ExpiresAt);
    private sealed record InFlightResponse(string Fingerprint, Task<CachedResponse> Completion);
    private sealed record BridgeOwner(int ProcessId, long StartTicks, string Browser);
    private sealed record ElementBinding(string Target, string Url, long NavigationGeneration, string Selector, long ExpiresAt);
    private sealed record PageSnapshot(string Url, long NavigationGeneration);
    private sealed record TabSelection(string Endpoint, JsonElement Tab, string Handle);

    public static bool IsAvailable()
    {
        var version = ProbeVersionAsync(CancellationToken.None).GetAwaiter().GetResult();
        if (version is null) return false;
        return (OwnerIsAlive("chrome") && ProductMatches("chrome", version.Value)) ||
               (OwnerIsAlive("edge") && ProductMatches("edge", version.Value));
    }

    /// Start a dedicated, user-data-dir isolated Chrome with the DevTools port
    /// enabled. This is intentionally separate from the user's normal profile so
    /// the bridge never silently reuses or mutates their browser session.
    public static async Task<bool> EnsureControlledBrowserAsync(string browser, CancellationToken token)
    {
        var canonical = NormalizeBrowser(browser);
        var running = await ProbeVersionAsync(token);
        if (running is not null)
        {
            if (!ProductMatches(canonical, running.Value) || !OwnerIsAlive(canonical))
                throw new CaptureException("E_BROWSER_ENDPOINT_CONFLICT");
            return true;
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
                     "--remote-debugging-port=9222",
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
            var owner = new BridgeOwner(process.Id, process.StartTime.ToUniversalTime().Ticks, canonical);
            await File.WriteAllTextAsync(OwnerPath(canonical), JsonSerializer.Serialize(owner), token);
            var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(15);
            while (DateTime.UtcNow < deadline)
            {
                token.ThrowIfCancellationRequested();
                var version = await ProbeVersionAsync(token);
                if (version is not null)
                {
                    if (!ProductMatches(canonical, version.Value))
                        throw new CaptureException("E_BROWSER_ENDPOINT_CONFLICT");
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
        // 变更浏览器状态的标签页动作与页面动作一样必须先取得独立审批；
        // 只读的 `list` 与 `inspect` 不受影响。
        if (!approved && IsMutatingRequest(name, args))
            throw new CaptureException("E_APPROVAL_REQUIRED");
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
        var timeoutMs = args.TryGetProperty("timeout_ms", out var timeoutValue) &&
                        timeoutValue.TryGetInt32(out var requestedTimeout)
            ? Math.Clamp(requestedTimeout, 100, 30000)
            : (int)CallTimeout.TotalMilliseconds;
        timeout.CancelAfter(TimeSpan.FromMilliseconds(timeoutMs));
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
        return name switch
        {
            "browser.tabs" => await TabsAsync(args, token),
            "browser.inspect" => await InspectAsync(args, token),
            "browser.act" => await ActAsync(args, approved, token),
            "browser.eval" => await EvalAsync(args, approved, token),
            _ => throw new CaptureException("E_CAP_UNSUPPORTED")
        };
    }

    /// 判定一次浏览器调用是否会修改用户浏览器状态（需要审批）。
    private static bool IsMutatingRequest(string name, JsonElement args)
    {
        if (name is "browser.act" or "browser.eval") return true;
        if (name != "browser.tabs") return false;
        var action = String(args, "action");
        if (action.Length == 0) action = "list";
        return action is not "list";
    }

    private static async Task<object> TabsAsync(JsonElement args, CancellationToken token)
    {
        var tabs = await ListTabsAsync(token);
        var action = String(args, "action");
        if (action.Length == 0) action = "list";
        switch (action)
        {
            case "list":
            {
                IEnumerable<JsonElement> filtered = tabs;
                var titleFilter = String(args, "title_contains");
                if (titleFilter.Length > 0)
                {
                    filtered = filtered.Where(tab =>
                        (tab.TryGetProperty("title", out var title) ? title.GetString() ?? "" : "")
                        .Contains(titleFilter, StringComparison.OrdinalIgnoreCase));
                }
                var urlFilter = String(args, "url_contains");
                if (urlFilter.Length > 0)
                {
                    filtered = filtered.Where(tab =>
                        (tab.TryGetProperty("url", out var url) ? url.GetString() ?? "" : "")
                        .Contains(urlFilter, StringComparison.OrdinalIgnoreCase));
                }
                if (args.TryGetProperty("index", out var indexValue) &&
                    indexValue.TryGetInt32(out var index) && index >= 0)
                {
                    filtered = filtered.Skip(index).Take(1);
                }
                return new { data = filtered.Select(SanitizeTab).ToArray() };
            }
            case "activate":
            {
                var selection = await ResolveTargetForTabAsync(args, token);
                var targetId = selection.Tab.GetProperty("id").GetString() ?? "";
                using var response = await Http.GetAsync(
                    DebugEndpoint + "/json/activate/" + Uri.EscapeDataString(targetId), token);
                if (!response.IsSuccessStatusCode) throw new CaptureException("E_BROWSER_TAB_NOT_FOUND");
                return new { data = new { activated = true, tab_id = TabId(selection.Tab) } };
            }
            case "open":
            {
                var url = String(args, "url");
                if (url.Length == 0) url = "about:blank";
                if (!IsAllowedTabUrl(url))
                    throw new CaptureException("E_TOOL_ARGUMENTS");
                var (_, opened) = await OpenTabAsync(url, token);
                return new { data = SanitizeTab(opened) };
            }
            case "close":
            {
                var selection = await ResolveTargetForTabAsync(args, token);
                var targetId = selection.Tab.GetProperty("id").GetString() ?? "";
                using var response = await Http.GetAsync(
                    DebugEndpoint + "/json/close/" + Uri.EscapeDataString(targetId), token);
                if (!response.IsSuccessStatusCode) throw new CaptureException("E_BROWSER_TAB_NOT_FOUND");
                return new { data = new { closed = true, tab_id = TabId(selection.Tab) } };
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
                var next = await WaitForNavigationGenerationAsync(selection.Endpoint, page, Bool(args, "wait_complete", true), token);
                return new { data = result, target = selection.Handle, tab_id = TabId(selection.Tab), navigation_generation = next.NavigationGeneration, url = SanitizeUrl(next.Url) };
            }
            case "navigate":
            {
                var url = String(args, "url");
                if (!Uri.TryCreate(url, UriKind.Absolute, out var parsed) || parsed.Scheme is not ("http" or "https"))
                    throw new CaptureException("E_TOOL_ARGUMENTS");
                if (Bool(args, "new_tab", false))
                {
                    var (newEndpoint, newTab) = await OpenTabAsync("about:blank", token);
                    var newPage = await SnapshotWithRetryAsync(newEndpoint, token);
                    var (newResult, newNext) = await NavigateAndWaitAsync(
                        newEndpoint, url, newPage, Bool(args, "wait_complete", true), token);
                    var newRawId = newTab.TryGetProperty("id", out var newId) ? newId.GetString() ?? "" : "";
                    return new
                    {
                        data = newResult,
                        target = TargetHandle(newRawId),
                        tab_id = TabId(newTab),
                        navigation_generation = newNext.NavigationGeneration,
                        url = SanitizeUrl(newNext.Url)
                    };
                }
                var selection = await ResolveTargetForTabAsync(args, token);
                var page = await SnapshotAsync(selection.Endpoint, token);
                var (result, next) = await NavigateAndWaitAsync(
                    selection.Endpoint, url, page, Bool(args, "wait_complete", true), token);
                return new
                {
                    data = result,
                    target = selection.Handle,
                    tab_id = TabId(selection.Tab),
                    navigation_generation = next.NavigationGeneration,
                    url = SanitizeUrl(next.Url)
                };
            }
            default:
                throw new CaptureException("E_TOOL_ARGUMENTS");
        }
    }

    private static async Task<(string Endpoint, JsonElement Tab)> OpenTabAsync(string url, CancellationToken token)
    {
        using var response = await Http.PutAsync(
            DebugEndpoint + "/json/new?" + Uri.EscapeDataString(url), null, token);
        if (!response.IsSuccessStatusCode) throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        using var document = JsonDocument.Parse(await response.Content.ReadAsStringAsync(token));
        var tab = document.RootElement.Clone();
        if (!tab.TryGetProperty("webSocketDebuggerUrl", out var ws) || ws.ValueKind != JsonValueKind.String)
            throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        return (ws.GetString()!, tab);
    }

    private static bool IsAllowedTabUrl(string url) =>
        url == "about:blank" ||
        Uri.TryCreate(url, UriKind.Absolute, out var parsed) && parsed.Scheme is "http" or "https";

    private static async Task<JsonElement[]> ListTabsAsync(CancellationToken token)
    {
        using var response = await Http.GetAsync(DebugEndpoint + "/json/list", token);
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
                var matched = candidates.FirstOrDefault();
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

    private static async Task<object> InspectAsync(JsonElement args, CancellationToken token)
    {
        var (endpoint, _, targetHandle) = await ResolveTargetAsync(args, token);
        var selector = String(args, "selector");
        if (selector.Length == 0) selector = "*";
        if (selector.Length > 512 || selector.Contains('`')) throw new CaptureException("E_TOOL_ARGUMENTS");
        var page = await SnapshotAsync(endpoint, token);
        var maxResults = Math.Clamp(
            args.TryGetProperty("max_results", out var limit) && limit.TryGetInt32(out var parsedLimit)
                ? parsedLimit
                : 100,
            1,
            100);
        var maxDepth = Math.Clamp(
            args.TryGetProperty("max_depth", out var depth) && depth.TryGetInt32(out var parsedDepth)
                ? parsedDepth
                : 4,
            1,
            8);
        var script = "(() => {" +
                     "const roots=Array.from(document.querySelectorAll(" + JsonSerializer.Serialize(selector) + "));" +
                     "const maxDepth=" + maxDepth.ToString(CultureInfo.InvariantCulture) + ";" +
                     "const maxResults=" + maxResults.ToString(CultureInfo.InvariantCulture) + ";" +
                     "const seen=new Set();const out=[];" +
                     "const walk=(el,depth)=>{if(!el||seen.has(el)||out.length>=maxResults)return;seen.add(el);out.push(el);" +
                     "if(depth>=maxDepth)return;for(const child of el.children)walk(child,depth+1);};" +
                     "for(const root of roots){if(out.length>=maxResults)break;walk(root,0);}" +
                     "const path=(el)=>{if(el.id)return '#'+CSS.escape(el.id);const parts=[];" +
                     "for(let cur=el;cur&&cur.nodeType===1&&cur!==document.documentElement;cur=cur.parentElement){" +
                     "let nth=1;for(let sib=cur.previousElementSibling;sib;sib=sib.previousElementSibling)" +
                     "if(sib.tagName===cur.tagName)nth++;parts.unshift(cur.tagName.toLowerCase()+':nth-of-type('+nth+')');}" +
                     "return parts.length?parts.join(' > '):'html';};" +
                     "return out.map((e,i)=>({element_id:String(i+1),selector:path(e),tag:e.tagName.toLowerCase()," +
                     "role:e.getAttribute('role')||'',text:e.matches('input[type=password]')?'[REDACTED]':" +
                     "(e.innerText||e.value||'').slice(0,240),disabled:!!e.disabled}));})()";
        var raw = await SendCdpAsync(endpoint, "Runtime.evaluate",
            new { expression = script, returnByValue = true, userGesture = false }, token);
        var data = NormalizeEvaluation(raw);
        if (data is JsonElement { ValueKind: JsonValueKind.Array } elements)
        {
            var now = Environment.TickCount64;
            foreach (var stale in Elements.Where(pair => pair.Value.ExpiresAt < now).Take(64))
                Elements.TryRemove(stale.Key, out _);
            var rewritten = new List<JsonElement>();
            var index = 0;
            foreach (var element in elements.EnumerateArray())
            {
                var id = NextElementId();
                var boundSelector = element.TryGetProperty("selector", out var selectorProperty) &&
                                    selectorProperty.ValueKind == JsonValueKind.String
                    ? selectorProperty.GetString() ?? selector
                    : selector;
                using var buffer = new MemoryStream();
                using (var writer = new Utf8JsonWriter(buffer))
                {
                    writer.WriteStartObject();
                    foreach (var property in element.EnumerateObject())
                    {
                        if (property.NameEquals("element_id"))
                        {
                            writer.WriteString("element_id", id.ToString(CultureInfo.InvariantCulture));
                        }
                        else if (property.NameEquals("selector"))
                        {
                            continue;
                        }
                        else
                        {
                            property.WriteTo(writer);
                        }
                    }
                    writer.WriteEndObject();
                }
                using var document = JsonDocument.Parse(buffer.ToArray());
                rewritten.Add(document.RootElement.Clone());
                Elements[id] = new ElementBinding(targetHandle, page.Url, page.NavigationGeneration,
                    boundSelector, now + 120_000);
                index++;
            }
            data = JsonSerializer.SerializeToElement(rewritten);
        }
        return new
        {
            data,
            navigation_generation = page.NavigationGeneration,
            url = SanitizeUrl(page.Url)
        };
    }

    private static int NextElementId() => Random.Shared.Next(1, int.MaxValue);

    private static async Task<object> ActAsync(JsonElement args, bool approved, CancellationToken token)
    {
        ValidateMainFrame(args);
        var (endpoint, _, targetHandle) = await ResolveTargetAsync(args, token);
        var action = String(args, "action");
        var page = await SnapshotAsync(endpoint, token);
        ValidateGeneration(args, page);
        if (!approved) throw new CaptureException("E_APPROVAL_REQUIRED");
        if (action == "navigate")
        {
            var url = String(args, "url");
            if (!Uri.TryCreate(url, UriKind.Absolute, out var parsed) || parsed.Scheme is not ("http" or "https"))
                throw new CaptureException("E_TOOL_ARGUMENTS");
            var (result, next) = await NavigateAndWaitAsync(
                endpoint, url, page, Bool(args, "wait_complete", true), token);
            return new
            {
                data = result,
                navigation_generation = next.NavigationGeneration,
                url = SanitizeUrl(next.Url)
            };
        }
        if (action is "reload" or "back" or "forward")
        {
            var method = action switch { "reload" => "Page.reload", "back" => "Page.goBack", _ => "Page.goForward" };
            var result = await SendCdpAsync(endpoint, method, null, token);
            var next = await WaitForNavigationGenerationAsync(endpoint, page, Bool(args, "wait_complete", true), token);
            return new { data = result, navigation_generation = next.NavigationGeneration, url = SanitizeUrl(next.Url) };
        }
        if (action == "wait")
        {
            var waitSelector = String(args, "selector");
            if (waitSelector.Length == 0 || waitSelector.Length > 512) throw new CaptureException("E_TOOL_ARGUMENTS");
            var timeoutMs = Math.Clamp(Number(args, "timeout_ms", 8000), 100, 30000);
            var deadline = DateTime.UtcNow + TimeSpan.FromMilliseconds(timeoutMs);
            while (DateTime.UtcNow < deadline)
            {
                var found = await SendCdpAsync(endpoint, "Runtime.evaluate", new { expression = "!!document.querySelector(" + JsonSerializer.Serialize(waitSelector) + ")", returnByValue = true }, token);
                if (NormalizeEvaluation(found) is JsonElement foundValue && foundValue.ValueKind == JsonValueKind.True)
                    return new { data = new { found = true }, navigation_generation = page.NavigationGeneration, url = SanitizeUrl(page.Url) };
                await Task.Delay(100, token);
            }
            throw new CaptureException("E_BROWSER_WAIT_TIMEOUT");
        }
        if (action == "screenshot")
        {
            var result = await SendCdpAsync(endpoint, "Page.captureScreenshot", new { format = "jpeg", quality = 80 }, token);
            return new { data = result, navigation_generation = page.NavigationGeneration, url = SanitizeUrl(page.Url) };
        }
        if (action == "batch")
        {
            if (!args.TryGetProperty("actions", out var actions) || actions.ValueKind != JsonValueKind.Array || actions.GetArrayLength() > 32)
                throw new CaptureException("E_TOOL_ARGUMENTS");
            var results = new List<object>();
            foreach (var item in actions.EnumerateArray())
                results.Add(await ActAsync(item, approved, token));
            return new { data = results, navigation_generation = page.NavigationGeneration, url = SanitizeUrl(page.Url) };
        }
        if (action is not ("click" or "input" or "scroll")) throw new CaptureException("E_TOOL_ARGUMENTS");
        var selector = String(args, "selector");
        if (selector.Length > 512 || selector.Contains('`')) throw new CaptureException("E_TOOL_ARGUMENTS");
        var elementId = String(args, "element_id");
        if (elementId.Length > 0)
        {
            if (!int.TryParse(elementId, out var id) || !Elements.TryGetValue(id, out var binding))
                throw new CaptureException("E_UI_INSPECT_AGAIN");
            if (binding.ExpiresAt < Environment.TickCount64 || binding.Target != targetHandle ||
                binding.Url != page.Url ||
                binding.NavigationGeneration != page.NavigationGeneration)
            {
                Elements.TryRemove(id, out _);
                throw new CaptureException("E_UI_INSPECT_AGAIN");
            }
            selector = binding.Selector;
        }
        if (selector.Length == 0 && action != "scroll") throw new CaptureException("E_TOOL_ARGUMENTS");
        var value = String(args, "value");
        if (!args.TryGetProperty("value", out _) && args.TryGetProperty("text", out var text) &&
            text.ValueKind == JsonValueKind.String)
        {
            value = text.GetString() ?? string.Empty;
        }
        var script = action switch
        {
            "click" => "document.querySelector(" + JsonSerializer.Serialize(selector) + ")?.click(); true",
            "input" => "(() => { const e=document.querySelector(" + JsonSerializer.Serialize(selector) +
                       "); if(!e) return false; e.focus(); e.value=" + JsonSerializer.Serialize(value) +
                       "; e.dispatchEvent(new Event('input',{bubbles:true})); return true; })()",
            _ => "window.scrollBy(0," + Math.Clamp(
                args.TryGetProperty("distance", out var d) && d.TryGetInt32(out var n) ? n : 600,
                -5000, 5000) + "); true"
        };
        var raw = await SendCdpAsync(endpoint, "Runtime.evaluate",
            new { expression = script, returnByValue = true, userGesture = true }, token);
        return new { data = NormalizeEvaluation(raw), navigation_generation = page.NavigationGeneration, url = SanitizeUrl(page.Url) };
    }

    private static async Task<object> EvalAsync(JsonElement args, bool approved, CancellationToken token)
    {
        if (!approved) throw new CaptureException("E_APPROVAL_REQUIRED");
        ValidateMainFrame(args);
        var (endpoint, _, _) = await ResolveTargetAsync(args, token);
        var page = await SnapshotAsync(endpoint, token);
        ValidateGeneration(args, page);
        var script = String(args, "script");
        if (script.Length == 0 || script.Length > 32768) throw new CaptureException("E_TOOL_ARGUMENTS");
        var expression = script;
        if (args.TryGetProperty("args", out var callArgs) && callArgs.ValueKind != JsonValueKind.Null)
        {
            if (callArgs.ValueKind != JsonValueKind.Array || callArgs.GetArrayLength() > 64)
                throw new CaptureException("E_TOOL_ARGUMENTS");
            expression = "(async (args) => await eval(" + JsonSerializer.Serialize(script) + "))(" +
                         callArgs.GetRawText() + ")";
        }
        var raw = await SendCdpAsync(endpoint, "Runtime.evaluate",
            new { expression, awaitPromise = true, returnByValue = true, userGesture = true }, token);
        return new { data = NormalizeEvaluation(raw), navigation_generation = page.NavigationGeneration, url = SanitizeUrl(page.Url) };
    }

    private static void ValidateGeneration(JsonElement args, PageSnapshot page)
    {
        if (!args.TryGetProperty("navigation_generation", out var gen) || gen.ValueKind == JsonValueKind.Null) return;
        if (gen.ValueKind != JsonValueKind.Number || !gen.TryGetInt64(out var expected))
            throw new CaptureException("E_TOOL_ARGUMENTS");
        if (expected != page.NavigationGeneration)
            throw new CaptureException("E_BROWSER_NAVIGATION_CHANGED");
    }

    private static void ValidateMainFrame(JsonElement args)
    {
        if (!args.TryGetProperty("frame_id", out var frame) || frame.ValueKind == JsonValueKind.Null) return;
        if (frame.ValueKind != JsonValueKind.Number || !frame.TryGetInt32(out var frameId))
            throw new CaptureException("E_TOOL_ARGUMENTS");
        if (frameId != 0) throw new CaptureException("E_CAP_UNSUPPORTED");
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
                // 页面切换期间执行上下文可能短暂不可用，继续在截止时间内重试。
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

    /// A newly created tab briefly exposes a DevTools target before its initial
    /// document is ready. Retry only transient target/evaluation failures so the
    /// caller never observes a false navigation timeout immediately after open.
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

    private static async Task<JsonElement?> ProbeVersionAsync(CancellationToken token)
    {
        try
        {
            using var response = await Http.GetAsync(DebugEndpoint + "/json/version", token);
            if (!response.IsSuccessStatusCode) return null;
            using var doc = JsonDocument.Parse(await response.Content.ReadAsStringAsync(token));
            return doc.RootElement.Clone();
        }
        catch (OperationCanceledException) { throw; }
        catch { return null; }
    }

    private static object NormalizeEvaluation(object raw)
    {
        if (raw is not JsonElement value) return raw;
        if (value.TryGetProperty("exceptionDetails", out _)) throw new CaptureException("E_BROWSER_EVAL_FAILED");
        if (value.TryGetProperty("result", out var result))
        {
            if (result.TryGetProperty("value", out var output))
            {
                var json = output.GetRawText();
                if (json.Length > 256 * 1024) throw new CaptureException("E_BROWSER_RESULT_TOO_LARGE");
                return output.Clone();
            }
            if (result.TryGetProperty("unserializableValue", out var special)) return special.GetString() ?? "";
            if (result.TryGetProperty("description", out var description)) return description.GetString() ?? "";
        }
        return value.Clone();
    }

    private static async Task<JsonElement> SendCdpAsync(string endpoint, string method, object? parameters, CancellationToken token)
    {
        using var socket = new ClientWebSocket();
        socket.Options.KeepAliveInterval = TimeSpan.FromSeconds(5);
        await socket.ConnectAsync(new Uri(endpoint), token);
        var id = Random.Shared.Next(1, int.MaxValue);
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
        args.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString() ?? ""
            : "";

    private static bool Bool(JsonElement args, string name, bool fallback) =>
        args.TryGetProperty(name, out var value) &&
        value.ValueKind is JsonValueKind.True or JsonValueKind.False
            ? value.GetBoolean()
            : fallback;

    private static int Number(JsonElement args, string name, int fallback) =>
        args.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Number && value.TryGetInt32(out var number)
            ? number
            : fallback;

    private static string Fingerprint(string name, JsonElement args, bool approved)
    {
        var raw = name + "\0" + approved + "\0" + args.GetRawText();
        return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(raw)));
    }
}
