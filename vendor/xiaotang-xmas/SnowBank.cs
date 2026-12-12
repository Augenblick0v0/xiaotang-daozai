using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;

/// <summary>
/// 一条积雪：用“高度场”表示（每隔几像素一列）。
/// 物理规则：
///   1. 落雪按质量（截面积）沉积，扩散到相邻几列；
///   2. 休止角松弛：相邻两列坡度超过 ~42° 时，多出的雪滑向低处（和沙堆一样的规则）；
///   3. 两端没有支撑（窗口边缘）：边缘只能留一个小雪檐，多出来的雪累积成“溢出量”，再以雪块形式掉下去；
///   4. 压实/沉降：越接近上限，下沉越快，所以雪层会自然停在一个平衡厚度，而不是无限长高。
/// 所有长度单位是物理像素（已乘 DPI 缩放）。
/// </summary>
internal sealed class SnowBank
{
    private const float Repose = .9f;         // tan(休止角)，约 42°
    private readonly bool hasEnds;
    private readonly float phase, initialFill;
    private float maxDepth;
    private float[] depths, limits, openLimits;
    private PointF[] ridge;
    private float shelterCenter, shelterRadius = -1;
    internal float Step { get; private set; }
    internal float Width { get; private set; }
    internal float Scale { get; private set; }
    internal float SpillLeft, SpillRight;
    internal int Count { get { return depths.Length; } }

    internal SnowBank(float width, float scale, bool hasEnds, float maxDepthDip, float initialFill)
    {
        this.hasEnds = hasEnds;
        maxDepth = maxDepthDip;
        this.initialFill = initialFill;
        phase = (width * .083f) % 6.283f;
        Resize(width, scale);
    }

    internal void Resize(float width, float scale)
    {
        if (width == Width && scale == Scale) return;
        float[] old = depths;
        float oldScale = Scale, oldWidth = Width;
        Width = Math.Max(4, width);
        Scale = scale;
        float gap = (hasEnds ? 4f : 6f) * scale;
        depths = new float[Math.Max(5, Math.Min(640, (int)Math.Ceiling(Width / gap) + 1))];
        limits = new float[depths.Length];
        ridge = new PointF[(depths.Length - 1) * 3 + 1];
        Step = Width / (depths.Length - 1);
        for (int i = 0; i < depths.Length; i++)
        {
            float x = i * Step;
            double p = x / scale;
            // 上限带一点起伏，避免雪堆顶部像被刀切平
            float shape = (float)(.86 + .08 * Math.Sin(p / 31 + phase) + .05 * Math.Sin(p / 12.5 + phase * 1.7) + .03 * Math.Cos(p / 6.1 - phase));
            float taper = 1;
            if (hasEnds)
            {
                float edge = Math.Min(x, Width - x);
                taper = Clamp(edge / (maxDepth * scale * 1.3f), .25f, 1);
            }
            limits[i] = maxDepth * scale * shape * taper;
            float rest = (float)(.8 + .2 * Math.Sin(p / 37 - phase));
            depths[i] = old == null
                ? limits[i] * initialFill * rest
                : Math.Min(limits[i], Interpolate(old, i * (old.Length - 1f) / (depths.Length - 1)) * scale / oldScale);
        }
        if (shelterRadius > 0)
        {
            float center = shelterCenter * Width / oldWidth, radius = shelterRadius * scale / oldScale;
            openLimits = null;
            shelterRadius = 0;
            SetShelter(center, radius);
        }
        else openLimits = null;
        SpillLeft = SpillRight = 0;
    }

    internal void SetGroundMaxDepth(float maxDepthDip)
    {
        if (maxDepthDip == maxDepth) return;
        float ratio = maxDepthDip / maxDepth;
        maxDepth = maxDepthDip;
        for (int i = 0; i < depths.Length; i++)
        {
            limits[i] *= ratio;
            if (openLimits != null) openLimits[i] *= ratio;
            depths[i] = Math.Min(depths[i], limits[i] * 1.15f);
        }
    }

    internal void SetShelter(float center, float radius)
    {
        if (radius == shelterRadius && (radius == 0 || center == shelterCenter)) return;
        bool initial = shelterRadius < 0;
        float shift = center - shelterCenter;
        bool dragging = shelterRadius > 0 && Math.Abs(shift) < radius;
        if (shelterRadius > 0) Array.Copy(openLimits, limits, limits.Length);
        shelterCenter = center;
        shelterRadius = radius;
        if (radius <= 0) return;
        if (openLimits == null) openLimits = (float[])limits.Clone();
        int first = Math.Max(0, (int)Math.Floor((center - radius) / Step));
        int last = Math.Min(depths.Length - 1, (int)Math.Ceiling((center + radius) / Step));
        float leftSnow = 0, rightSnow = 0, groundSum = 0;
        for (int i = first; i <= last; i++)
        {
            // 树干占位，树冠下接雪较少，向外逐渐恢复到露天地面的厚度。
            float x = i * Step - center;
            float t = Clamp((Math.Abs(x) / radius - .15f) / .85f, 0, 1);
            float exposure = t * t * (3 - 2 * t);
            limits[i] = openLimits[i] * exposure;
            groundSum += depths[i];
            if (initial) depths[i] *= exposure;
            float excess = Math.Max(0, depths[i] - limits[i] * 1.15f);
            depths[i] -= excess;
            if (x < 0) leftSnow += excess * Step;
            else rightSnow += excess * Step;
        }
        if (leftSnow + rightSnow <= 0) return;
        // 连续拖动时优先填回刚让开的浅沟。侧面按周围雪深摊开，避免一路推起高墙。
        float shoulder = Math.Max(depths[Math.Max(0, first - 1)], depths[Math.Min(last + 1, depths.Length - 1)]);
        float driftDepth = Math.Max(shoulder, groundSum / (last - first + 1)) + 2 * Scale;
        int middle = (int)Math.Floor(center / Step);
        if (dragging && shift != 0)
        {
            if (shift > 0) { leftSnow += rightSnow; rightSnow = 0; }
            else { rightSnow += leftSnow; leftSnow = 0; }
        }
        float restLeft = SpreadOutward(middle, -1, leftSnow, driftDepth);
        float restRight = SpreadOutward(middle + 1, 1, rightSnow, driftDepth);
        if (restLeft > 0) SpreadOutward(middle + 1, 1, restLeft, driftDepth);
        if (restRight > 0) SpreadOutward(middle, -1, restRight, driftDepth);
    }

    internal float Depth(float x)
    {
        return Interpolate(depths, Clamp(x / Step, 0, depths.Length - 1));
    }

    internal float DepthAt(int i) { return depths[i]; }

    internal float SurfaceDepth(float x)
    {
        float index = Clamp(x / Step, 0, depths.Length - 1);
        int i = (int)index;
        float depth = Smooth(i);
        if (i + 1 == depths.Length) return depth;
        float t = index - i;
        return depth + (Smooth(i + 1) - depth) * t * t * (3 - 2 * t);
    }

    private static float Interpolate(float[] values, float index)
    {
        int i = (int)index;
        return i + 1 < values.Length ? values[i] + (values[i + 1] - values[i]) * (index - i) : values[i];
    }

    /// <summary>沉积质量（单位：像素²）。超过上限 15% 的部分直接丢弃（看成被风吹走）。</summary>
    internal void Deposit(float x, float mass)
    {
        float index = Clamp(x / Step, 0, depths.Length - 1);
        int i = (int)index;
        float f = index - i;
        float excess = Add(i - 1, mass * .2f * (1 - f))
            + Add(i, mass * (.6f * (1 - f) + .2f * f))
            + Add(i + 1, mass * (.6f * f + .2f * (1 - f)))
            + Add(i + 2, mass * .2f * f);
        SpreadSheltered(x, excess);
    }

    private float Add(int i, float mass)
    {
        if (i < 0 || i >= depths.Length) return 0;
        float depth = depths[i] + mass / Step, cap = limits[i] * 1.15f;
        depths[i] = Math.Min(cap, depth);
        return Math.Max(0, depth - cap) * Step;
    }

    private void SpreadSheltered(float x, float mass)
    {
        if (mass <= 0 || shelterRadius <= 0 || Math.Abs(x - shelterCenter) >= shelterRadius) return;
        int col = (int)Math.Round(x / Step);
        if (Math.Abs(x - shelterCenter) < .15f * shelterRadius)
        {
            SpreadOutward(col, -1, mass * .5f);
            SpreadOutward(col + 1, 1, mass * .5f);
        }
        else SpreadOutward(col, x < shelterCenter ? -1 : 1, mass);
    }

    private float SpreadOutward(int col, int direction, float mass, float driftDepth = float.PositiveInfinity)
    {
        // 受树干阻挡的碎雪滑进旁边还有空间的列；树冠外留一小段滚动余量。
        for (; mass > .0001f && col >= 0 && col < depths.Length
            && Math.Abs(col * Step - shelterCenter) < shelterRadius + 24 * Scale; col += direction)
        {
            float room = Math.Max(0, Math.Min(driftDepth, limits[col] * 1.15f) - depths[col]) * Step;
            float moved = Math.Min(room, mass);
            depths[col] += moved / Step;
            mass -= moved;
        }
        return mass;
    }

    internal float Release(int i, float amount)
    {
        float height = Math.Min(depths[i], amount);
        depths[i] -= height;
        return height * Step;
    }

    internal float Shear(float from, float to, bool shallow = false, float retainDepth = 0)
    {
        float left = Clamp(Math.Min(from, to), 0, Width), right = Clamp(Math.Max(from, to), 0, Width);
        if (left == right) return 0;
        int first = (int)Math.Round(left / Step), last = Math.Min(depths.Length - 1, (int)Math.Round(right / Step));
        float removed = 0;
        for (int i = first; i <= last; i++)
        {
            float start = Math.Max(0, (i - .5f) * Step), end = Math.Min(Width, (i + .5f) * Step);
            float overlap = Math.Min(right, end) - Math.Max(left, start);
            if (overlap <= 0) continue;
            float cut = shallow ? Math.Min(3.5f * Scale, depths[i] * .24f) : limits[i] * 1.15f;
            float swept = cut * overlap / (end - start);
            removed += Release(i, Math.Min(swept, Math.Max(0, depths[i] - retainDepth)));
        }
        return removed;
    }

    /// <summary>雪球沿地面滚动时，按扫过各列的长度卷起积雪，返回实际取走的面积。</summary>
    internal float CollectTrail(float fromX, float toX, float radius, float maxMass, Dictionary<int, float> taken)
    {
        float start = Clamp(fromX, 0, Width), end = Clamp(toX, 0, Width);
        if (start == end || radius <= 0 || maxMass <= 0) return 0;

        int first = (int)Math.Round(start / Step), last = (int)Math.Round(end / Step);
        int direction = end > start ? 1 : -1;
        float left = Math.Min(start, end), right = Math.Max(start, end);
        float collected = 0;
        for (int i = first; ; i += direction)
        {
            float overlap = Math.Min(right, (i + .5f) * Step) - Math.Max(left, (i - .5f) * Step);
            if (overlap > 0)
            {
                // 经过一整列最多卷起一个球直径的雪，薄层一次扫净，球满即停。
                float sweptDepth = 2 * radius * overlap / Step;
                float mass = Release(i, Math.Min(sweptDepth, (maxMass - collected) / Step));
                if (mass > 0)
                {
                    float previous;
                    taken.TryGetValue(i, out previous);
                    taken[i] = previous + mass;
                    collected += mass;
                }
            }
            if (i == last || collected >= maxMass) break;
        }
        return collected;
    }

    internal void ReturnTrail(Dictionary<int, float> taken)
    {
        foreach (var column in taken) SpreadSheltered(column.Key * Step, Add(column.Key, column.Value));
        taken.Clear();
    }

    internal void Clear()
    {
        Array.Clear(depths, 0, depths.Length);
        SpillLeft = SpillRight = 0;
    }

    /// <summary>每帧调用：休止角松弛 + 压实。</summary>
    internal void Simulate(float dt, float compaction)
    {
        float maxDiff = Repose * Step;
        float rate = Math.Min(.5f, dt * 14);
        int n = depths.Length;
        for (int pass = 0; pass < 2; pass++)
        {
            for (int i = 0; i < n - 1; i++)
            {
                float d = depths[i] - depths[i + 1];
                if (d > maxDiff)
                {
                    float m = (d - maxDiff) * .5f * rate;
                    if (shelterRadius > 0) m = Math.Min(m, Math.Max(0, limits[i + 1] * 1.15f - depths[i + 1]));
                    depths[i] -= m; depths[i + 1] += m;
                }
                else if (d < -maxDiff)
                {
                    float m = (-d - maxDiff) * .5f * rate;
                    if (shelterRadius > 0) m = Math.Min(m, Math.Max(0, limits[i] * 1.15f - depths[i]));
                    depths[i + 1] -= m; depths[i] += m;
                }
            }
        }
        if (hasEnds)
        {
            // 边缘能撑住的雪檐高度很小，多余的滑落
            float lip = maxDiff * 1.6f;
            if (depths[0] > lip) { float e = (depths[0] - lip) * rate; depths[0] -= e; SpillLeft += e * Step; }
            if (depths[n - 1] > lip) { float e = (depths[n - 1] - lip) * rate; depths[n - 1] -= e; SpillRight += e * Step; }
        }
        for (int i = 0; i < n; i++)
        {
            float h = depths[i];
            if (h <= 0) continue;
            float r = h / limits[i];
            depths[i] = Math.Max(0, h - dt * compaction * h * r * r);
        }
    }

    private float Smooth(int i)
    {
        if (i == 0 || i == depths.Length - 1) return depths[i];
        return .6f * depths[i] + .2f * (depths[i - 1] + depths[i + 1]);
    }

    internal void Draw(Graphics g, float left, float edge, Color top, Color bottom, float depthScale = 1)
    {
        float peak = 0;
        for (int i = 0; i < depths.Length; i++) peak = Math.Max(peak, depths[i]);
        peak *= depthScale;
        if (peak < .7f) return;
        using (var path = new GraphicsPath())
        {
            float x = left, y = edge - Smooth(0) * depthScale;
            ridge[0] = new PointF(x, y);
            for (int i = 1; i < depths.Length; i++)
            {
                float nextY = edge - Smooth(i) * depthScale;
                int segment = (i - 1) * 3;
                ridge[segment + 1] = new PointF(x + Step * .4f, y);
                ridge[segment + 2] = new PointF(x + Step * .6f, nextY);
                x += Step;
                y = nextY;
                ridge[segment + 3] = new PointF(x, y);
            }
            path.AddLine(left, edge, ridge[0].X, ridge[0].Y);
            path.AddBeziers(ridge);
            path.AddLine(x, y, x, edge);
            path.CloseFigure();
            using (var fill = new LinearGradientBrush(new PointF(left, edge - peak - 1), new PointF(left, edge + 2), top, bottom))
                g.FillPath(fill, path);
        }
    }

    internal static float Clamp(float value, float min, float max)
    {
        return Math.Max(min, Math.Min(value, max));
    }
}

/// <summary>窗口顶部的积雪。窗口移动/晃动时雪会被甩落，窗口关闭/最小化时雪会整块掉下来。</summary>
internal sealed class WindowRoof
{
    private struct DelayedCover
    {
        internal Rectangle Bounds;
        internal double Until;
    }

    private struct SnowSection
    {
        internal int Start, End;
        internal float ReleaseDelay;
    }

    internal Rectangle Bounds { get; private set; }
    private readonly IntPtr window;
    internal double LastSeen { get; private set; }
    internal bool Exposed;   // 顶边是否在屏幕可见范围内（最大化窗口的顶边贴着屏幕顶，不积雪）
    private readonly List<WindowCover> covers = new List<WindowCover>();
    private readonly List<DelayedCover> heldCovers = new List<DelayedCover>();
    private readonly List<SnowSection> collapsing = new List<SnowSection>();
    private double showAfter, hiddenSince = double.NaN;
    private double minimizeStart, supportLostAt;
    private const float FoldDuration = .172f;
    private const float FoldLeadIn = .022f;
    private const float SupportClearance = .028f;
    private Rectangle frameInsets;
    private bool hasFrameInsets;
    internal float Opacity { get; private set; }
    internal float Compression { get; private set; }
    internal bool Dumped;
    internal bool AnimateMinimize = true;
    internal float MinimizeFloor;
    internal bool IsCollapsing { get { return collapsing.Count > 0; } }
    internal readonly SnowBank Snow;
    internal float Left { get { return Bounds.Left + 2 * Snow.Scale; } }
    internal float Edge { get { return Bounds.Top; } }
    private double lastMove;
    private float vx, vy, credit, load;

    internal WindowRoof(Rectangle bounds, float scale, double now, IntPtr window = default(IntPtr))
    {
        this.window = window;
        Bounds = bounds;
        LastSeen = now;
        MinimizeFloor = bounds.Bottom;
        Snow = new SnowBank(bounds.Width - 4 * scale, scale, true, 18, initialFill: 0);
        Opacity = Compression = 1;
    }

    internal void RevealAfter(double now)
    {
        hiddenSince = double.NaN;
        collapsing.Clear();
        showAfter = now + .17;
        Opacity = 0;
        Dumped = false;
    }

    internal void Hide(double now)
    {
        if (!double.IsNaN(hiddenSince)) return;
        hiddenSince = now;
        Opacity = 0;
        vx = vy = credit = load = 0;
        Compression = 1;
        if (!IsCollapsing)
        {
            heldCovers.Clear();
            covers.Clear();
        }
    }

    internal double HiddenFor(double now) { return now - hiddenSince; }

    internal bool IsWindowOnScreen()
    {
        if (window == IntPtr.Zero) return true;
        int cloak;
        return Native.IsWindowVisible(window) && !Native.IsIconic(window)
            && (Native.GetDwmFlag(window, 14, out cloak, 4) != 0 || cloak == 0);
    }

    internal void RememberFrame(Rectangle visible, Rectangle frame)
    {
        var insets = Rectangle.FromLTRB(visible.Left - frame.Left, visible.Top - frame.Top,
            visible.Right - frame.Right, visible.Bottom - frame.Bottom);
        // 拖动尾帧的 DWM 边框可能落后于真实位置，明显错位时保留之前的边距。
        if (Math.Abs(insets.Left) > 32 || Math.Abs(insets.Top) > 32
            || Math.Abs(insets.Right) > 32 || Math.Abs(insets.Bottom) > 32) return;
        frameInsets = insets;
        hasFrameInsets = true;
    }

    internal Rectangle FollowFrame(Rectangle visible, Rectangle frame)
    {
        if (!hasFrameInsets) return visible;
        return Rectangle.FromLTRB(frame.Left + frameInsets.Left, frame.Top + frameInsets.Top,
            frame.Right + frameInsets.Right, frame.Bottom + frameInsets.Bottom);
    }

    internal void SetCovers(List<WindowCover> above, HashSet<IntPtr> aboveHandles, Rectangle strip, double now)
    {
        // 拖动遮挡窗口时用实时位置。Z 序改变时，刚揭开的区域稍后才画雪。
        foreach (var previous in covers)
        {
            if (aboveHandles.Contains(previous.Handle) || !previous.Bounds.IntersectsWith(strip)) continue;
            heldCovers.Add(new DelayedCover { Bounds = previous.Bounds, Until = now + .13 });
        }
        covers.Clear();
        foreach (var cover in above)
        {
            var bounds = cover.Bounds;
            if (!bounds.IntersectsWith(strip)) continue;
            // 前窗盖住作为支撑的窗沿时，后窗那一段雪也要一起被盖住。
            int edge = strip.Bottom - 2;
            if (bounds.Top <= edge && bounds.Bottom > edge && bounds.Top > strip.Top)
                bounds = Rectangle.FromLTRB(bounds.Left, strip.Top, bounds.Right, bounds.Bottom);
            covers.Add(new WindowCover(cover.Handle, bounds));
        }
    }

    internal void ApplyClip(Graphics g)
    {
        foreach (var cover in covers) g.ExcludeClip(cover.Bounds);
        foreach (var cover in heldCovers) g.ExcludeClip(cover.Bounds);
    }

    internal bool Move(Rectangle bounds, float scale, double now, Snowfall field)
    {
        var old = Bounds;
        Bounds = bounds;
        double elapsed = now - LastSeen;
        LastSeen = now;
        bool reappeared = !double.IsNaN(hiddenSince);
        if (reappeared) RevealAfter(now);
        if (old.Size != bounds.Size || scale != Snow.Scale)
        {
            Snow.Resize(bounds.Width - 4 * scale, scale);
            vx = vy = credit = load = 0;
            return false;
        }
        if (old.Location == bounds.Location || reappeared) return false;

        float dx = bounds.X - old.X, dy = bounds.Y - old.Y;
        float distance = Distance(dx, dy) / scale;
        lastMove = now;
        if (distance > 310 || elapsed > .3)
        {
            vx = vy = credit = load = 0;
            return false;
        }
        float dt = SnowBank.Clamp((float)elapsed, .012f, .075f);
        float nextX = dx / dt, nextY = dy / dt;
        float horizontal = Math.Abs(nextX) / scale;
        float slide = SnowBank.Clamp((horizontal - 140) / 650, 0, 1);
        float unloading = (nextY - vy) / scale;
        float lift = SnowBank.Clamp((unloading - 105) / 480, 0, 1);
        if (unloading < 0)
            load = Math.Max(load, SnowBank.Clamp(-unloading / 530, 0, 1));
        credit += Math.Abs(dx) / (102 * scale) * (.7f + 7 * slide)
            + SnowBank.Clamp((Math.Abs(nextX - vx) / scale - 230) / 380, 0, 1.8f)
            + 2.2f * lift + Math.Max(0, dy) / (175 * scale) * SnowBank.Clamp(nextY / (720 * scale), 0, 1);
        if (Opacity > .4f)
            Shed(field, Math.Max(slide, lift), dx, dy, vx * .39f, vy * .68f);
        float response = 1 - (float)Math.Exp(-dt / .036f);
        vx += (nextX - vx) * response;
        vy += (nextY - vy) * response;
        return true;
    }

    internal void Advance(double now, float dt, Snowfall field)
    {
        if (!double.IsNaN(hiddenSince))
        {
            if (collapsing.Count > 0) ReleaseUnsupportedSnow(now, field);
            return;
        }
        if (Opacity < 1)
        {
            float t = SnowBank.Clamp((float)((now - showAfter) / .15), 0, 1);
            Opacity = t * t * (3 - 2 * t);
        }
        for (int i = heldCovers.Count - 1; i >= 0; i--)
            if (now >= heldCovers[i].Until) heldCovers.RemoveAt(i);
        Compression += (1 - .13f * load - Compression) * (1 - (float)Math.Exp(-dt / .048f));
        load *= (float)Math.Exp(-dt / .10f);
        if (now - lastMove < .07 || (vx == 0 && vy == 0)) return;
        // 向上抬窗后急停，雪块继续向上；向下移窗后急停，雪回落压到窗沿。
        float impulse = (Math.Abs(vx) + Math.Max(0, -vy)) / Snow.Scale;
        credit += SnowBank.Clamp((impulse - 270) / 215, 0, 3.5f);
        if (Opacity > .4f)
            Shed(field, SnowBank.Clamp(impulse / 1000, 0, 1), 0, 0, vx * .52f, Math.Min(0, vy) * .74f);
        vx = vy = 0;
    }

    /// <summary>每帧：松弛、压实、边缘溢出的雪掉下去。</summary>
    internal void Simulate(float dt, Snowfall field)
    {
        Snow.Simulate(dt, .008f);
        if (Opacity < .4f) return;
        float s = Snow.Scale, chunk = 5 * s * s;
        while (Snow.SpillLeft > chunk)
        {
            float m = Math.Min(Snow.SpillLeft, chunk * (1 + field.Random() * 2));
            Snow.SpillLeft -= m;
            if (!IsCovered(Left - s, Edge - 2 * s))
                field.Drop(Left - s, Edge - 2 * s, -(6 + field.Random() * 16) * s, 8 * s, m, s);
        }
        while (Snow.SpillRight > chunk)
        {
            float m = Math.Min(Snow.SpillRight, chunk * (1 + field.Random() * 2));
            Snow.SpillRight -= m;
            float x = Left + Snow.Width + s;
            if (!IsCovered(x, Edge - 2 * s))
                field.Drop(x, Edge - 2 * s, (6 + field.Random() * 16) * s, 8 * s, m, s);
        }
    }

    internal bool BeginMinimize(double startedAt, Snowfall field)
    {
        if (!Exposed || Opacity < .4f) return false;
        minimizeStart = startedAt;
        supportLostAt = AnimateMinimize ? double.NaN : startedAt;
        float scale = Snow.Scale;
        float shortSpan = Math.Max(35 * scale, Snow.Width / 15);
        float longSpan = Math.Max(78 * scale, Snow.Width / 9);
        int minColumns = (int)Math.Ceiling(shortSpan / Snow.Step);
        int split = Snow.Count / 2;
        for (int start = 0; start < Snow.Count;)
        {
            int sideEnd = start < split ? split : Snow.Count;
            int columns = (int)Math.Ceiling((shortSpan + field.Random() * (longSpan - shortSpan)) / Snow.Step);
            int end = Math.Min(sideEnd, start + columns);
            if (sideEnd - end < minColumns) end = sideEnd;
            float center = (start + end - 1) * .5f * Snow.Step;
            if (Snow.Depth(center) > .6f * scale && !IsCovered(Left + center, Edge - Snow.Depth(center) * .65f))
            {
                float distanceFromEnd = 2 * Math.Min(center, Snow.Width - center) / Snow.Width;
                collapsing.Add(new SnowSection { Start = start, End = end,
                    ReleaseDelay = .045f * distanceFromEnd + field.Random() * .018f });
            }
            start = end;
        }
        return IsCollapsing;
    }

    private void ReleaseUnsupportedSnow(double now, Snowfall field)
    {
        // 只估算窗沿离开原位置的时间，雪留在原位置直至失去支撑。
        if (double.IsNaN(supportLostAt))
        {
            float time = SnowBank.Clamp((float)((now - minimizeStart - SupportClearance - FoldLeadIn)
                / FoldDuration), 0, 1);
            float retreat = time * time * time * (.76f + .24f * time) * Math.Max(40 * Snow.Scale, MinimizeFloor - Edge);
            if (retreat < 5 * Snow.Scale) return;
            supportLostAt = now;
        }

        for (int i = collapsing.Count - 1; i >= 0; i--)
        {
            SnowSection section = collapsing[i];
            if (now - supportLostAt < section.ReleaseDelay) continue;
            collapsing.RemoveAt(i);
            float total = 0, scale = Snow.Scale;
            int run = 0, longest = 0;
            for (int column = section.Start; column < section.End; column++)
            {
                float depth = Snow.DepthAt(column);
                total += depth;
                run = depth >= 6.5f * scale ? run + 1 : 0;
                longest = Math.Max(longest, run);
            }
            int count = section.End - section.Start;
            bool packed = total >= count * 8.5f * scale && longest * 3 >= count * 2;
            if (packed) ReleaseFragment(section.Start, section.End, field, true);
            else
            {
                for (int first = section.Start; first < section.End;)
                {
                    int size = Math.Max(2, (int)Math.Ceiling((11 + field.Random() * 11) * scale / Snow.Step));
                    int end = Math.Min(section.End, first + size);
                    if (section.End - end == 1) end = section.End;
                    ReleaseFragment(first, end, field, false);
                    first = end;
                }
            }
        }
        if (collapsing.Count == 0) Snow.Clear();
    }

    private void ReleaseFragment(int first, int end, Snowfall field, bool packed)
    {
        float scale = Snow.Scale;
        float left = Math.Max(0, (first - .5f) * Snow.Step);
        float right = Math.Min(Snow.Width, (end - .5f) * Snow.Step);
        float width = right - left;
        var ridge = new float[packed ? 9 : 7];
        for (int i = 0; i < ridge.Length; i++)
            ridge[i] = Snow.Depth(left + width * i / (ridge.Length - 1));
        float mass = 0;
        for (int column = first; column < end; column++)
            mass += Snow.Release(column, Snow.DepthAt(column));
        if (mass < 4 * scale * scale) return;
        float x = Left + (left + right) * .5f;
        float scatter = packed ? 0 : (field.Random() - .5f) * 34 * scale;
        field.DropRoofFragment(x, Edge, scatter, 0, mass, scale, width, ridge, packed);
    }

    internal void DrawCollapsingRoof(Graphics g, Color top, Color bottom)
    {
        GraphicsState state = g.Save();
        ApplyClip(g);
        Snow.Draw(g, Left, Edge, top, bottom);
        g.Restore(state);
    }

    /// <summary>窗口关闭时，剩余积雪落下。</summary>
    internal void Dump(Snowfall field)
    {
        if (!Exposed) return;
        int pieces = Math.Min(16, Snow.Count / 3);
        for (int k = 0; k < pieces; k++)
        {
            int i = (int)((k + .5f) * Snow.Count / pieces);
            float x = Left + i * Snow.Step, y = Edge - Snow.DepthAt(i) * .5f;
            float mass = 0;
            for (int j = Math.Max(0, i - 1); j <= Math.Min(Snow.Count - 1, i + 1); j++) mass += Snow.Release(j, 1e6f);
            if (mass > .8f * Snow.Scale * Snow.Scale)
                field.Drop(x, y, (field.Random() - .5f) * 40 * Snow.Scale, (field.Random() * 30) * Snow.Scale, mass, Snow.Scale);
        }
        Snow.Clear();
    }

    private static float Distance(float x, float y)
    {
        return (float)Math.Sqrt(x * x + y * y);
    }

    private void Shed(Snowfall field, float pace, float dx, float dy, float flingX, float flingY)
    {
        while (credit >= 1)
        {
            credit--;
            int i = 1 + (int)(field.Random() * (Snow.Count - 2));
            float x = Left + i * Snow.Step;
            float y = Edge - Snow.Depth(i * Snow.Step) * .7f;
            if (IsCovered(x, y)) continue;
            float depth = Snow.Scale * (.55f + 1.08f * pace);
            float mass = Snow.Release(i, depth) + Snow.Release(i - 1, depth * .42f) + Snow.Release(i + 1, depth * .42f);
            if (mass > .6f)
            {
                float start = .18f + field.Random() * .36f;
                field.Drop(x - dx * start, y - dy * start, flingX + (field.Random() - .5f) * 72 * Snow.Scale,
                    flingY, mass, Snow.Scale);
            }
        }
    }

    internal bool IsCovered(float x, float y)
    {
        foreach (var cover in covers)
            if (Contains(cover.Bounds, x, y)) return true;
        foreach (var cover in heldCovers)
            if (Contains(cover.Bounds, x, y)) return true;
        return false;
    }

    private static bool Contains(Rectangle rect, float x, float y)
    {
        return x >= rect.Left && x < rect.Right && y >= rect.Top && y < rect.Bottom;
    }

    internal void Land(float x, float mass)
    {
        Snow.Deposit(x - Left, mass);
    }
}
