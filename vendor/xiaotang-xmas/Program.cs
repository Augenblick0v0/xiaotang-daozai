using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

internal static class Program
{
    [STAThread]
    private static void Main(string[] args)
    {
        if (args.Length > 0 && args[0] == "--apply-update")
        {
            AppUpdate.Apply(args);
            return;
        }
        if (args.Length > 0 && args[0] == "--preview")
        {
            Preview.Run(args);
            return;
        }
        // 岛仔通过专用配置目录和输入管道管理桌面特效的生命周期。
        uint hostProcess = 0;
        bool hosted = args.Length == 3 && args[0] == "--daozai";
        if (args.Length > 0 && args[0] == "--daozai"
            && (!hosted || !uint.TryParse(args[2], out hostProcess) || hostProcess == 0)) return;
        if (hosted) Settings.HostedDirectory = Path.GetFullPath(args[1]);
        bool created;
        using (var instance = new Mutex(true, @"Local\ChristmasDesktopPrototype", out created))
        {
            if (!created)
            {
                if (hosted) Environment.ExitCode = 2;
                return;
            }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            if (hosted) RunHosted(hostProcess);
            else Application.Run(new SnowApplication());
        }
    }

    private static void RunHosted(uint hostProcess)
    {
        using (var input = new StreamReader(Console.OpenStandardInput()))
        using (var dispatcher = new Control())
        {
            string initial = input.ReadLine();
            if (initial == null) return;
            var app = new SnowApplication(hostProcess, initial);
            app.ReportHostedState();
            dispatcher.CreateControl();
            new Thread(() =>
            {
                try
                {
                    string line;
                    while ((line = input.ReadLine()) != null)
                    {
                        string command = line;
                        dispatcher.BeginInvoke(new Action(() => app.HostCommand(command)));
                    }
                }
                catch (IOException) { }
                catch (InvalidOperationException) { }
                try { dispatcher.BeginInvoke(new Action(app.ExitThread)); }
                catch (InvalidOperationException) { }
            }) { IsBackground = true }.Start();
            Application.Run(app);
        }
    }
}

internal sealed partial class SnowApplication : ApplicationContext
{
    private static readonly string[] IntensityNames = { "小雪", "中雪", "大雪", "暴风雪" };
    private static readonly string[] WindNames = { "无风", "微风", "阵风" };
    private static readonly string[] SnowDepthNames = { "薄", "标准", "厚", "特厚" };

    private readonly long started = Stopwatch.GetTimestamp();
    private readonly bool hosted;
    private readonly Settings settings = Settings.Load();
    private readonly DesktopWindows windows;
    private readonly Snowfall snow;
    private readonly DesktopPlay play;
    private SnowplowControls plowControls;
    private bool plowMouseDown, plowEscapeDown;
    private ScreenLayer playLayer, directLayer;
    private SceneItem playTarget, pickedItem, hoveredItem;
    private double hoverStarted;
    private float initialX, grabOffset;
    private readonly List<ScreenLayer> layers = new List<ScreenLayer>();
    private readonly FrameTimer timer = new FrameTimer();
    private readonly ToolStripMenuItem pause;
    private readonly TrayIcons menuIcons;
    private readonly Icon snowflake;
    private readonly NotifyIcon tray;
    private readonly System.Windows.Forms.Timer updateTimer = new System.Windows.Forms.Timer { Interval = 15000 };
    private readonly ToolStripMenuItem checkUpdate = new ToolStripMenuItem("检查更新…");
    private AppUpdate pendingUpdate;
    private bool closing, installing;
    private double lastTick, nextScreenCheck;

    internal SnowApplication(uint hostProcess = 0, string initial = null)
    {
        hosted = hostProcess != 0;
        bool initiallyPaused = hosted && ApplyHostedOptions(initial);
        windows = new DesktopWindows(hostProcess);
        snow = new Snowfall(settings);
        play = new DesktopPlay(BeginDrag, DragTo, EndPlay, point => ItemAt(point) != SceneItem.None, hostProcess);
        play.SetDirectActions(point => DirectHit(SceneItem.Tree, point),
            () => { if (directLayer != null) snow.Scene.ShakeTree(directLayer, snow); },
            point => DirectHit(SceneItem.Snowball, point), BeginDirectRoll);
        UpdateDisplays();
        if (!hosted)
        {
            pause = new ToolStripMenuItem("暂停下雪");
            menuIcons = new TrayIcons();
            snowflake = CreateSnowflake();
            tray = new NotifyIcon { Icon = snowflake, Text = "圣诞桌面 · 点树摇雪，拖雪球堆雪人", ContextMenuStrip = BuildMenu(), Visible = true };
            tray.MouseDoubleClick += (sender, args) => { if (args.Button == MouseButtons.Left) Toggle(); };
            pause.Click += (sender, args) => Toggle();
        }
        timer.Tick += Tick;
        lastTick = Elapsed(Stopwatch.GetTimestamp());
        if (!initiallyPaused) timer.Start();
        updateTimer.Tick += (sender, args) =>
        {
            updateTimer.Interval = 12 * 60 * 60 * 1000;
            if (settings.AutoUpdate && pendingUpdate == null) CheckUpdates(false);
        };
        if (!hosted) updateTimer.Start();
    }

    private ContextMenuStrip BuildMenu()
    {
        var menu = new ContextMenuStrip();
        pause.Image = menuIcons[MenuSymbol.Pause];
        menu.Items.Add(pause);
        menu.Items.Add(new ToolStripSeparator());
        var intensity = Choice("雪量", IntensityNames, () => settings.Intensity, v => settings.Intensity = v);
        intensity.Image = menuIcons[MenuSymbol.Snow];
        intensity.DropDownItems.Add(new ToolStripSeparator());
        intensity.DropDownItems.Add(Check("积雪", () => settings.Accumulate, v => settings.Accumulate = v));
        intensity.DropDownItems.Add("清除积雪", null, (sender, args) =>
        {
            snow.ClearAccumulation(layers, windows.AllRoofs);
            settings.Save();
        });
        menu.Items.Add(intensity);
        var wind = Choice("风力", WindNames, () => settings.WindLevel, v => settings.WindLevel = v);
        wind.Image = menuIcons[MenuSymbol.Wind];
        menu.Items.Add(wind);

        var decorations = new ToolStripMenuItem("桌面装饰", menuIcons[MenuSymbol.Ornament]);
        decorations.DropDownItems.Add(Check("圣诞灯串", () => settings.Lights, v => settings.Lights = v));
        var hatSnowman = Check("戴帽雪人", () => settings.Snowman, v => settings.Snowman = v);
        decorations.DropDownItems.Add(hatSnowman);
        decorations.DropDownItems.Add(Check("圣诞树", () => settings.Tree, v => settings.Tree = v));
        menu.Items.Add(decorations);
        var treePosition = new ToolStripMenuItem("圣诞树位置", menuIcons[MenuSymbol.Location]);
        var corner = treePosition.DropDownItems.Add("靠右下角", null, (sender, args) =>
        {
            var layer = layers.Find(item => item.Primary);
            if (layer == null) return;
            snow.Scene.SetPosition(layer, SceneItem.Tree, layer.WorkArea.Right);
            settings.Save();
        });
        treePosition.DropDownItems.Add("拖动调整…", null, (sender, args) => StartPlay(SceneItem.Tree));
        menu.Items.Add(treePosition);

        var interactions = new ToolStripMenuItem("互动", menuIcons[MenuSymbol.Gamepad]);
        var shake = interactions.DropDownItems.Add("摇一摇树", null, (sender, args) =>
        {
            var layer = layers.Find(item => item.Primary);
            if (layer != null) snow.Scene.ShakeTree(layer, snow);
        });
        var roll = interactions.DropDownItems.Add("滚一个雪球…", null, (sender, args) => StartPlay(SceneItem.Snowball));
        var plow = interactions.DropDownItems.Add("开铲雪车", null, (sender, args) => menu.BeginInvoke(new Action(StartSnowplow)));
        var move = interactions.DropDownItems.Add("挪动装饰…", null, (sender, args) => StartPlay(SceneItem.None));
        var clearBuilt = interactions.DropDownItems.Add("收起手堆的雪人", null, (sender, args) =>
        {
            settings.BuiltSnowmen.Clear();
            settings.StackBase = settings.StackMiddle = 0;
            snow.Scene.ResetBall();
            settings.Save();
        });
        menu.Items.Add(interactions);
        menu.Opening += (sender, args) =>
        {
            play.Cancel();
            bool hasPrimary = timer.Enabled && layers.Exists(item => item.Primary);
            shake.Enabled = hasPrimary && settings.Tree;
            treePosition.Enabled = hasPrimary && settings.Tree;
            hatSnowman.Checked = settings.Snowman;
            ((ToolStripMenuItem)corner).Checked = settings.TreePosition == 1;
            move.Enabled = hasPrimary && (settings.Snowman || settings.Tree || settings.BuiltSnowmen.Count > 0);
            roll.Enabled = hasPrimary && settings.Accumulate;
            plow.Enabled = hasPrimary;
            clearBuilt.Visible = settings.BallProgress > 0 || settings.StackBase > 0 || settings.BuiltSnowmen.Count > 0;
        };
        menu.Closed += (sender, args) =>
        {
            if (args.CloseReason == ToolStripDropDownCloseReason.Keyboard) plowEscapeDown = true;
        };
        menu.Items.Add(new ToolStripSeparator());
        var preferences = new ToolStripMenuItem("设置", menuIcons[MenuSymbol.Settings]);
        preferences.DropDownItems.Add(Choice("积雪厚度", SnowDepthNames, () => settings.SnowDepthLevel, v =>
        {
            settings.SnowDepthLevel = v;
            foreach (var layer in layers) layer.Floor.SetGroundMaxDepth(settings.GroundSnowDepth);
        }));
        preferences.DropDownItems.Add(Check("铲雪车可撞散雪人", () => settings.PlowBreaksSnowmen, v => settings.PlowBreaksSnowmen = v));
        preferences.DropDownItems.Add(Check("全屏时自动隐藏", () => settings.HideFullscreen, v => settings.HideFullscreen = v));
        var highFps = Check("高帧率", () => settings.HighFps, v => settings.HighFps = v);
        highFps.ToolTipText = "分别匹配各屏幕的刷新率。关闭后降低日常飘雪的刷新频率。";
        preferences.DropDownItems.Add(highFps);
        if (!hosted)
        {
            var autostart = new ToolStripMenuItem("开机启动") { Checked = Settings.AutoStart };
            autostart.Click += (sender, args) => { Settings.AutoStart = !autostart.Checked; autostart.Checked = Settings.AutoStart; };
            preferences.DropDownItems.Add(autostart);
            preferences.DropDownItems.Add(new ToolStripSeparator());
            preferences.DropDownItems.Add(Check("自动更新", () => settings.AutoUpdate, v => settings.AutoUpdate = v));
            checkUpdate.ShortcutKeyDisplayString = "v" + AppUpdate.Current.ToString(3);
            checkUpdate.Click += (sender, args) =>
            {
                if (pendingUpdate == null) CheckUpdates(true);
                else if (StartUpdate(true)) ExitThread();
            };
            preferences.DropDownItems.Add(checkUpdate);
        }
        preferences.DropDownItems.Add(new ToolStripSeparator());
        preferences.DropDownItems.Add("开源许可", null, (sender, args) => ShowLicense());
        menu.Items.Add(preferences);
        if (!hosted) menu.Items.Add("退出", menuIcons[MenuSymbol.Exit], (sender, args) => ExitThread());
        TrayMenuStyle.Apply(menu);
        return menu;
    }

    private static void ShowLicense()
    {
        var assembly = typeof(SnowApplication).Assembly;
        using (var notice = new StreamReader(assembly.GetManifestResourceStream("NOTICE")))
        using (var license = new StreamReader(assembly.GetManifestResourceStream("LICENSE")))
        using (var dialog = new Form { Text = "开源许可 · 圣诞桌面", ClientSize = new Size(570, 420),
            StartPosition = FormStartPosition.CenterScreen, MinimizeBox = false })
        {
            dialog.Controls.Add(new TextBox { Dock = DockStyle.Fill, Multiline = true, ReadOnly = true,
                ScrollBars = ScrollBars.Vertical, Text = (notice.ReadToEnd().TrimEnd() + "\n\n" + license.ReadToEnd())
                    .Replace("\r\n", "\n").Replace("\n", Environment.NewLine) });
            dialog.ShowDialog();
        }
    }

    private async void CheckUpdates(bool manual)
    {
        if (!checkUpdate.Enabled || closing) return;
        checkUpdate.Enabled = false;
        checkUpdate.Text = "正在检查更新…";
        try
        {
            var update = await Task.Run(() => AppUpdate.Check());
            if (closing || (!manual && !settings.AutoUpdate)) return;
            pendingUpdate = update;
            if (manual || update != null)
                tray.ShowBalloonTip(4000, "圣诞桌面", update == null ? "当前已是最新版本。" :
                    "新版已下载。" + (settings.AutoUpdate ? "退出时会自动安装，也可以在托盘设置中立即重启更新。" : "可在托盘设置中重启更新。"), ToolTipIcon.Info);
        }
        catch (Exception error)
        {
            if (manual && !closing) tray.ShowBalloonTip(5000, "暂时无法更新", error.Message, ToolTipIcon.Info);
        }
        finally
        {
            if (!closing)
            {
                checkUpdate.Enabled = true;
                checkUpdate.Text = pendingUpdate == null ? "检查更新…" : "重启并更新至 " + pendingUpdate.Version.ToString(3);
            }
        }
    }

    private bool StartUpdate(bool restart)
    {
        try { pendingUpdate.InstallOnExit(restart); installing = true; return true; }
        catch (Exception error)
        {
            if (restart) tray.ShowBalloonTip(5000, "更新未能启动", error.Message, ToolTipIcon.Info);
            pendingUpdate = null;
            checkUpdate.Text = "检查更新…";
            return false;
        }
    }

    protected override void ExitThreadCore()
    {
        closing = true;
        if (!installing && settings.AutoUpdate && pendingUpdate != null) StartUpdate(false);
        base.ExitThreadCore();
    }

    private bool DirectHit(SceneItem item, Point point)
    {
        return directLayer != null && playLayer == null && directLayer.WorkArea.Contains(point)
            && snow.Scene.Hit(directLayer, item, point);
    }

    private bool BeginDirectRoll(Point point)
    {
        if (!DirectHit(SceneItem.Snowball, point)) return false;
        playLayer = directLayer;
        playTarget = SceneItem.Snowball;
        snow.Scene.BeginBall(playLayer);
        pickedItem = SceneItem.Snowball;
        grabOffset = snow.Scene.Anchor(playLayer, pickedItem).X - point.X;
        return true;
    }

    private void StartPlay(SceneItem target)
    {
        play.Cancel();
        playLayer = layers.Find(item => item.Primary);
        if (playLayer == null) return;
        playTarget = target;
        pickedItem = SceneItem.None;
        if (target == SceneItem.Snowball) snow.Scene.BeginBall(playLayer);
        else snow.Scene.Placing(true, target == SceneItem.Tree);
        if (play.Arm()) return;
        EndPlay(false);
        if (tray != null) tray.ShowBalloonTip(3000, "圣诞桌面", "这次未能进入互动，请重新选择托盘动作。", ToolTipIcon.Info);
    }

    private void StartSnowplow()
    {
        var layer = layers.Find(item => item.Primary);
        if (layer == null || !timer.Enabled || closing) return;
        if (plowControls != null)
        {
            plowControls.Activate();
            return;
        }
        play.Cancel();
        snow.Plow.Start(layer);
        if (hosted)
        {
            plowEscapeDown = DesktopPlay.EscapeDown;
            return;
        }
        var controls = new SnowplowControls(layer);
        plowControls = controls;
        plowMouseDown = plowEscapeDown = false;
        controls.FormClosed += delegate
        {
            plowControls = null;
            snow.Plow.Stop();
        };
        controls.Show();
        if (!controls.IsDisposed) controls.Activate();
    }

    private void UpdateSnowplow(float dt, bool obscured)
    {
        var controls = plowControls;
        if (controls == null) return;
        bool menuOpen = tray.ContextMenuStrip.Visible;
        bool input = !obscured && !windows.Switching && !menuOpen;
        bool mouseDown = (Control.MouseButtons & MouseButtons.Left) != 0;
        bool escapeDown = DesktopPlay.EscapeDown;
        bool releasedCar = plowMouseDown && !mouseDown && snow.Plow.Hit(Cursor.Position);
        bool pressedEscape = !plowEscapeDown && escapeDown;
        plowMouseDown = input && mouseDown;
        plowEscapeDown = escapeDown;

        if (obscured)
        {
            if (controls.Visible) controls.Hide();
            return;
        }
        if (!controls.Visible && input) controls.Show();
        IntPtr foreground = input ? Native.GetForegroundWindow() : IntPtr.Zero;
        bool focused = foreground != IntPtr.Zero && foreground == controls.Handle;
        bool onDesktop = !focused && DesktopPlay.IsDesktopSurface(foreground);
        if (onDesktop)
        {
            if (pressedEscape) { StopSnowplow(); return; }
            if (releasedCar) controls.Activate();
        }
        bool canDrive = focused || onDesktop;
        controls.ShowDrivingKeys(canDrive);
        int direction = 0;
        if (canDrive && !DesktopPlay.ModifiersDown())
        {
            bool left = DesktopPlay.KeyDown(Keys.Left) || DesktopPlay.KeyDown(Keys.A);
            bool right = DesktopPlay.KeyDown(Keys.Right) || DesktopPlay.KeyDown(Keys.D);
            direction = (right ? 1 : 0) - (left ? 1 : 0);
        }
        snow.Plow.Update(dt, direction, snow);
    }

    private void StopSnowplow()
    {
        if (plowControls != null) plowControls.Close();
        if (hosted) snow.Plow.Stop();
    }

    private SceneItem ItemAt(Point point)
    {
        if (playLayer == null || !playLayer.WorkArea.Contains(point)) return SceneItem.None;
        if (playTarget != SceneItem.None)
            return snow.Scene.Hit(playLayer, playTarget, point) ? playTarget : SceneItem.None;
        if (snow.Scene.Hit(playLayer, SceneItem.BuiltSnowman, point)) return SceneItem.BuiltSnowman;
        if (snow.Scene.Hit(playLayer, SceneItem.Snowman, point)) return SceneItem.Snowman;
        if (snow.Scene.Hit(playLayer, SceneItem.Tree, point)) return SceneItem.Tree;
        return SceneItem.None;
    }

    private bool BeginDrag(Point point)
    {
        pickedItem = ItemAt(point);
        if (pickedItem == SceneItem.None) return false;
        float anchor = snow.Scene.Anchor(playLayer, pickedItem).X;
        grabOffset = anchor - point.X;
        initialX = pickedItem == SceneItem.Tree
            ? playLayer.WorkArea.Left + settings.TreePosition * playLayer.WorkArea.Width : anchor;
        return true;
    }

    private void DragTo(Point point)
    {
        if (playLayer == null || pickedItem == SceneItem.None) return;
        float x = point.X + grabOffset;
        if (playTarget == SceneItem.Snowball) snow.Scene.RollBall(playLayer, x);
        else snow.Scene.SetPosition(playLayer, pickedItem, x);
    }

    private void EndPlay(bool commit)
    {
        if (playLayer == null) return;
        bool save = commit && pickedItem != SceneItem.None;
        if (playTarget == SceneItem.Snowball)
        {
            if (save) save = snow.Scene.FinishBall(playLayer);
            else snow.Scene.CancelBall(playLayer);
        }
        else
        {
            if (!commit && pickedItem != SceneItem.None) snow.Scene.SetPosition(playLayer, pickedItem, initialX);
            snow.Scene.Placing(false);
        }
        playLayer = null;
        pickedItem = SceneItem.None;
        if (save) settings.Save();
    }

    private ToolStripMenuItem Check(string text, Func<bool> get, Action<bool> set)
    {
        var item = new ToolStripMenuItem(text) { Checked = get() };
        item.Click += (sender, args) =>
        {
            set(!get());
            item.Checked = get();
            settings.Save();
        };
        return item;
    }

    private ToolStripMenuItem Choice(string text, string[] names, Func<int> get, Action<int> set)
    {
        var parent = new ToolStripMenuItem(text) { ShortcutKeyDisplayString = names[get()] };
        var options = new ToolStripMenuItem[names.Length];
        for (int i = 0; i < names.Length; i++)
        {
            int value = i;
            var item = options[i] = new ToolStripMenuItem(names[i]) { Checked = get() == i };
            item.Click += (sender, args) =>
            {
                set(value);
                parent.ShortcutKeyDisplayString = names[get()];
                foreach (var option in options) option.Checked = option == item;
                settings.Save();
            };
            parent.DropDownItems.Add(item);
        }
        return parent;
    }

    private static Icon CreateSnowflake()
    {
        using (var pixels = new Bitmap(32, 32))
        using (var g = Graphics.FromImage(pixels))
        using (var ink = new Pen(Color.White, 2.2f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
        using (var blue = new SolidBrush(Color.FromArgb(39, 105, 159)))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.FillEllipse(blue, 1, 1, 30, 30);
            for (int arm = 0; arm < 6; arm++)
            {
                var state = g.Save();
                g.TranslateTransform(16, 16);
                g.RotateTransform(arm * 60);
                g.DrawLine(ink, 0, 0, 0, -10);
                g.DrawLines(ink, new[] { new Point(-3, -8), new Point(0, -5), new Point(3, -8) });
                g.Restore(state);
            }
            IntPtr handle = pixels.GetHicon();
            try
            {
                using (var icon = Icon.FromHandle(handle)) return (Icon)icon.Clone();
            }
            finally { Native.DestroyIcon(handle); }
        }
    }

    private void Toggle()
    {
        if (timer.Enabled)
        {
            play.Cancel();
            if (plowControls != null) plowControls.Hide();
            timer.Stop();
            foreach (var layer in layers) layer.Hide();
        }
        else
        {
            lastTick = Elapsed(Stopwatch.GetTimestamp());
            timer.Start();
        }
        if (pause != null)
        {
            pause.Text = timer.Enabled ? "暂停下雪" : "继续下雪";
            pause.Image = menuIcons[timer.Enabled ? MenuSymbol.Pause : MenuSymbol.Resume];
        }
    }

    private void UpdateDisplays()
    {
        Screen[] screens = Screen.AllScreens;
        for (int i = layers.Count - 1; i >= 0; --i)
        {
            ScreenLayer layer = layers[i];
            uint dpi = Native.GetDpiForWindow(layer.Handle);
            if ((dpi == 0 || Math.Abs(dpi / 96f - layer.Scale) < .01f)
                && screens.Any(screen => layer.Matches(screen) && screen.Primary == layer.Primary))
            {
                layer.RefreshDisplayRate();
                continue;
            }
            if (layer == playLayer) play.Cancel();
            if (layer == snow.Plow.Layer) StopSnowplow();
            layer.Dispose();
            layers.RemoveAt(i);
        }
        foreach (Screen screen in screens)
        {
            if (layers.Any(existing => existing.Matches(screen))) continue;
            var layer = new ScreenLayer(screen, settings.GroundSnowDepth);
            layers.Add(layer);
            snow.Seed(layer);
        }
    }

    private double Elapsed(long timestamp)
    {
        return (timestamp - started) / (double)Stopwatch.Frequency;
    }

    private void RefreshDisplays(double now)
    {
        UpdateDisplays();
        DesktopAttachment desktop = DesktopAttachment.Find();
        foreach (var layer in layers) layer.UpdateDesktop(desktop);
        nextScreenCheck = now + 1;
    }

    private void Tick(object sender, EventArgs args)
    {
        double now = Elapsed(Stopwatch.GetTimestamp());
        float dt = (float)Math.Min(.07, now - lastTick);
        lastTick = now;
        if (nextScreenCheck == 0) RefreshDisplays(now);

        windows.Update(now, dt, layers, snow);
        ScreenLayer primary = layers.Find(layer => layer.Primary);
        bool primaryHidden = primary != null && settings.HideFullscreen
            && primary.HideForFullscreen(windows.IsFullscreen(primary), windows.Switching, now);
        if (hosted) UpdateHostedPlow(dt, now, primaryHidden);
        else UpdateSnowplow(dt, primaryHidden);
        directLayer = windows.Switching || (tray != null && tray.ContextMenuStrip.Visible) || primaryHidden || snow.Plow.Layer != null ? null : primary;
        play.Update(directLayer != null);
        SceneItem hover = play.DirectBallHovered ? SceneItem.Snowball : play.DirectTreeHovered ? SceneItem.Tree : SceneItem.None;
        if (hover != hoveredItem) { hoveredItem = hover; hoverStarted = now; }
        snow.Scene.HoverHint = now - hoverStarted >= .4 ? hover : SceneItem.None;
        snow.Update(dt, layers, windows.Roofs);
        bool fastWindowLayer = windows.Moving || windows.Switching
            || windows.CollapsingRoofs.Count > 0 || snow.HasWindowParticles();
        bool nativeRate = settings.HighFps || fastWindowLayer || snow.HasFallingSnow();
        long nextFrame = long.MaxValue;
        foreach (var layer in layers)
        {
            bool hidden = layer == primary ? primaryHidden :
                settings.HideFullscreen && layer.HideForFullscreen(windows.IsFullscreen(layer), windows.Switching, now);
            long clock = Stopwatch.GetTimestamp();
            bool fast = !hidden && (nativeRate || layer == playLayer || layer == snow.Plow.Layer);
            if (hidden)
            {
                if (layer == playLayer) play.Cancel();
                layer.Hide();
            }
            if (layer.FrameDeadline(clock, fast) <= clock)
            {
                if (!hidden) layer.Draw(snow, windows, fastWindowLayer, now, layer == playLayer);
                layer.CompleteFrame(Stopwatch.GetTimestamp());
            }
            nextFrame = Math.Min(nextFrame, layer.FrameDeadline(clock, fast));
        }
        if (now >= nextScreenCheck) RefreshDisplays(now);
        if (hosted) ReportHostedState();
        if (nextFrame == long.MaxValue) nextFrame = Stopwatch.GetTimestamp() + Stopwatch.Frequency / 30;
        timer.Schedule(nextFrame);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            closing = true;
            updateTimer.Dispose();
            timer.Dispose();
            play.Dispose();
            StopSnowplow();
            snow.Plow.Dispose();
            if (tray != null)
            {
                tray.Visible = false;
                tray.ContextMenuStrip.Dispose();
                tray.Dispose();
                menuIcons.Dispose();
                snowflake.Dispose();
            }
            foreach (var layer in layers) layer.Dispose();
            windows.Dispose();
        }
        base.Dispose(disposing);
    }
}
