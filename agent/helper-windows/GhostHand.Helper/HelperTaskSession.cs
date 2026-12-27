using System.IO;
using System.Runtime.InteropServices;
using System.Text.Json;

namespace GhostHand.Helper;

internal sealed class HelperTaskSession(StreamReader reader, StreamWriter writer, int idleHeartbeatSeconds)
{
    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool LockWorkStation();

    private readonly SemaphoreSlim writeGate = new(1);
    private readonly CancellationTokenSource lifetime = new();
    private TaskCompletionSource? heartbeatReply;
    private int heartbeatId = 1;
    private bool taskActive;
    private CancellationTokenSource? captureCancel;
    private Task? capture;
    private string? captureTask;
    private readonly WindowsTools tools = new();
    private MusicPlayer? audio;

    public async Task RunAsync()
    {
        using var marquee = new TaskMarquee(SendControlAsync);
        using var player = new MusicPlayer(marquee, value => SendAsync(new { jsonrpc = "2.0", method = "audio.state_changed", @params = value }, lifetime.Token));
        audio = player;
        var read = ReadAsync(marquee);
        var heartbeat = HeartbeatAsync();
        try
        {
            await await Task.WhenAny(read, heartbeat);
        }
        finally
        {
            lifetime.Cancel();
            await IgnorePipeFailureAsync(read);
            await IgnorePipeFailureAsync(heartbeat);
            if (capture is Task pending)
            {
                await IgnorePipeFailureAsync(pending);
            }
            writeGate.Dispose();
            lifetime.Dispose();
        }
    }

    private async Task ReadAsync(TaskMarquee marquee)
    {
        while (!lifetime.IsCancellationRequested)
        {
            var line = await reader.ReadLineAsync(lifetime.Token) ??
                throw new EndOfStreamException("GhostHand Core closed the pipe.");
            using var json = JsonDocument.Parse(line);
            var frame = json.RootElement;
            if (frame.GetProperty("jsonrpc").GetString() != "2.0")
            {
                throw new IOException("Invalid GhostHand IPC version.");
            }
            if (frame.TryGetProperty("method", out var method))
            {
                var methodName = method.GetString() ?? "";
                frame.TryGetProperty("params", out var data);
                if (methodName.StartsWith("audio.", StringComparison.Ordinal))
                {
                    var audioId = frame.GetProperty("id").GetInt32();
                    object result;
                    try { result = new { data = audio!.Execute(methodName, data) }; }
                    catch (CaptureException error) { result = new { error = error.Message }; }
                    catch (Exception) { result = new { error = "E_PLAYER_UNAVAILABLE" }; }
                    await SendAsync(new { jsonrpc = "2.0", id = audioId, result }, lifetime.Token);
                    continue;
                }

                // 优先处理不携带 task_id 的运维、浏览器扩展状态查询与 RDP RPC，未知方法返回结构化错误而不中断管道（Doc 08 §4/5/6）。
                if (methodName is "browser.ext_status" or "browser.launch" or "rdp.preflight" or "rdp.unlock" or "rdp.lock"
                    or "helper.restart" or "device.reboot" or "device.wake" or "device.screen_off")
                {
                    var rpcId = frame.TryGetProperty("id", out var idEl) ? idEl.GetInt32() : 0;
                    object rpcResult;
                    try
                    {
                        rpcResult = methodName switch
                        {
                            "browser.ext_status" => HelperOpsHandlers.HandleBrowserExtStatus(data),
                            "browser.launch" => HelperOpsHandlers.HandleBrowserLaunch(data),
                            "rdp.preflight" => HelperOpsHandlers.HandleRdpPreflight(data),
                            "rdp.unlock" => await HelperOpsHandlers.HandleRdpUnlockAsync(data, lifetime.Token),
                            "rdp.lock" => HelperOpsHandlers.HandleRdpLock(),
                            "helper.restart" => HelperOpsHandlers.HandleHelperRestart(data, () => lifetime.Cancel()),
                            "device.reboot" => HelperOpsHandlers.HandleDeviceReboot(data),
                            "device.wake" => HelperOpsHandlers.HandleDeviceWake(),
                            "device.screen_off" => HelperOpsHandlers.HandleDeviceScreenOff(),
                            _ => HelperOpsHandlers.FailOutcome("method_not_supported", "failed", $"Unsupported method: {methodName}")
                        };
                    }
                    catch (Exception ex)
                    {
                        rpcResult = HelperOpsHandlers.FailOutcome("E_INTERNAL", "failed", ex.Message);
                    }
                    if (rpcId != 0)
                    {
                        await SendAsync(new { jsonrpc = "2.0", id = rpcId, result = rpcResult }, lifetime.Token);
                    }
                    continue;
                }

                var task = data.ValueKind == JsonValueKind.Object && data.TryGetProperty("task_id", out var tidProp)
                    ? tidProp.GetString() ?? ""
                    : "";
                switch (methodName)
                {
                    case "task.overlay":
                        var visible = data.GetProperty("visible").GetBoolean();
                        var taskState = data.TryGetProperty("state", out var state) ? state.GetString() ?? "" : "";
                        taskActive = visible && (taskState is "running" or "cancelling");
                        marquee.Update(task, visible, taskState,
                            data.TryGetProperty("title", out var title) ? title.GetString() ?? "" : "设备任务",
                            data.TryGetProperty("step_index", out var step) || data.TryGetProperty("step", out step) ? step.GetInt32() : 0,
                            data.TryGetProperty("step_total", out var total) ? total.GetInt32() : 0,
                            data.TryGetProperty("step_name", out var name) ? name.GetString() ?? "" : "");
                        break;
                    case "desktop.lock":
                        var lockId = frame.GetProperty("id").GetInt32();
                        var error = LockWorkStation() ? "" : "E_INTERNAL";
                        await SendAsync(new { jsonrpc = "2.0", id = lockId, result = new { error } }, lifetime.Token);
                        break;
                    case "screen.capture":
                    case "mcp.call":
                    case "browser.ext_manage":
                    case "browser.ext_install":
                    case "browser.ext_remove_uia":
                    case "browser.ext_close_uia":
                        var id = frame.GetProperty("id").GetInt32();
                        if (capture is { IsCompleted: false })
                        {
                            await SendAsync(new { jsonrpc = "2.0", id, result = new { error = "E_BUSY" } }, lifetime.Token);
                            break;
                        }
                        captureTask = task;
                        capture = ExecuteAsync(marquee, id, task, methodName == "screen.capture" ? null : data.Clone(), methodName);
                        break;
                    case "screen.cancel":
                        if (task == captureTask)
                        {
                            captureCancel?.Cancel();
                        }
                        break;
                    default:
                        if (frame.TryGetProperty("id", out var unknownId))
                        {
                            var unsupported = HelperOpsHandlers.FailOutcome(
                                "method_not_supported", "unsupported", $"Unsupported GhostHand IPC method: {methodName}");
                            await SendAsync(new { jsonrpc = "2.0", id = unknownId.GetInt32(), result = unsupported }, lifetime.Token);
                        }
                        break;
                }
            }
            else if (frame.GetProperty("id").GetInt32() == heartbeatId && frame.GetProperty("result").GetBoolean())
            {
                heartbeatReply?.TrySetResult();
            }
            else
            {
                throw new IOException("Invalid GhostHand heartbeat reply.");
            }
        }
    }

    private async Task HeartbeatAsync()
    {
        while (!lifetime.IsCancellationRequested)
        {
            var active = taskActive || capture is { IsCompleted: false } || audio?.HasPlayback == true;
            await Task.Delay(TimeSpan.FromSeconds(active ? 10 : idleHeartbeatSeconds), lifetime.Token);
            heartbeatReply = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            var id = ++heartbeatId;
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
            deadline.CancelAfter(TimeSpan.FromSeconds(5));
            await SendAsync(new { jsonrpc = "2.0", id, method = "helper.heartbeat", @params = new { } }, deadline.Token);
            await heartbeatReply.Task.WaitAsync(deadline.Token);
        }
    }

    private async Task ExecuteAsync(TaskMarquee marquee, int id, string task, JsonElement? tool, string method)
    {
        using var cancel = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
        captureCancel = cancel;
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancel.Token);
        object result;
        var internalBrowserCall = method.StartsWith("browser.", StringComparison.Ordinal);
        var toolName = internalBrowserCall ? method : tool?.GetProperty("tool_name").GetString();
        timeout.CancelAfter(TimeSpan.FromSeconds(toolName switch
        {
            "shell.exec" when tool is JsonElement shellCall &&
                shellCall.TryGetProperty("arguments", out var shellArgs) =>
                10 + (shellArgs.TryGetProperty("timeout_sec", out var seconds) && seconds.TryGetInt32(out var requested)
                    ? Math.Clamp(requested, 1, 600) : 60),
            "ui.wait_for" => 34,
            "terminal.open" or "app.launch" => 25,
            _ when toolName is not null && toolName.StartsWith("browser.", StringComparison.Ordinal) => 58,
            _ => 20,
        }));
        var screenshot = tool is null || toolName == "screen.observe";
        try
        {
            if (screenshot)
            {
                await audio!.PrepareCaptureAsync(timeout.Token);
                await marquee.PrepareCaptureAsync(task, timeout.Token);
            }
            if (tool is JsonElement call && toolName is not null)
            {
                var approved = call.TryGetProperty("approved", out var approval) && approval.GetBoolean();
                var window = call.TryGetProperty("window_id", out var expected) ? expected.GetString() ?? "" : "";
                var arguments = internalBrowserCall ? call : call.GetProperty("arguments");
                result = await Task.Run(() => tools.CallAsync(task, toolName, arguments, window, approved, timeout.Token), timeout.Token);
            }
            else
            {
                var jpeg = await Task.Run(() => DesktopCapture.CaptureAsync(timeout.Token), timeout.Token);
                result = new { jpeg };
            }
        }
        catch (OperationCanceledException)
        {
            result = new { error = cancel.IsCancellationRequested ? "E_CANCELLED" : "E_TIMEOUT" };
        }
        catch (CaptureException error)
        {
            result = new { error = error.Message };
        }
        catch (Exception error) when (error is UnauthorizedAccessException ||
            error is COMException { HResult: unchecked((int)0x80070005) } ||
            error is System.ComponentModel.Win32Exception { NativeErrorCode: 5 })
        {
            result = new { error = DesktopCapture.IsDefaultDesktop() ? "E_ACCESS_DENIED: " + error.Message : "E_DESKTOP_LOCKED" };
        }
        catch (Exception)
        {
            result = new { error = "E_INTERNAL" };
        }
        finally
        {
            if (screenshot)
            {
                marquee.FinishCapture(task);
                audio?.FinishCapture();
            }
            captureCancel = null;
        }

        try
        {
            if (cancel.IsCancellationRequested)
            {
                result = new { error = "E_CANCELLED" };
            }
            await SendAsync(new { jsonrpc = "2.0", id, result }, lifetime.Token);
        }
        catch (Exception error) when (error is OperationCanceledException or IOException or ObjectDisposedException)
        {
            lifetime.Cancel();
        }
    }

    private async Task SendControlAsync(string id, string action)
    {
        try
        {
            await SendAsync(new { jsonrpc = "2.0", method = "task.control", @params = new { task_id = id, action } }, lifetime.Token);
        }
        catch (Exception error) when (error is OperationCanceledException or IOException or ObjectDisposedException)
        {
            if (!lifetime.IsCancellationRequested)
            {
                lifetime.Cancel();
            }
        }
    }

    private async Task SendAsync(object frame, CancellationToken token)
    {
        await writeGate.WaitAsync(token);
        try
        {
            await writer.WriteLineAsync(JsonSerializer.Serialize(frame).AsMemory(), token);
        }
        finally
        {
            writeGate.Release();
        }
    }

    private static async Task IgnorePipeFailureAsync(Task task)
    {
        try
        {
            await task;
        }
        catch (Exception error) when (error is OperationCanceledException or IOException or JsonException)
        {
            // The original failure is propagated by RunAsync after the other loops stop.
        }
    }
}
