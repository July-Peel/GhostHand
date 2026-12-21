using System.IO;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text.Json;

namespace GhostHand.Helper;

/// Field-level device status collection. A failed probe is represented as
/// `null` plus an entry in `errors`; the helper never substitutes a fabricated
/// zero for CPU, memory, disk, network or battery measurements.
internal static class HelperDeviceStatus
{
    public static object Collect(JsonElement args, CancellationToken token)
    {
        var errors = new List<string>();
        var sampledAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        var battery = Battery(errors);
        var disks = Disks(errors);
        var network = Network(errors);
        var displays = Displays(errors);
        var desktopState = DesktopState(errors);
        var privilege = AccountPrivilege(errors);
        var cpuPct = CpuPercent(errors);
        var memory = Memory(errors);
        var permissions = new
        {
            desktop_helper = true,
            accessibility_ready = TryBoxed(
                () => System.Windows.Automation.AutomationElement.RootElement is not null,
                "accessibility",
                errors),
            browser_bridge_ready = TryBoxed(ChromeBridgeClient.IsAvailable, "browser_bridge", errors)
        };
        return new
        {
            data = new
            {
                device = new
                {
                    platform = "windows",
                    arch = System.Runtime.InteropServices.RuntimeInformation.OSArchitecture.ToString().ToLowerInvariant(),
                    os_version = Environment.OSVersion.VersionString,
                    desktop_state = desktopState,
                    cpu_pct = cpuPct,
                    memory,
                    battery = battery is null ? null : new { percent = battery.Percent, charging = battery.Charging },
                    displays,
                    disks,
                    network,
                    account_privilege = privilege,
                    helper_permissions = permissions
                },
                sampled_at = sampledAt,
                errors
            }
        };
    }

    private sealed record BatteryInfo(int? Percent, bool? Charging);

    private static BatteryInfo? Battery(List<string> errors)
    {
        try
        {
            // `GetSystemPowerStatus` is the same source WinForms wraps; calling it
            // directly keeps the helper free of a WinForms dependency while still
            // reporting a real measurement.
            if (!GetSystemPowerStatus(out var status))
            {
                errors.Add("battery:unavailable");
                return null;
            }
            const byte unknown = 255;
            if (status.BatteryLifePercent == unknown) return null;
            bool? charging = status.ACLineStatus switch
            {
                0 => false,
                1 => true,
                _ => null
            };
            return new BatteryInfo(status.BatteryLifePercent, charging);
        }
        catch (Exception ex)
        {
            errors.Add("battery:" + ex.GetType().Name);
            return null;
        }
    }

    private static object? Disks(List<string> errors)
    {
        try
        {
            return DriveInfo.GetDrives()
                .Where(d => d.IsReady && d.DriveType is DriveType.Fixed or DriveType.Removable)
                .Select(d => new
                {
                    path = d.RootDirectory.FullName,
                    total_bytes = d.TotalSize,
                    free_bytes = d.AvailableFreeSpace,
                    used_bytes = d.TotalSize - d.AvailableFreeSpace,
                    available = true
                })
                .ToArray();
        }
        catch (Exception ex)
        {
            errors.Add("disks:" + ex.GetType().Name);
            return null;
        }
    }

    private static object? Network(List<string> errors)
    {
        try
        {
            var rows = System.Net.NetworkInformation.NetworkInterface.GetAllNetworkInterfaces()
                .Where(n => n.OperationalStatus == System.Net.NetworkInformation.OperationalStatus.Up &&
                            n.NetworkInterfaceType != System.Net.NetworkInformation.NetworkInterfaceType.Loopback)
                .Select(n => new
                {
                    name = n.Name,
                    type = n.NetworkInterfaceType.ToString().ToLowerInvariant(),
                    local_ips = n.GetIPProperties().UnicastAddresses
                        .Select(a => a.Address.ToString())
                        .Where(a => !a.StartsWith("169.254.", StringComparison.Ordinal))
                        .ToArray()
                })
                .ToArray();
            return new { interfaces = rows, local_ips = rows.SelectMany(r => r.local_ips).Distinct().ToArray() };
        }
        catch (Exception ex)
        {
            errors.Add("network:" + ex.GetType().Name);
            return null;
        }
    }

    private static object? Displays(List<string> errors)
    {
        try
        {
            return DesktopCapture.Displays().Select(display => new
            {
                index = display.Index,
                device = display.Handle.ToString("x"),
                primary = display.Primary,
                bounds = new
                {
                    x = (int)display.Bounds.X,
                    y = (int)display.Bounds.Y,
                    width = (int)display.Bounds.Width,
                    height = (int)display.Bounds.Height
                },
                working_area = new
                {
                    x = (int)display.WorkArea.X,
                    y = (int)display.WorkArea.Y,
                    width = (int)display.WorkArea.Width,
                    height = (int)display.WorkArea.Height
                }
            }).ToArray();
        }
        catch (Exception ex)
        {
            errors.Add("displays:" + ex.GetType().Name);
            return null;
        }
    }

    private static string? DesktopState(List<string> errors)
    {
        try
        {
            var locked = HelperOpsHandlers.ActiveConsoleLocked();
            if (locked.HasValue) return locked.Value ? "locked" : "unlocked";
            return DesktopCapture.IsDefaultDesktop() ? "unlocked" : "locked";
        }
        catch (Exception ex)
        {
            errors.Add("desktop:" + ex.GetType().Name);
            return null;
        }
    }

    private static string? AccountPrivilege(List<string> errors)
    {
        try
        {
            using var identity = WindowsIdentity.GetCurrent();
            var principal = new WindowsPrincipal(identity);
            if (identity.IsSystem) return "system";
            if (principal.IsInRole(WindowsBuiltInRole.Administrator)) return "admin";
            return "standard";
        }
        catch (Exception ex)
        {
            errors.Add("account:" + ex.GetType().Name);
            return null;
        }
    }

    private static double? CpuPercent(List<string> errors)
    {
        try
        {
            if (!GetSystemTimes(out var idle0, out var kernel0, out var user0)) return null;
            Thread.Sleep(200);
            if (!GetSystemTimes(out var idle1, out var kernel1, out var user1)) return null;
            var idle = idle1.Value - idle0.Value;
            var kernel = kernel1.Value - kernel0.Value;
            var user = user1.Value - user0.Value;
            var total = kernel + user;
            if (total == 0) return null;
            var busy = total > idle ? total - idle : 0;
            return Math.Clamp(busy * 100.0 / total, 0.0, 100.0);
        }
        catch (Exception ex)
        {
            errors.Add("cpu:" + ex.GetType().Name);
            return null;
        }
    }

    private static object? Memory(List<string> errors)
    {
        try
        {
            var status = new MemoryStatusEx { Length = (uint)Marshal.SizeOf<MemoryStatusEx>() };
            if (!GlobalMemoryStatusEx(ref status))
            {
                errors.Add("memory:unavailable");
                return null;
            }
            return new
            {
                total_bytes = status.TotalPhys,
                available_bytes = status.AvailPhys,
                used_bytes = status.TotalPhys > status.AvailPhys ? status.TotalPhys - status.AvailPhys : 0,
                load_pct = status.MemoryLoad
            };
        }
        catch (Exception ex)
        {
            errors.Add("memory:" + ex.GetType().Name);
            return null;
        }
    }

    private static bool? TryBoxed(Func<bool> probe, string field, List<string> errors)
    {
        try { return probe(); }
        catch (Exception ex)
        {
            errors.Add(field + ":" + ex.GetType().Name);
            return null;
        }
    }

    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    private struct SystemPowerStatus
    {
        public byte ACLineStatus;
        public byte BatteryFlag;
        public byte BatteryLifePercent;
        public byte SystemStatusFlag;
        public int BatteryLifeTime;
        public int BatteryFullLifeTime;
    }

    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    private struct FileTime
    {
        public uint Low;
        public uint High;
        public readonly ulong Value => ((ulong)High << 32) | Low;
    }

    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    private struct MemoryStatusEx
    {
        public uint Length;
        public uint MemoryLoad;
        public ulong TotalPhys;
        public ulong AvailPhys;
        public ulong TotalPageFile;
        public ulong AvailPageFile;
        public ulong TotalVirtual;
        public ulong AvailVirtual;
        public ulong AvailExtendedVirtual;
    }

    [System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError = true)]
    [return: System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.Bool)]
    private static extern bool GetSystemPowerStatus(out SystemPowerStatus status);

    [System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError = true)]
    [return: System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.Bool)]
    private static extern bool GetSystemTimes(out FileTime idle, out FileTime kernel, out FileTime user);

    [System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError = true)]
    [return: System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.Bool)]
    private static extern bool GlobalMemoryStatusEx(ref MemoryStatusEx status);
}
