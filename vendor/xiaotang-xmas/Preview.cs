using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Windows.Forms;

/// <summary>
/// 离线预览（开发调参用）：圣诞桌面.exe --preview [秒数] [输出.png]
/// 在内存里模拟一个“假窗口 + 主屏幕”，不显示任何窗口，跑完把一帧画面存成 PNG。
/// </summary>
internal static class Preview
{
    internal static void Run(string[] args)
    {
        float seconds = args.Length > 1 ? float.Parse(args[1]) : 180;
        string output = args.Length > 2 ? args[2] : "preview.png";
        var settings = Settings.Load();
        var snow = new Snowfall(settings);
        using (var layer = new ScreenLayer(Screen.PrimaryScreen, settings.GroundSnowDepth))
        {
            Rectangle b = layer.Bounds;
            float s = layer.Scale;
            var window = new Rectangle(b.Left + (int)(b.Width * .18f), b.Top + (int)(b.Height * .3f), (int)(b.Width * .42f), (int)(b.Height * .45f));
            var roof = new WindowRoof(window, s, 0) { Exposed = true };
            var roofs = new List<WindowRoof> { roof };
            var occluders = new List<Rectangle> { window };
            snow.Seed(layer);
            var layers = new List<ScreenLayer> { layer };
            for (float t = 0; t < seconds; t += 1 / 30f) snow.Update(1 / 30f, layers, roofs);

            using (var bmp = new Bitmap(b.Width, b.Height, PixelFormat.Format32bppPArgb))
            using (var g = Graphics.FromImage(bmp))
            {
                using (var sky = new LinearGradientBrush(new Point(0, 0), new Point(0, b.Height), Color.FromArgb(18, 30, 58), Color.FromArgb(52, 74, 110)))
                    g.FillRectangle(sky, 0, 0, b.Width, b.Height);
                g.SmoothingMode = SmoothingMode.AntiAlias;
                g.TranslateTransform(-b.Left, -b.Top);
                using (var win = new SolidBrush(Color.FromArgb(40, 42, 48)))
                using (var title = new SolidBrush(Color.FromArgb(58, 60, 68)))
                {
                    g.FillRectangle(win, window);
                    g.FillRectangle(title, window.Left, window.Top, window.Width, 32 * s);
                }
                using (var bar = new SolidBrush(Color.FromArgb(30, 30, 36)))
                    g.FillRectangle(bar, b.Left, layer.WorkArea.Bottom, b.Width, b.Bottom - layer.WorkArea.Bottom);
                snow.Draw(g, layer, roofs, occluders);
                bmp.Save(output, ImageFormat.Png);
            }
        }
    }
}
