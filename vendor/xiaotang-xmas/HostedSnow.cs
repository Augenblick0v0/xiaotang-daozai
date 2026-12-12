using System;
using System.Diagnostics;
using System.Windows.Forms;

internal sealed partial class SnowApplication
{
    private int hostDrive;
    private double hostDriveUntil;
    private string reportedState;

    private bool ApplyHostedOptions(string line)
    {
        string[] parts = (line ?? "").Split(' ');
        int intensity, wind, depth;
        if (parts.Length != 12 || parts[0] != "options"
            || !int.TryParse(parts[1], out intensity) || !int.TryParse(parts[2], out wind)
            || !int.TryParse(parts[3], out depth)) return false;
        settings.Intensity = Math.Max(0, Math.Min(3, intensity));
        settings.WindLevel = Math.Max(0, Math.Min(2, wind));
        int nextDepth = Math.Max(0, Math.Min(3, depth));
        if (settings.SnowDepthLevel != nextDepth)
        {
            settings.SnowDepthLevel = nextDepth;
            foreach (var layer in layers) layer.Floor.SetGroundMaxDepth(settings.GroundSnowDepth);
        }
        settings.Accumulate = parts[4] == "1";
        settings.Lights = parts[5] == "1";
        settings.Tree = parts[6] == "1";
        settings.Snowman = parts[7] == "1";
        settings.PlowBreaksSnowmen = parts[8] == "1";
        settings.HideFullscreen = parts[9] == "1";
        settings.HighFps = parts[10] == "1";
        return parts[11] == "1";
    }

    internal void HostCommand(string command)
    {
        if (closing) return;
        if (command.StartsWith("options ", StringComparison.Ordinal))
        {
            bool paused = ApplyHostedOptions(command);
            if (paused == timer.Enabled) Toggle();
            ReportHostedState();
            return;
        }
        var primary = layers.Find(item => item.Primary);
        switch (command)
        {
            case "clear-snow":
                snow.ClearAccumulation(layers, windows.AllRoofs);
                break;
            case "clear-snowmen":
                settings.BuiltSnowmen.Clear();
                settings.StackBase = settings.StackMiddle = 0;
                snow.Scene.ResetBall();
                settings.Save();
                break;
            case "reset-tree":
                if (primary != null)
                {
                    snow.Scene.SetPosition(primary, SceneItem.Tree, primary.WorkArea.Right);
                    settings.Save();
                }
                break;
            case "shake-tree": if (timer.Enabled && primary != null && settings.Tree) snow.Scene.ShakeTree(primary, snow); break;
            case "move-tree": if (timer.Enabled && settings.Tree) StartPlay(SceneItem.Tree); break;
            case "move-decorations": if (timer.Enabled) StartPlay(SceneItem.None); break;
            case "roll": if (timer.Enabled && settings.Accumulate) StartPlay(SceneItem.Snowball); break;
            case "cancel-play": play.Cancel(); break;
            case "start-plow": if (snow.Plow.Layer == null) StartSnowplow(); break;
            case "stop-plow": StopSnowplow(); break;
            case "left":
            case "right":
                hostDrive = command == "left" ? -1 : 1;
                hostDriveUntil = Elapsed(Stopwatch.GetTimestamp()) + .24;
                break;
        }
        ReportHostedState();
    }

    private void UpdateHostedPlow(float dt, double now, bool obscured)
    {
        if (snow.Plow.Layer == null || obscured || windows.Switching) return;
        bool onDesktop = DesktopPlay.IsDesktopSurface(Native.GetForegroundWindow());
        bool escape = DesktopPlay.EscapeDown;
        if (onDesktop && escape && !plowEscapeDown) { StopSnowplow(); return; }
        plowEscapeDown = escape;
        int direction = now < hostDriveUntil ? hostDrive : 0;
        if (direction == 0 && onDesktop && !DesktopPlay.ModifiersDown())
        {
            bool left = DesktopPlay.KeyDown(Keys.Left) || DesktopPlay.KeyDown(Keys.A);
            bool right = DesktopPlay.KeyDown(Keys.Right) || DesktopPlay.KeyDown(Keys.D);
            direction = (right ? 1 : 0) - (left ? 1 : 0);
        }
        bool snowman = settings.Snowman;
        snow.Plow.Update(dt, direction, snow);
        if (snowman && !settings.Snowman) ReportHosted("snowman-knocked");
    }

    internal void ReportHostedState()
    {
        string state = "state " + (snow.Plow.Layer == null ? "0 " : "1 ") + (play.Active ? "1" : "0");
        if (state == reportedState) return;
        reportedState = state;
        ReportHosted(state);
    }

    private static void ReportHosted(string line)
    {
        try { Console.WriteLine(line); }
        catch (System.IO.IOException) { }
    }
}
