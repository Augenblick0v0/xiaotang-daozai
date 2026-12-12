using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using Microsoft.Win32;

/// <summary>用户设置：保存在 %APPDATA%\ChristmasDesktop\settings.ini，简单 key=value。</summary>
internal sealed class Settings
{
    private static readonly int[] GroundSnowDepths = { 13, 26, 52, 104 };
    // 岛仔管理的实例使用自己的配置目录。
    internal static string HostedDirectory;

    internal int Intensity = 1;      // 0 小雪 1 中雪 2 大雪 3 暴风雪
    internal int WindLevel = 1;      // 0 无风 1 微风 2 阵风
    internal bool Accumulate = true; // 积雪
    internal int SnowDepthLevel = 1; // 0 薄 1 标准 2 厚 3 特厚
    internal bool Lights = true;     // 圣诞灯串
    internal bool Snowman = true;    // 雪人
    internal bool Tree = true;
    internal bool PlowBreaksSnowmen;
    internal float TreePosition = 1f, SnowmanPosition = .86f;
    internal float StackPosition = .55f, StackBase, StackMiddle;
    internal float BallProgress, BallPosition = .55f;
    internal readonly List<float> BuiltSnowmen = new List<float>();
    internal bool HideFullscreen = true;
    internal bool HighFps = true;
    internal bool AutoUpdate = true;

    private const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
    private const string RunName = "ChristmasDesktopSnow";

    // 雪量 -> 生成速率倍数
    internal float SpawnFactor { get { return new[] { .4f, 1f, 1.9f, 3.1f }[Intensity]; } }
    // 风力 -> 风强度（暴风雪额外加风）
    internal float WindFactor { get { return new[] { 0f, .55f, 1f }[WindLevel] + (Intensity == 3 ? .7f : 0f); } }
    internal int GroundSnowDepth { get { return GroundSnowDepths[SnowDepthLevel]; } }

    private static string FilePath
    {
        get
        {
            string directory = HostedDirectory ?? Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "ChristmasDesktop");
            return Path.Combine(directory, "settings.ini");
        }
    }

    internal static Settings Load()
    {
        var s = new Settings();
        try
        {
            if (!File.Exists(FilePath)) return s;
            foreach (string line in File.ReadAllLines(FilePath))
            {
                int eq = line.IndexOf('=');
                if (eq <= 0) continue;
                string key = line.Substring(0, eq).Trim(), value = line.Substring(eq + 1).Trim();
                int n;
                bool on = value == "1" || value.Equals("true", StringComparison.OrdinalIgnoreCase);
                switch (key)
                {
                    case "Intensity": if (int.TryParse(value, out n)) s.Intensity = Math.Max(0, Math.Min(3, n)); break;
                    case "WindLevel": if (int.TryParse(value, out n)) s.WindLevel = Math.Max(0, Math.Min(2, n)); break;
                    case "Accumulate": s.Accumulate = on; break;
                    case "SnowDepthLevel": if (int.TryParse(value, out n)) s.SnowDepthLevel = Math.Max(0, Math.Min(GroundSnowDepths.Length - 1, n)); break;
                    case "Lights": s.Lights = on; break;
                    case "Snowman": s.Snowman = on; break;
                    case "Tree": s.Tree = on; break;
                    case "PlowBreaksSnowmen": s.PlowBreaksSnowmen = on; break;
                    case "TreePosition": s.TreePosition = ReadNumber(value, s.TreePosition, 1); break;
                    case "SnowmanPosition": s.SnowmanPosition = ReadNumber(value, s.SnowmanPosition, 1); break;
                    case "StackPosition": s.StackPosition = ReadNumber(value, s.StackPosition, 1); break;
                    case "StackBase": s.StackBase = ReadNumber(value, 0, 24); break;
                    case "StackMiddle": s.StackMiddle = ReadNumber(value, 0, 24); break;
                    case "BallProgress": s.BallProgress = ReadNumber(value, 0, 1); break;
                    case "BallPosition": s.BallPosition = ReadNumber(value, .55f, 1); break;
                    case "BuiltSnowmen":
                        s.BuiltSnowmen.Clear();
                        foreach (string part in value.Split(','))
                        {
                            float position = ReadNumber(part, -1, 1);
                            if (position >= 0) s.BuiltSnowmen.Add(position);
                        }
                        break;
                    case "HideFullscreen": s.HideFullscreen = on; break;
                    case "HighFps": s.HighFps = on; break;
                    case "AutoUpdate": s.AutoUpdate = on; break;
                }
            }
        }
        catch { }
        return s;
    }

    internal void Save()
    {
        string pending = null;
        try
        {
            string path = FilePath;
            Directory.CreateDirectory(Path.GetDirectoryName(path));
            pending = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
            File.WriteAllLines(pending, new[]
            {
                "Intensity=" + Intensity, "WindLevel=" + WindLevel,
                "Accumulate=" + B(Accumulate), "SnowDepthLevel=" + SnowDepthLevel, "Lights=" + B(Lights), "Snowman=" + B(Snowman),
                "HideFullscreen=" + B(HideFullscreen), "HighFps=" + B(HighFps), "Tree=" + B(Tree),
                "PlowBreaksSnowmen=" + B(PlowBreaksSnowmen),
                "TreePosition=" + Number(TreePosition), "SnowmanPosition=" + Number(SnowmanPosition),
                "StackPosition=" + Number(StackPosition), "StackBase=" + Number(StackBase),
                "StackMiddle=" + Number(StackMiddle), "BuiltSnowmen=" + string.Join(",", BuiltSnowmen.ConvertAll(Number)),
                "BallProgress=" + Number(BallProgress), "BallPosition=" + Number(BallPosition),
                "AutoUpdate=" + B(AutoUpdate)
            });
            if (File.Exists(path)) File.Replace(pending, path, null);
            else File.Move(pending, path);
            pending = null;
        }
        catch { }
        finally
        {
            if (pending != null)
            {
                try { File.Delete(pending); }
                catch (IOException) { }
                catch (UnauthorizedAccessException) { }
            }
        }
    }

    private static string B(bool v) { return v ? "1" : "0"; }

    private static string Number(float value) { return value.ToString("R", CultureInfo.InvariantCulture); }

    private static float ReadNumber(string text, float fallback, float max)
    {
        float value;
        return float.TryParse(text, NumberStyles.Float, CultureInfo.InvariantCulture, out value)
            && value >= 0 && value <= max ? value : fallback;
    }

    internal static bool AutoStart
    {
        get
        {
            try
            {
                using (var key = Registry.CurrentUser.OpenSubKey(RunKey))
                    return key != null && key.GetValue(RunName) != null;
            }
            catch { return false; }
        }
        set
        {
            try
            {
                using (var key = Registry.CurrentUser.CreateSubKey(RunKey))
                {
                    if (value) key.SetValue(RunName, "\"" + System.Windows.Forms.Application.ExecutablePath + "\"");
                    else key.DeleteValue(RunName, false);
                }
            }
            catch { }
        }
    }
}
