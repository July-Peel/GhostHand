using System.Net.WebSockets;
using System.Text;
using System.Text.Json;

namespace GhostHand.Helper;

/// A bounded Chrome DevTools bridge used when the extension native-messaging
/// connection is unavailable. It never accepts arbitrary protocol method names.
internal static class ChromeBridgeClient
{
    private static readonly HttpClient Http = new() { Timeout = TimeSpan.FromSeconds(8) };

    public static bool IsAvailable()
    {
        try { using var response = Http.GetAsync("http://127.0.0.1:9222/json/version").GetAwaiter().GetResult(); return response.IsSuccessStatusCode; }
        catch { return false; }
    }

    public static async Task<object> ExecuteAsync(string name, JsonElement args, bool approved, CancellationToken token)
    {
        var tabs = await ListTabsAsync(token);
        if (name == "browser.tabs") return new { data = tabs.Select(SanitizeTab).ToArray() };
        var tabId = args.TryGetProperty("tab_id", out var id) && id.TryGetInt32(out var parsed) ? parsed : 0;
        var tab = tabs.FirstOrDefault(t => TabId(t) == tabId) ?? throw new CaptureException("E_BROWSER_TAB_NOT_FOUND");
        if (!tab.TryGetProperty("webSocketDebuggerUrl", out var ws) || ws.ValueKind != JsonValueKind.String) throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");

        return name switch
        {
            "browser.inspect" => new { data = await InspectAsync(ws.GetString()!, args, token) },
            "browser.act" => new { data = await ActAsync(ws.GetString()!, args, token) },
            "browser.eval" => new { data = await EvalAsync(ws.GetString()!, args, approved, token) },
            _ => throw new CaptureException("E_CAP_UNSUPPORTED")
        };
    }

    private static async Task<JsonElement[]> ListTabsAsync(CancellationToken token)
    {
        using var response = await Http.GetAsync("http://127.0.0.1:9222/json/list", token);
        if (!response.IsSuccessStatusCode) throw new CaptureException("E_BROWSER_BRIDGE_UNAVAILABLE");
        using var document = JsonDocument.Parse(await response.Content.ReadAsStringAsync(token));
        return document.RootElement.EnumerateArray().Where(t => t.TryGetProperty("type", out var type) && type.GetString() == "page")
            .Select(t => t.Clone()).ToArray();
    }

    private static object SanitizeTab(JsonElement tab) => new {
        tab_id = TabId(tab),
        window_id = tab.TryGetProperty("windowId", out var win) ? win.GetInt32() : 0,
        title = tab.TryGetProperty("title", out var title) ? (title.GetString() ?? "").[..Math.Min(512, (title.GetString() ?? "").Length)] : "",
        url = tab.TryGetProperty("url", out var url) ? SanitizeUrl(url.GetString() ?? "") : "",
        active = true,
        status = "unknown"
    };

    private static string SanitizeUrl(string raw)
    {
        if (raw.Length > 4096) raw = raw[..4096];
        if (!Uri.TryCreate(raw, UriKind.Absolute, out var uri)) return raw;
        var sensitive = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { "token", "access_token", "refresh_token", "password", "secret", "code", "key" };
        var changed = false;
        var query = string.Join("&", uri.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries).Select(part =>
        {
            var split = part.Split('=', 2);
            var key = Uri.UnescapeDataString(split[0]);
            if (!sensitive.Contains(key)) return part;
            changed = true;
            return Uri.EscapeDataString(key) + "=%5BREDACTED%5D";
        }));
        if (!changed) return raw;
        var builder = new UriBuilder(uri) { Query = query };
        return builder.Uri.ToString();
    }

    private static int TabId(JsonElement tab)
    {
        if (!tab.TryGetProperty("id", out var id)) return 0;
        if (id.TryGetInt32(out var number)) return number;
        // Chrome exposes the target id as a string.  Use a stable bounded hash so
        // the value returned by `browser.tabs` remains valid for the following call.
        var text = id.GetString() ?? "";
        unchecked
        {
            uint hash = 2166136261;
            foreach (var ch in text) { hash ^= ch; hash *= 16777619; }
            return (int)(hash & 0x7fffffff);
        }
    }

    private static async Task<object> InspectAsync(string endpoint, JsonElement args, CancellationToken token)
    {
        var selector = args.TryGetProperty("selector", out var s) ? s.GetString() ?? "*" : "*";
        if (selector.Length > 512 || selector.Contains('`')) throw new CaptureException("E_TOOL_ARGUMENTS");
        var script = "(() => Array.from(document.querySelectorAll(" + JsonSerializer.Serialize(selector) + ")).slice(0,100).map((e,i)=>({element_id:String(i+1),tag:e.tagName.toLowerCase(),role:e.getAttribute('role')||'',text:e.matches('input[type=password]')?'[REDACTED]':(e.innerText||e.value||'').slice(0,240),disabled:!!e.disabled})))()";
        return await EvaluateAsync(endpoint, script, token);
    }

    private static async Task<object> ActAsync(string endpoint, JsonElement args, CancellationToken token)
    {
        var action = args.TryGetProperty("action", out var a) ? a.GetString() ?? "" : "";
        var selector = args.TryGetProperty("selector", out var s) ? s.GetString() ?? "" : "";
        if (selector.Length > 512 || selector.Contains('`')) throw new CaptureException("E_TOOL_ARGUMENTS");
        if (action is "navigate") {
            var url = args.TryGetProperty("url", out var u) ? u.GetString() ?? "" : "";
            if (!Uri.TryCreate(url, UriKind.Absolute, out var parsed) || parsed.Scheme is not ("http" or "https")) throw new CaptureException("E_TOOL_ARGUMENTS");
            return await SendCdpAsync(endpoint, "Page.navigate", new { url }, token);
        }
        if (action is not ("click" or "input" or "scroll")) throw new CaptureException("E_TOOL_ARGUMENTS");
        var value = args.TryGetProperty("value", out var v) ? v.GetString() ?? "" : "";
        var script = action switch {
            "click" => "document.querySelector(" + JsonSerializer.Serialize(selector) + ")?.click(); true",
            "input" => "(() => { const e=document.querySelector(" + JsonSerializer.Serialize(selector) + "); if(!e) return false; e.focus(); e.value=" + JsonSerializer.Serialize(value) + "; e.dispatchEvent(new Event('input',{bubbles:true})); return true; })()",
            _ => "window.scrollBy(0," + Math.Clamp(args.TryGetProperty("distance", out var d) && d.TryGetInt32(out var n) ? n : 600, -5000, 5000) + "); true"
        };
        return await EvaluateAsync(endpoint, script, token);
    }

    private static async Task<object> EvalAsync(string endpoint, JsonElement args, bool approved, CancellationToken token)
    {
        if (!approved) throw new CaptureException("E_APPROVAL_REQUIRED");
        var script = args.TryGetProperty("script", out var s) ? s.GetString() ?? "" : "";
        if (script.Length == 0 || script.Length > 32768) throw new CaptureException("E_TOOL_ARGUMENTS");
        var raw = await SendCdpAsync(endpoint, "Runtime.evaluate", new { expression = script, awaitPromise = true, returnByValue = true, userGesture = true }, token);
        return NormalizeEvaluation(raw);
    }

    private static Task<object> EvaluateAsync(string endpoint, string script, CancellationToken token) =>
        SendCdpAsync(endpoint, "Runtime.evaluate", new { expression = script, returnByValue = true, userGesture = true }, token)
            .ContinueWith(task => NormalizeEvaluation(task.GetAwaiter().GetResult()), token);

    private static object NormalizeEvaluation(object raw)
    {
        if (raw is not JsonElement value) return raw;
        if (value.TryGetProperty("exceptionDetails", out _)) throw new CaptureException("E_BROWSER_EVAL_FAILED");
        if (value.TryGetProperty("result", out var result))
        {
            if (result.TryGetProperty("value", out var output))
            {
                var json = output.GetRawText();
                return json.Length > 256 * 1024 ? throw new CaptureException("E_BROWSER_RESULT_TOO_LARGE") : output.Clone();
            }
            if (result.TryGetProperty("unserializableValue", out var special)) return special.GetString() ?? "";
            if (result.TryGetProperty("description", out var description)) return description.GetString() ?? "";
        }
        return value.Clone();
    }

    private static async Task<object> SendCdpAsync(string endpoint, string method, object parameters, CancellationToken token)
    {
        using var socket = new ClientWebSocket();
        await socket.ConnectAsync(new Uri(endpoint), token);
        var id = Random.Shared.Next(1, int.MaxValue);
        var request = JsonSerializer.SerializeToUtf8Bytes(new { id, method, @params = parameters });
        await socket.SendAsync(request, WebSocketMessageType.Text, true, token);
        var buffer = new byte[64 * 1024];
        using var message = new MemoryStream();
        while (true) {
            var received = await socket.ReceiveAsync(buffer.AsMemory(), token);
            if (received.MessageType == WebSocketMessageType.Close) throw new CaptureException("E_BROWSER_DISCONNECTED");
            if (received.Count > 0) message.Write(buffer, 0, received.Count);
            if (!received.EndOfMessage) continue;
            using var doc = JsonDocument.Parse(message.ToArray());
            message.SetLength(0);
            if (!doc.RootElement.TryGetProperty("id", out var rid) || rid.GetInt32() != id) continue;
            if (doc.RootElement.TryGetProperty("error", out _)) throw new CaptureException("E_BROWSER_EVAL_FAILED");
            return doc.RootElement.TryGetProperty("result", out var value) ? value.Clone() : doc.RootElement.Clone();
        }
    }
}
