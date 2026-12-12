using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Windows.Forms;

internal enum MenuSymbol { Pause, Resume, Snow, Wind, Ornament, Location, Gamepad, Settings, Exit }

internal sealed class TrayIcons : IDisposable
{
    private readonly Bitmap[] images = new Bitmap[Enum.GetValues(typeof(MenuSymbol)).Length];

    internal Bitmap this[MenuSymbol symbol]
    {
        get
        {
            int i = (int)symbol;
            if (images[i] == null) images[i] = Draw(symbol);
            return images[i];
        }
    }

    private static Bitmap Draw(MenuSymbol symbol)
    {
        // 按 24 单位画线，以四倍尺寸保存，供不同缩放比例的菜单复用。
        var image = new Bitmap(96, 96, PixelFormat.Format32bppPArgb);
        using (var g = Graphics.FromImage(image))
        using (var ink = new SolidBrush(SystemInformation.HighContrast ? SystemColors.MenuText : Color.FromArgb(90, 80, 77)))
        using (var pen = new Pen(ink, 1.8f))
        using (var path = new GraphicsPath())
        {
            g.ScaleTransform(4, 4);
            g.SmoothingMode = SmoothingMode.AntiAlias;
            pen.StartCap = pen.EndCap = LineCap.Round;
            pen.LineJoin = LineJoin.Round;
            switch (symbol)
            {
                case MenuSymbol.Pause:
                case MenuSymbol.Resume:
                    g.DrawEllipse(pen, 3, 3, 18, 18);
                    if (symbol == MenuSymbol.Pause)
                    {
                        g.DrawLine(pen, 10, 8.5f, 10, 15.5f);
                        g.DrawLine(pen, 14, 8.5f, 14, 15.5f);
                    }
                    else g.FillPolygon(ink, new[] { new PointF(10, 7.5f), new PointF(16.5f, 12), new PointF(10, 16.5f) });
                    break;
                case MenuSymbol.Snow:
                    g.TranslateTransform(12, 12);
                    for (int arm = 0; arm < 6; arm++)
                    {
                        g.DrawLine(pen, 0, 0, 0, -9.5f);
                        g.DrawLines(pen, new[] { new PointF(-2.7f, -7.7f), new PointF(0, -5.5f), new PointF(2.7f, -7.7f) });
                        g.RotateTransform(60);
                    }
                    break;
                case MenuSymbol.Wind:
                    g.DrawLine(pen, 3, 8.5f, 12.5f, 8.5f);
                    g.DrawBezier(pen, 12.5f, 8.5f, 17, 8.5f, 16, 1.5f, 12, 4);
                    g.DrawLine(pen, 3, 12.5f, 17, 12.5f);
                    g.DrawBezier(pen, 17, 12.5f, 22, 12.5f, 21, 6, 18, 7);
                    g.DrawLine(pen, 5, 16, 13, 16);
                    g.DrawBezier(pen, 13, 16, 17, 16, 16, 22.5f, 12, 20);
                    break;
                case MenuSymbol.Ornament:
                    g.DrawEllipse(pen, 5, 8, 14, 13.5f);
                    g.DrawRectangle(pen, 9.5f, 5.5f, 5, 2.5f);
                    g.DrawBezier(pen, 12, 5.5f, 11.4f, 1.8f, 16, 1.4f, 15.5f, 4);
                    g.DrawArc(pen, 8, 11, 8, 8, 188, 58);
                    break;
                case MenuSymbol.Location:
                    path.AddBezier(12, 21, 10, 18.6f, 5.1f, 13.3f, 5.1f, 9.6f);
                    path.AddBezier(5.1f, 9.6f, 5.1f, .8f, 18.9f, .8f, 18.9f, 9.6f);
                    path.AddBezier(18.9f, 9.6f, 18.9f, 13.3f, 14, 18.6f, 12, 21);
                    g.DrawPath(pen, path);
                    g.DrawEllipse(pen, 9.8f, 7.4f, 4.4f, 4.4f);
                    break;
                case MenuSymbol.Gamepad:
                    path.AddBezier(7, 6.5f, 4.1f, 6.5f, 3.4f, 9.8f, 2.4f, 15.6f);
                    path.AddBezier(2.4f, 15.6f, 1.7f, 20, 5, 20.7f, 8.2f, 16);
                    path.AddLine(8.2f, 16, 15.8f, 16);
                    path.AddBezier(15.8f, 16, 19, 20.7f, 22.3f, 20, 21.6f, 15.6f);
                    path.AddBezier(21.6f, 15.6f, 20.6f, 9.8f, 19.9f, 6.5f, 17, 6.5f);
                    path.CloseFigure();
                    g.DrawPath(pen, path);
                    g.DrawLine(pen, 6.1f, 11.5f, 10.1f, 11.5f);
                    g.DrawLine(pen, 8.1f, 9.5f, 8.1f, 13.5f);
                    g.FillEllipse(ink, 14.2f, 11.6f, 2, 2);
                    g.FillEllipse(ink, 16.5f, 9.2f, 2, 2);
                    break;
                case MenuSymbol.Settings:
                    for (int row = 0; row < 3; row++)
                    {
                        float y = 5.5f + row * 6.5f, knob = row == 1 ? 15.5f : 8.5f;
                        g.DrawLine(pen, 3, y, knob - 2.4f, y);
                        g.DrawLine(pen, knob + 2.4f, y, 21, y);
                        g.DrawEllipse(pen, knob - 2.4f, y - 2.4f, 4.8f, 4.8f);
                    }
                    break;
                case MenuSymbol.Exit:
                    g.DrawLines(pen, new[] { new Point(11, 4), new Point(4, 4), new Point(4, 20), new Point(11, 20) });
                    g.DrawLine(pen, 9, 12, 20, 12);
                    g.DrawLines(pen, new[] { new Point(16, 8), new Point(20, 12), new Point(16, 16) });
                    break;
            }
        }
        return image;
    }

    public void Dispose()
    {
        foreach (var image in images)
            if (image != null) image.Dispose();
    }
}
