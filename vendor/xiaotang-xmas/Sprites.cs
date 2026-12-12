using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

/// <summary>预渲染的小位图，桌面层可直接混合像素。</summary>
internal sealed class Sprite : IDisposable
{
    private const int SubpixelSteps = 4;
    private const uint ChannelMask = 0x00ff00ff;
    internal readonly Bitmap Image;
    internal readonly int Half, Size;
    private readonly int[] pixels;
    private int[][] shiftedPixels;

    internal Sprite(Bitmap image, int[] pixels = null)
    {
        Image = image;
        Size = image.Width;
        Half = image.Width / 2;
        if (pixels == null)
        {
            pixels = new int[Size * Size];
            var data = image.LockBits(new Rectangle(0, 0, Size, Size), ImageLockMode.ReadOnly, PixelFormat.Format32bppPArgb);
            try { Marshal.Copy(data.Scan0, pixels, 0, pixels.Length); }
            finally { image.UnlockBits(data); }
        }
        this.pixels = pixels;
    }

    internal void Draw(Graphics g, float x, float y)
    {
        g.DrawImage(Image, x - Half, y - Half, Size, Size);
    }

    internal unsafe void DrawPixels(IntPtr target, Rectangle bounds, float x, float y, Rectangle? clip = null)
    {
        // 以四分之一像素移动贴图，低速雪花在高刷新率下也能连续移动。
        int subX = (int)Math.Round(x * SubpixelSteps), subY = (int)Math.Round(y * SubpixelSteps);
        int shiftX = subX & (SubpixelSteps - 1), shiftY = subY & (SubpixelSteps - 1);
        int left = (subX >> 2) - Half - bounds.Left;
        int top = (subY >> 2) - Half - bounds.Top;
        Rectangle visible = clip.HasValue ? Rectangle.Intersect(bounds, clip.Value) : bounds;
        int fromX = Math.Max(0, visible.Left - bounds.Left - left), toX = Math.Min(Size, visible.Right - bounds.Left - left);
        int fromY = Math.Max(0, visible.Top - bounds.Top - top), toY = Math.Min(Size, visible.Bottom - bounds.Top - top);
        if (fromX >= toX || fromY >= toY) return;

        fixed (int* source = Subpixel(shiftX, shiftY))
        {
            uint* input = (uint*)source + fromY * Size + fromX;
            uint* output = (uint*)target.ToPointer() + (top + fromY) * bounds.Width + left + fromX;
            for (int row = fromY; row < toY; row++)
            {
                for (int column = 0; column < toX - fromX; column++)
                {
                    uint color = input[column];
                    if (color == 0) continue;
                    uint background = output[column];
                    if (background != 0)
                    {
                        // 两个通道一组，按预乘透明度做源覆盖混合。
                        uint rest = 256 - (color >> 24);
                        uint rb = ((background & ChannelMask) * rest >> 8) & ChannelMask;
                        uint ag = ((background >> 8 & ChannelMask) * rest >> 8) & ChannelMask;
                        color += rb + (ag << 8);
                    }
                    output[column] = color;
                }
                input += Size;
                output += bounds.Width;
            }
        }
    }

    private int[] Subpixel(int x, int y)
    {
        int phase = y * SubpixelSteps + x;
        if (phase == 0) return pixels;
        if (shiftedPixels == null) shiftedPixels = new int[SubpixelSteps * SubpixelSteps][];
        var shifted = shiftedPixels[phase];
        if (shifted != null) return shifted;
        shifted = new int[pixels.Length];
        for (int row = 0; row < Size; row++)
            for (int col = 0; col < Size; col++)
            {
                int i = row * Size + col;
                uint current = Mix((uint)pixels[i], col == 0 ? 0 : (uint)pixels[i - 1], (uint)x);
                uint above = row == 0 ? 0 : Mix((uint)pixels[i - Size],
                    col == 0 ? 0 : (uint)pixels[i - Size - 1], (uint)x);
                shifted[i] = (int)Mix(current, above, (uint)y);
            }
        return shiftedPixels[phase] = shifted;
    }

    private static uint Mix(uint a, uint b, uint weight)
    {
        uint inverse = SubpixelSteps - weight;
        uint rb = (((a & ChannelMask) * inverse + (b & ChannelMask) * weight) >> 2) & ChannelMask;
        uint ag = (((a >> 8 & ChannelMask) * inverse + (b >> 8 & ChannelMask) * weight) >> 2) & ChannelMask;
        return rb | (ag << 8);
    }

    public void Dispose() { Image.Dispose(); }
}

/// <summary>
/// 一套雪花贴图（按 DPI 缩放生成一套）。
/// 景深分 Buckets 档：0 = 最远（小、暗、略糊），Buckets-1 = 最近（大、亮）。
///   Dots     — 远处雪粒（柔和圆点）
///   Clumps   — 雪团（多个雪晶粘连，真实降雪里最常见的形态）
///   Crystals — 六角枝状雪晶（只在近景出现，带旋转帧）
/// </summary>
internal sealed class SpriteSet : IDisposable
{
    internal const int Buckets = 12, Variants = 3, Turns = 10, CrystalFrom = 7;
    internal readonly float Scale;
    internal readonly Sprite[] Dots = new Sprite[Buckets];
    internal readonly Sprite[,] Clumps = new Sprite[Buckets, Variants];
    internal readonly Sprite[,,] Crystals = new Sprite[Buckets, Variants, Turns];

    /// <summary>该景深档雪花的半径（DIP）。</summary>
    internal static float Radius(int bucket)
    {
        float t = bucket / (Buckets - 1f);
        return .5f + 3.1f * (float)Math.Pow(t, 1.7);
    }

    internal static float Opacity(int bucket)
    {
        return .30f + .62f * bucket / (Buckets - 1f);
    }

    internal SpriteSet(float scale)
    {
        Scale = scale;
        for (int b = 0; b < Buckets; b++)
        {
            float r = Radius(b) * scale, a = Opacity(b);
            // 最近的两档稍微“失焦”，更柔和
            float softness = b >= Buckets - 2 ? 1.25f : 1f;
            Dots[b] = Soft(r * softness, a);
            for (int v = 0; v < Variants; v++)
            {
                Clumps[b, v] = Clump(r, a, b * 31 + v * 7 + 3);
                if (b >= CrystalFrom)
                    for (int turn = 0; turn < Turns; turn++)
                        Crystals[b, v, turn] = Crystal(r * 1.9f, a, v, turn * 60f / Turns);
            }
        }
    }

    // ---------------- 生成 ----------------

    private delegate float Field(float dx, float dy);

    private static Sprite FromField(float radius, Field alphaAt)
    {
        int half = (int)Math.Ceiling(radius) + 2;
        int size = half * 2 + 1;
        var bmp = new Bitmap(size, size, PixelFormat.Format32bppPArgb);
        var pixels = new int[size * size];
        for (int y = 0; y < size; y++)
            for (int x = 0; x < size; x++)
            {
                float a = Math.Max(0, Math.Min(1, alphaAt(x - half, y - half)));
                pixels[y * size + x] = Premultiplied(a, 247, 251, 255);
            }
        var data = bmp.LockBits(new Rectangle(0, 0, size, size), ImageLockMode.WriteOnly, PixelFormat.Format32bppPArgb);
        Marshal.Copy(pixels, 0, data.Scan0, pixels.Length);
        bmp.UnlockBits(data);
        return new Sprite(bmp, pixels);
    }

    private static int Premultiplied(float a, int r, int g, int b)
    {
        int A = (int)(a * 255 + .5f);
        return (A << 24) | ((r * A / 255) << 16) | ((g * A / 255) << 8) | (b * A / 255);
    }

    /// <summary>柔和圆点：亚像素大小时降低总亮度，避免远景雪粒发亮成方块。</summary>
    private static Sprite Soft(float r, float opacity)
    {
        float radius = Math.Max(r, .75f);
        float coverage = Math.Min(1f, r / .9f);
        return FromField(radius * 1.6f, (dx, dy) =>
        {
            float d = (float)Math.Sqrt(dx * dx + dy * dy) / radius;
            return opacity * coverage * (float)Math.Exp(-1.6 * Math.Pow(d, 2.2));
        });
    }

    /// <summary>雪团：几个偏移的小柔球“并”起来，形状不规则。</summary>
    private static Sprite Clump(float r, float opacity, int seed)
    {
        var rnd = new Random(seed);
        int n = 3 + rnd.Next(3);
        var cx = new float[n]; var cy = new float[n]; var cr = new float[n];
        for (int i = 0; i < n; i++)
        {
            double ang = rnd.NextDouble() * Math.PI * 2;
            float dist = (float)rnd.NextDouble() * r * .55f;
            cx[i] = (float)Math.Cos(ang) * dist;
            cy[i] = (float)Math.Sin(ang) * dist;
            cr[i] = Math.Max(.6f, r * (.45f + (float)rnd.NextDouble() * .3f));
        }
        float coverage = Math.Min(1f, r / .9f);
        return FromField(r * 1.7f + 1, (dx, dy) =>
        {
            float keep = 1;
            for (int i = 0; i < n; i++)
            {
                float ex = dx - cx[i], ey = dy - cy[i];
                float d = (float)Math.Sqrt(ex * ex + ey * ey) / cr[i];
                keep *= 1 - .92f * (float)Math.Exp(-1.5 * Math.Pow(d, 2.4));
            }
            return opacity * coverage * (1 - keep);
        });
    }

    /// <summary>六角枝状雪晶（stellar dendrite）：6 条主枝 + 侧枝，60° 对称，所以旋转帧只需覆盖 0–60°。</summary>
    private static Sprite Crystal(float arm, float opacity, int variant, float rotation)
    {
        int half = (int)Math.Ceiling(arm) + 3;
        int size = half * 2 + 1;
        var bmp = new Bitmap(size, size, PixelFormat.Format32bppPArgb);
        using (var g = Graphics.FromImage(bmp))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            g.TranslateTransform(half + .5f, half + .5f);
            g.RotateTransform(rotation);

            // 底下一层淡淡的光晕，让雪晶不至于像“线框”
            using (var glow = new SolidBrush(Color.FromArgb((int)(opacity * 60), 240, 248, 255)))
                g.FillEllipse(glow, -arm * .55f, -arm * .55f, arm * 1.1f, arm * 1.1f);

            float width = Math.Max(.8f, arm * .13f);
            int alpha = (int)(Math.Min(1f, opacity * 1.05f) * 255);
            using (var pen = new Pen(Color.FromArgb(alpha, 250, 253, 255), width) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            using (var thin = new Pen(Color.FromArgb((int)(alpha * .85f), 250, 253, 255), width * .75f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            {
                // 三种形态：枝状 / 蕨叶状 / 扇板状
                float[] at = variant == 0 ? new[] { .38f, .66f } : variant == 1 ? new[] { .3f, .5f, .7f } : new[] { .55f };
                float[] len = variant == 0 ? new[] { .34f, .22f } : variant == 1 ? new[] { .26f, .22f, .15f } : new[] { .3f };
                for (int k = 0; k < 6; k++)
                {
                    var state = g.Save();
                    g.RotateTransform(k * 60);
                    g.DrawLine(pen, 0, 0, 0, -arm);
                    for (int j = 0; j < at.Length; j++)
                    {
                        float y = -arm * at[j], l = arm * len[j];
                        g.DrawLine(thin, 0, y, -l * .866f, y - l * .5f);
                        g.DrawLine(thin, 0, y, l * .866f, y - l * .5f);
                    }
                    g.Restore(state);
                }
                if (variant == 2)
                {
                    var hex = new PointF[6];
                    for (int k = 0; k < 6; k++)
                    {
                        double ang = k * Math.PI / 3;
                        hex[k] = new PointF((float)Math.Sin(ang) * arm * .32f, -(float)Math.Cos(ang) * arm * .32f);
                    }
                    using (var plate = new SolidBrush(Color.FromArgb((int)(alpha * .45f), 245, 250, 255)))
                        g.FillPolygon(plate, hex);
                }
            }
        }
        return new Sprite(bmp);
    }

    public void Dispose()
    {
        foreach (var s in Dots) s.Dispose();
        foreach (var s in Clumps) s.Dispose();
        foreach (var s in Crystals) if (s != null) s.Dispose();
    }
}
