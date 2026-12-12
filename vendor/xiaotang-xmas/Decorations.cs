using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

/// <summary>
/// 圣诞元素：
///   灯串 — 半埋在任务栏上方的积雪里，灯泡随机呼吸闪烁；
///   雪人 — 坐在主屏幕右侧的积雪上，围巾会随风飘。
/// 都画在“桌面层”，会被窗口挡住，不干扰正常使用。
/// </summary>
internal sealed partial class Decorations
{
    private static readonly Color[] Palette =
    {
        Color.FromArgb(232, 52, 52),    // 红
        Color.FromArgb(255, 196, 64),   // 金
        Color.FromArgb(56, 200, 96),    // 绿
        Color.FromArgb(70, 150, 255),   // 蓝
        Color.FromArgb(255, 236, 200),  // 暖白
    };
    private const int Levels = 5;
    private readonly System.Collections.Generic.Dictionary<float, Bitmap[,]> glows = new System.Collections.Generic.Dictionary<float, Bitmap[,]>();
    private readonly SolidBrush[,] bulbs = new SolidBrush[Palette.Length, Levels];

    internal Decorations(Settings settings)
    {
        this.settings = settings;
        for (int c = 0; c < Palette.Length; c++)
            for (int l = 0; l < Levels; l++)
            {
                float k = .45f + .55f * l / (Levels - 1);
                Color p = Palette[c];
                bulbs[c, l] = new SolidBrush(Color.FromArgb(255, Mix(p.R, k), Mix(p.G, k), Mix(p.B, k)));
            }
    }

    private static int Mix(int v, float k) { return Math.Min(255, (int)(v * k + (k > .9f ? 40 * (k - .9f) * 10 : 0))); }

    private Bitmap[,] Glows(float scale)
    {
        Bitmap[,] set;
        if (glows.TryGetValue(scale, out set)) return set;
        set = new Bitmap[Palette.Length, Levels];
        float radius = 11 * scale;
        int half = (int)Math.Ceiling(radius) + 1, size = half * 2 + 1;
        for (int c = 0; c < Palette.Length; c++)
            for (int l = 0; l < Levels; l++)
            {
                float peak = .08f + .42f * l / (Levels - 1);
                var bmp = new Bitmap(size, size, PixelFormat.Format32bppPArgb);
                var px = new int[size * size];
                for (int y = 0; y < size; y++)
                    for (int x = 0; x < size; x++)
                    {
                        float dx = x - half, dy = y - half, d = (float)Math.Sqrt(dx * dx + dy * dy) / radius;
                        float a = peak * (float)Math.Exp(-d * d * 3.2f);
                        int A = (int)(a * 255);
                        Color p = Palette[c];
                        px[y * size + x] = (A << 24) | ((p.R * A / 255) << 16) | ((p.G * A / 255) << 8) | (p.B * A / 255);
                    }
                var data = bmp.LockBits(new Rectangle(0, 0, size, size), ImageLockMode.WriteOnly, PixelFormat.Format32bppPArgb);
                Marshal.Copy(px, 0, data.Scan0, px.Length);
                bmp.UnlockBits(data);
                set[c, l] = bmp;
            }
        glows.Add(scale, set);
        return set;
    }

    // ---------------- 灯串 ----------------

    internal void DrawLights(Graphics g, ScreenLayer layer, float t)
    {
        if (!settings.Lights) return;
        float s = layer.Scale, left = layer.WorkArea.Left, edge = layer.WorkArea.Bottom, width = layer.WorkArea.Width;
        SnowBank bank = layer.Floor;
        float spacing = 44 * s;
        int count = (int)(width / spacing);
        if (count < 2) return;

        bool treeVisible = settings.Tree && layer.Primary;
        PointF root = treeVisible ? Anchor(layer, SceneItem.Tree) : PointF.Empty;
        if (treeVisible) EnsureTree(s);

        // 电线：跟着雪面起伏，埋在雪里一半
        float step = 6 * s;
        int n = (int)(width / step) + 1;
        var wire = new PointF[n];
        for (int i = 0; i < n; i++)
        {
            float x = Math.Min(width, i * step);
            wire[i] = new PointF(left + x, WireY(bank, x, edge, s));
        }
        var wireClip = g.Save();
        if (treeVisible) ClipTreeFoot(g, root, s);
        using (var pen = new Pen(Color.FromArgb(210, 26, 58, 34), 1.4f * s))
            g.DrawLines(pen, wire);
        g.Restore(wireClip);

        Bitmap[,] glow = Glows(s);
        int gHalf = glow[0, 0].Width / 2, gSize = glow[0, 0].Width;
        using (var socket = new SolidBrush(Color.FromArgb(235, 30, 64, 38)))
            for (int i = 0; i < count; i++)
            {
                float x = (i + .5f) * spacing + (float)Math.Sin(i * 12.9898) * 6 * s;
                float baseY = WireY(bank, x, edge, s);
                int c = i % Palette.Length;
                // 每个灯泡自己的呼吸节奏 + 偶尔整串的“流水”
                double wave = Math.Sin(t * (.7 + .29 * (i % 4)) + i * 1.7) * .6 + Math.Sin(t * 2.1 - i * .45) * .4;
                float bright = (float)(.5 + .5 * wave);
                int level = Math.Max(0, Math.Min(Levels - 1, (int)(bright * Levels)));
                float tilt = ((i % 3) - 1) * 22 + (float)Math.Sin(i * 3.1) * 8;

                var state = g.Save();
                if (treeVisible && Math.Abs(left + x - root.X) < (FirHalf + 15) * s) ClipTreeFoot(g, root, s);
                g.TranslateTransform(left + x, baseY);
                g.RotateTransform(tilt);
                g.DrawImage(glow[c, level], new Rectangle(-gHalf, (int)(-5 * s) - gHalf, gSize, gSize));
                g.FillRectangle(socket, -1.6f * s, -2.4f * s, 3.2f * s, 3f * s);
                g.FillEllipse(bulbs[c, level], -2.3f * s, -8.6f * s, 4.6f * s, 7f * s);
                // 高光
                using (var hi = new SolidBrush(Color.FromArgb(70 + 30 * level, 255, 255, 255)))
                    g.FillEllipse(hi, -1.3f * s, -7.6f * s, 1.3f * s, 2.2f * s);
                g.Restore(state);
            }
    }

    private void ClipTreeFoot(Graphics g, PointF root, float scale)
    {
        int dx = (int)Math.Round(root.X - TreeCanvasHalf * scale), dy = (int)Math.Round(root.Y - TreeCanvasTop * scale);
        g.TranslateTransform(dx, dy);
        g.ExcludeClip(treeFootMask);
        g.TranslateTransform(-dx, -dy);
    }

    private static float WireY(SnowBank bank, float x, float edge, float s)
    {
        return edge - bank.Depth(x) * .55f - 2 * s;
    }

    // ---------------- 雪人 ----------------

    private void DrawSnowman(Graphics g, ScreenLayer layer, Wind wind)
    {
        float s = layer.Scale;
        PointF foot = Anchor(layer, SceneItem.Snowman);
        float t = wind.Time;

        var state = g.Save();
        g.TranslateTransform(foot.X, foot.Y);
        g.ScaleTransform(s, s);
        g.SmoothingMode = SmoothingMode.AntiAlias;

        using (var outline = new Pen(Color.FromArgb(120, 150, 175, 205), 1f))
        using (var coal = new SolidBrush(Color.FromArgb(240, 34, 34, 40)))
        using (var stick = new Pen(Color.FromArgb(240, 96, 64, 40), 1.6f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
        {
            // 手臂（先画，被身体压住）
            g.DrawLine(stick, -9, -38, -24, -48);
            g.DrawLine(stick, -20, -46, -23, -52);
            g.DrawLine(stick, 9, -38, 23, -45);
            g.DrawLine(stick, 19, -43, 24, -38);

            Ball(g, outline, 0, -14, 15);
            Ball(g, outline, 0, -36, 11);
            Ball(g, outline, 0, -54, 8.5f);

            // 纽扣
            for (int i = 0; i < 3; i++) g.FillEllipse(coal, -1.3f, -42 + i * 5.5f, 2.6f, 2.6f);
            // 眼睛、嘴
            g.FillEllipse(coal, -4.2f, -58, 2.4f, 2.4f);
            g.FillEllipse(coal, 1.8f, -58, 2.4f, 2.4f);
            for (int i = 0; i < 5; i++)
            {
                float a = (float)(Math.PI * (.2 + .15 * i));
                g.FillEllipse(coal, (float)Math.Cos(a) * 4.2f - .7f, -54 + (float)Math.Sin(a) * 3.2f - .2f, 1.4f, 1.4f);
            }
            // 胡萝卜鼻子
            using (var carrot = new SolidBrush(Color.FromArgb(255, 245, 130, 40)))
                g.FillPolygon(carrot, new[] { new PointF(0, -55.6f), new PointF(10, -53.6f), new PointF(0, -52.8f) });

            // 围巾：随风飘
            float sway = SnowBank.Clamp(wind.Mean * .9f, -55, 55) + (float)Math.Sin(t * 2.3) * 5;
            using (var red = new SolidBrush(Color.FromArgb(255, 200, 36, 46)))
            using (var stripe = new Pen(Color.FromArgb(220, 255, 240, 240), 1.1f))
            {
                var tail = g.Save();
                g.TranslateTransform(4, -46);
                g.RotateTransform(-sway * .9f - 8);
                g.FillRectangle(red, -2.2f, 0, 4.6f, 13);
                g.DrawLine(stripe, -2.2f, 5, 2.4f, 5);
                g.DrawLine(stripe, -2.2f, 9, 2.4f, 9);
                g.Restore(tail);
                g.FillEllipse(red, -8.6f, -49.2f, 17.2f, 5.4f);
            }

            // 帽子
            var hat = g.Save();
            g.TranslateTransform(0, -61);
            g.RotateTransform(-8 + HatTilt);
            using (var black = new SolidBrush(Color.FromArgb(250, 28, 28, 34)))
            using (var ribbon = new SolidBrush(Color.FromArgb(255, 190, 30, 40)))
            {
                g.FillEllipse(black, -9.5f, -2, 19, 4);
                g.FillRectangle(black, -6, -13, 12, 12);
                g.FillRectangle(ribbon, -6, -4.6f, 12, 2.6f);
                if (HatDepth > .12f)
                    using (var snowCap = new SolidBrush(Color.FromArgb(247, 250, 252, 255)))
                        g.FillEllipse(snowCap, -6.5f, -13.5f - HatDepth, 13, HatDepth + 1);
            }
            g.Restore(hat);
        }
        g.Restore(state);
    }

    private static void Ball(Graphics g, Pen outline, float cx, float cy, float r)
    {
        var rect = new RectangleF(cx - r, cy - r, 2 * r, 2 * r);
        using (var path = new GraphicsPath())
        {
            path.AddEllipse(rect);
            using (var brush = new PathGradientBrush(path))
            {
                brush.CenterPoint = new PointF(cx - r * .35f, cy - r * .4f);
                brush.CenterColor = Color.FromArgb(255, 255, 255, 255);
                brush.SurroundColors = new[] { Color.FromArgb(255, 205, 220, 238) };
                g.FillPath(brush, path);
            }
        }
        g.DrawEllipse(outline, rect);
    }
}
