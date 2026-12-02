using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Animation;

namespace GhostHand.Helper;

internal sealed class MusicMarquee : IDisposable
{
    private readonly Window edge;
    private readonly Window banner;
    private readonly Window actions;
    private readonly Border border = new() { BorderThickness = new Thickness(4) };
    private readonly Border capsule = new() { CornerRadius = new CornerRadius(14), Padding = new Thickness(12, 6, 12, 6) };
    private readonly TextBlock badge = new() { FontWeight = FontWeights.SemiBold, Foreground = Brushes.White };
    private readonly Border dot = new() { Width = 8, Height = 8, CornerRadius = new CornerRadius(4), Margin = new Thickness(0, 0, 6, 0) };
    private readonly Border badgeShell = new() { CornerRadius = new CornerRadius(8), Padding = new Thickness(6, 2, 6, 2), HorizontalAlignment = HorizontalAlignment.Left };
    private readonly LinearGradientBrush gradient = new() { StartPoint = new Point(0, 0.5), EndPoint = new Point(1, 0.5) };
    private readonly RotateTransform gradientRotation = new(0, 0.5, 0.5);
    private readonly GradientStop gradientStart = new(Colors.Transparent, 0);
    private readonly GradientStop gradientEnd = new(Colors.Transparent, 1);
    private static readonly SolidColorBrush[] DotColors = [Brush(0xff34d399), Brush(0xff38bdf8), Brush(0xff7dd3fc), Brush(0xfffbbf24)];
    private static readonly SolidColorBrush[] BadgeColors = [Brush(0x664fae91), Brush(0x66369ec4), Brush(0x665d9cbc), Brush(0x668d6319)];
    private readonly RollingLine title = new(15, 22, Brushes.White);
    private readonly RollingLine detail = new(12, 18, new SolidColorBrush(Color.FromRgb(195, 212, 226)));
    private readonly Button toggle;
    public MusicMarquee(Action<string> control)
    {
        edge = WindowFor(border, false, false);
        gradient.GradientStops.Add(gradientStart);
        gradient.GradientStops.Add(gradientEnd);
        gradient.RelativeTransform = gradientRotation;
        border.BorderBrush = gradient;
        capsule.Background = Brush(0xee0c1823);
        var content = new StackPanel();
        var status = new StackPanel { Orientation = Orientation.Horizontal };
        status.Children.Add(dot);
        status.Children.Add(badge);
        badgeShell.Child = status;
        content.Children.Add(badgeShell);
        content.Children.Add(title.View);
        content.Children.Add(detail.View);
        capsule.Child = content;
        banner = WindowFor(capsule, false);
        var buttons = new StackPanel { Orientation = Orientation.Horizontal };
        toggle = MakeButton("❚❚ 暂停");
        var stop = MakeButton("■ 停止");
        toggle.Click += (_, _) => control("toggle");
        stop.Click += (_, _) => control("stop");
        buttons.Children.Add(toggle);
        buttons.Children.Add(stop);
        actions = WindowFor(buttons, true);
    }
    public void Update(bool speech, string mode, string state, string label, string name, string subtitle, long position, long duration, double elapsed, double? taskBottom)
    {
        var paused = state == "paused";
        var area = SystemParameters.WorkArea;
        var width = Math.Max(150, Math.Min(460, area.Width - 170));

        var total = duration > 0 ? " / " + Clock(duration) : "";
        badge.Text = $"{label}  {Clock(position)}{total}";
        var start = speech ? Color.FromRgb(14, 165, 233) : Color.FromRgb(16, 185, 129);
        var end = speech ? Color.FromRgb(245, 158, 11) : Color.FromRgb(6, 182, 212);
        if (state == "buffering") start = end = Color.FromRgb(56, 189, 248);
        var palette = paused ? 3 : state == "buffering" ? 2 : speech ? 1 : 0;
        dot.Background = DotColors[palette];
        badgeShell.Background = BadgeColors[palette];
        toggle.Content = paused ? "▶ 继续" : "❚❚ 暂停";
        title.Update(name, width, paused);
        detail.Update(subtitle, width, paused);
        var left = area.Left + (area.Width - width - 150) / 2;
        var top = Math.Max(area.Top + 10, (taskBottom ?? area.Top) + 8);
        banner.Left = left;
        banner.Top = top;
        actions.Left = left + width + 30;
        actions.Top = top + 8;
        if (!banner.IsVisible) banner.Show();
        if (!actions.IsVisible) actions.Show();
        if (!paused && taskBottom is null && (mode == "full" || mode == "flash_then_banner" && elapsed < 5))
        {
            edge.Left = SystemParameters.VirtualScreenLeft;
            edge.Top = SystemParameters.VirtualScreenTop;
            edge.Width = SystemParameters.VirtualScreenWidth;
            edge.Height = SystemParameters.VirtualScreenHeight;
            gradientStart.Color = start;
            gradientEnd.Color = end;
            gradientRotation.Angle = (elapsed * 80) % 360;
            var pulse = 0.725 + 0.275 * Math.Sin(elapsed * Math.Tau / (state == "buffering" ? 0.9 : 2.4));
            edge.Opacity = pulse * (mode == "full" ? 1 : Math.Clamp((5 - elapsed) * 2, 0, 1));
            if (!edge.IsVisible) edge.Show();
        }
        else edge.Hide();
    }
    private static SolidColorBrush Brush(uint argb)
    {
        var result = new SolidColorBrush(Color.FromArgb((byte)(argb >> 24), (byte)(argb >> 16), (byte)(argb >> 8), (byte)argb));
        result.Freeze();
        return result;
    }

    private static Button MakeButton(string text) => new()
    {
        Content = text, MinWidth = 62, MinHeight = 32, Focusable = false,
        Foreground = Brushes.White, Background = Brush(0xee173042), BorderBrush = Brush(0xff345164),
        Padding = new Thickness(8, 4, 8, 4),
    };

    private static string Clock(long milliseconds) => TimeSpan.FromMilliseconds(Math.Max(0, milliseconds)).ToString(@"mm\:ss");

    private sealed class RollingLine
    {
        public Canvas View { get; }
        private readonly TextBlock first;
        private readonly TextBlock repeat;
        private readonly TranslateTransform shift = new();
        private AnimationClock? clock;
        private string? text;
        private bool paused;

        public RollingLine(double fontSize, double height, Brush brush)
        {
            View = new Canvas { Width = 460, Height = height, ClipToBounds = true };
            first = new TextBlock { Foreground = brush, FontSize = fontSize, TextWrapping = TextWrapping.NoWrap };
            repeat = new TextBlock { Foreground = brush, FontSize = fontSize, TextWrapping = TextWrapping.NoWrap };
            var strip = new Canvas { RenderTransform = shift };
            strip.Children.Add(first);
            strip.Children.Add(repeat);
            View.Children.Add(strip);
        }

        public void Update(string value, double width, bool pause)
        {
            value = value.Replace('\r', ' ').Replace('\n', ' ');
            var rebuild = text != value || View.Width != width;
            if (rebuild)
            {
                text = value;
                View.Width = width;
                first.Text = repeat.Text = value;
                first.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
                shift.ApplyAnimationClock(TranslateTransform.XProperty, null);
                shift.X = 0;
                clock = null;
                if (first.DesiredSize.Width <= width)
                {
                    repeat.Visibility = Visibility.Hidden;
                }
                else
                {
                    repeat.Visibility = Visibility.Visible;
                    var distance = first.DesiredSize.Width + 48;
                    Canvas.SetLeft(repeat, distance);
                    var animation = new DoubleAnimationUsingKeyFrames { RepeatBehavior = RepeatBehavior.Forever };
                    animation.KeyFrames.Add(new DiscreteDoubleKeyFrame(0, KeyTime.FromTimeSpan(TimeSpan.Zero)));
                    animation.KeyFrames.Add(new DiscreteDoubleKeyFrame(0, KeyTime.FromTimeSpan(TimeSpan.FromSeconds(1.2))));
                    animation.KeyFrames.Add(new LinearDoubleKeyFrame(-distance, KeyTime.FromTimeSpan(TimeSpan.FromSeconds(1.2 + distance / 36))));
                    clock = (AnimationClock)animation.CreateClock(true);
                    shift.ApplyAnimationClock(TranslateTransform.XProperty, clock);
                }
            }
            if (rebuild || paused != pause)
            {
                if (pause) clock?.Controller?.Pause();
                else clock?.Controller?.Resume();
                paused = pause;
            }
        }
    }
    public void Hide() { edge.Hide(); banner.Hide(); actions.Hide(); }
    public void Dispose() { edge.Close(); banner.Close(); actions.Close(); }

    private static Window WindowFor(UIElement content, bool hit, bool automaticSize = true)
    {
        var window = new Window
        {
            AllowsTransparency = true, Background = Brushes.Transparent, WindowStyle = WindowStyle.None,
            ResizeMode = ResizeMode.NoResize, ShowInTaskbar = false, ShowActivated = false,
            Focusable = false, Topmost = true, SizeToContent = automaticSize
                ? SizeToContent.WidthAndHeight : SizeToContent.Manual,
            Content = content,
        };
        window.SourceInitialized += (_, _) =>
        {
            var handle = new WindowInteropHelper(window).Handle;
            var styles = GetWindowLongPtr(handle, -20).ToInt64();
            _ = SetWindowLongPtr(handle, -20, new IntPtr(styles | 0x08000000L | 0x80L | (hit ? 0L : 0x20L)));
            _ = SetWindowDisplayAffinity(handle, 0x11);
        };
        return window;
    }
    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")] private static extern IntPtr GetWindowLongPtr(IntPtr window, int index);
    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")] private static extern IntPtr SetWindowLongPtr(IntPtr window, int index, IntPtr value);
    [DllImport("user32.dll")] [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetWindowDisplayAffinity(IntPtr window, uint affinity);
}

