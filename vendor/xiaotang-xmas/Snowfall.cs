using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;

/// <summary>
/// 缓慢变化的主风和阵风，单位 DIP/秒。阵风减弱时推力沿原方向衰减。
/// </summary>
internal sealed class Wind
{
    private readonly Random r = new Random();
    private readonly float prevailing;
    private float t, baseNow, baseTarget, gust, gustTarget, nextBase, gustEnd, nextGust = 6;
    internal float Strength;

    internal Wind() { prevailing = r.Next(2) == 0 ? -1 : 1; }

    internal float Time { get { return t; } }
    internal float Mean { get { return Strength > .01f ? baseNow + gust : 0; } }

    internal void Update(float dt)
    {
        t += dt;
        if (t >= nextBase)
        {
            baseTarget = Strength * prevailing * (5 + (float)r.NextDouble() * 22 + ((float)r.NextDouble() * 2 - 1) * 4);
            nextBase = t + 8 + (float)r.NextDouble() * 14;
        }
        baseNow += (baseTarget - baseNow) * Math.Min(1, dt / 5f);

        if (Strength > .01f && t >= nextGust)
        {
            gustTarget = prevailing * (25 + (float)r.NextDouble() * 55) * Strength;
            gustEnd = t + 1.2f + (float)r.NextDouble() * 2.8f;
            nextGust = gustEnd + (4 + (float)r.NextDouble() * 12) / Math.Max(.3f, Strength);
        }
        if (t > gustEnd) gustTarget = 0;
        gust += (gustTarget - gust) * Math.Min(1, dt / .9f);
    }

    /// <summary>某点的水平风速（DIP/s）。</summary>
    internal float SampleX(float x, float y)
    {
        return Mean * (.9f + .1f * (float)Math.Sin(x * .0031f - t * .9f)
            + .1f * (float)Math.Sin(y * .009f + t * .6f + Math.Sin(x * .004f)));
    }

    internal float SampleY(float x, float y)
    {
        float turbulence = 2 + 6 * Strength;
        return turbulence * (float)Math.Cos(x * .0071f + t * .45f) * (float)Math.Sin(y * .0053f - t * .3f);
    }
}

/// <summary>
/// 落雪模拟。
/// 每片雪有一个景深 Z（0 远 → 1 近），决定大小、亮度、下落速度（视差）。
/// 每片雪按自己的摆动相位、受风程度和空气阻力继续下落。
/// </summary>
internal sealed class Snowfall
{
    private enum Kind : byte { Dot, Clump, Crystal, Chunk, Puff }

    private sealed class Flake
    {
        internal float X, Y, Vx, Vy, Z, Mass, Phase, Freq, Amp, Angle, Spin, Age, Life, Fall, Scale;
        internal float WindVelocity;
        internal int Bucket, Variant;
        internal Kind Kind;
        internal float FragmentWidth, FragmentExtent;
        internal GraphicsPath RoofFragment;
        internal Brush FragmentFill;
        internal bool Packed, FromDecoration;
        internal int FirstCatchTier;
        internal bool DesktopChunk { get { return RoofFragment != null || FromDecoration; } }
    }

    private const int MaxFlakes = 2600;
    private const float LandingDepth = .22f;   // Z 小于这个值的雪在窗口“后面”，不会落在窗口上
    private readonly Random random = new Random();
    private readonly List<Flake> flakes = new List<Flake>();
    private readonly Dictionary<float, SpriteSet> sprites = new Dictionary<float, SpriteSet>();
    private readonly Settings settings;
    internal readonly Decorations Scene;
    internal readonly Wind Wind = new Wind();
    internal readonly Snowplow Plow = new Snowplow();
    internal bool CanPlow { get { return settings.Accumulate; } }

    private static readonly Color Crest = Color.FromArgb(253, 254, 255, 255);
    private static readonly Color Shade = Color.FromArgb(252, 206, 223, 242);

    internal Snowfall(Settings settings)
    {
        this.settings = settings;
        Scene = new Decorations(settings);
    }

    internal float Random() { return (float)random.NextDouble(); }

    private SpriteSet Sprites(float scale)
    {
        SpriteSet set;
        if (!sprites.TryGetValue(scale, out set)) sprites.Add(scale, set = new SpriteSet(scale));
        return set;
    }

    // ---------------- 生成 ----------------

    private bool startedGround;

    internal void Seed(ScreenLayer layer)
    {
        Scene.SyncGroundShelter(layer);
        if (layer.Primary && !startedGround)
        {
            startedGround = true;
            if (settings.Accumulate && settings.BallProgress == 0 && settings.StackBase == 0)
            {
                var floor = layer.Floor;
                for (int i = 0; i < floor.Count; i++)
                {
                    float x = i * floor.Step;
                    float depth = .85f + .45f * (float)Math.Sin(x / (32 * layer.Scale));
                    floor.Deposit(x, depth * layer.Scale * floor.Step);
                }
            }
        }
        Scene.SeedTreeSnow(layer);
        int count = (int)(layer.Bounds.Width / layer.Scale / 9 * settings.SpawnFactor);
        for (int i = 0; i < count; i++)
            Spawn(layer, layer.Bounds.Left + Random() * layer.Bounds.Width, layer.Bounds.Top + Random() * layer.Bounds.Height);
    }

    private void Spawn(ScreenLayer layer, float x, float y)
    {
        if (flakes.Count >= MaxFlakes) return;
        float scale = layer.Scale;
        // 远处的雪多、近处的少
        float z = (float)Math.Pow(Random(), 1.5);
        int bucket = Math.Min(SpriteSet.Buckets - 1, (int)(z * SpriteSet.Buckets));
        Kind kind;
        float roll = Random();
        if (bucket >= SpriteSet.CrystalFrom && roll < .22f) kind = Kind.Crystal;
        else if (bucket >= 3 && roll < .8f) kind = Kind.Clump;
        else kind = Kind.Dot;

        float radius = SpriteSet.Radius(bucket);
        var f = new Flake
        {
            X = x, Y = y, Z = z, Bucket = bucket, Variant = random.Next(SpriteSet.Variants), Kind = kind, Scale = scale,
            Phase = Random() * 6.283f,
            Freq = (.5f + Random() * 1.1f) * 6.283f,
            Amp = kind == Kind.Crystal ? 14 + Random() * 16 : kind == Kind.Clump ? 5 + Random() * 10 : 3 + Random() * 6,
            Fall = (kind == Kind.Crystal ? 44 : kind == Kind.Clump ? 58 : 52) + Random() * 18,
            Spin = (Random() - .5f) * 90,
            Angle = Random() * 60,
            Mass = (1.5f + radius * radius * .9f) * scale * scale,
            Life = 120
        };
        float p = Parallax(z);
        f.WindVelocity = Wind.SampleX(x, y) * p * scale;
        f.Vy = f.Fall * p * scale;
        flakes.Add(f);
    }

    private static float Parallax(float z) { return .45f + .75f * z; }

    /// <summary>从积雪上掉下来的雪块（受重力，会砸在地面积雪上并溅起雪粉）。</summary>
    internal void Drop(float x, float y, float vx, float vy, float mass, float scale)
    {
        DropClump(x, y, vx, vy, mass, scale, false);
    }

    internal void DropDecorationSnow(float x, float y, float vx, float vy, float mass, float scale, int firstCatchTier = -1)
    {
        DropClump(x, y, vx, vy, mass, scale, true, firstCatchTier);
    }

    private void DropClump(float x, float y, float vx, float vy, float mass, float scale, bool fromDecoration, int firstCatchTier = 0)
    {
        if (flakes.Count >= MaxFlakes + 400) return;
        float rDip = SnowBank.Clamp(1.2f + .5f * (float)Math.Sqrt(mass) / scale, 1.6f, 4.2f);
        int bucket = SpriteSet.Buckets - 1;
        while (bucket > 0 && SpriteSet.Radius(bucket) > rDip) bucket--;
        flakes.Add(new Flake
        {
            X = x, Y = y, Kind = Kind.Chunk, Scale = scale, Mass = mass, Z = 1, Bucket = bucket,
            Variant = random.Next(SpriteSet.Variants), Life = 8,
            FromDecoration = fromDecoration, FirstCatchTier = firstCatchTier, FragmentExtent = fromDecoration ? 12 * scale : 0,
            Vx = SnowBank.Clamp(vx, -345 * scale, 345 * scale), Vy = SnowBank.Clamp(vy, -110 * scale, 105 * scale)
        });
    }

    internal void DropRoofFragment(float x, float y, float vx, float vy, float mass, float scale,
        float width, float[] ridge, bool packed)
    {
        if (flakes.Count >= MaxFlakes + 400) return;
        float peak = 0;
        foreach (float depth in ridge) peak = Math.Max(peak, depth);
        var fragment = new Flake
        {
            X = x, Y = y, Kind = Kind.Chunk, Scale = scale, Mass = mass, Z = 1, Life = 6,
            Vx = SnowBank.Clamp(vx, -100 * scale, 100 * scale),
            Vy = SnowBank.Clamp(vy, 0, (packed ? 142 : 85) * scale),
            FragmentWidth = width, FragmentExtent = width * .55f + peak + 2 * scale,
            Packed = packed, Spin = (Random() - .5f) * (packed ? 85 : 160)
        };
        PrepareRoofFragment(fragment, ridge, peak);
        flakes.Add(fragment);
    }

    internal void Puff(float x, float y, float scale, int count, int drift = 0)
    {
        for (int i = 0; i < count && flakes.Count < MaxFlakes + 600; i++)
        {
            double a = Math.PI * (1.1 + Random() * .8);   // 向上的扇形
            float speed = (30 + Random() * 70) * scale;
            flakes.Add(new Flake
            {
                X = x, Y = y - scale, Kind = Kind.Puff, Scale = scale, Z = 1, Bucket = 2 + random.Next(4),
                Vx = (float)Math.Cos(a) * speed + drift * 75 * scale,
                Vy = (float)Math.Sin(a) * speed, Life = .35f + Random() * .45f,
                FromDecoration = drift != 0
            });
        }
    }

    internal void ClearAccumulation(List<ScreenLayer> layers, IEnumerable<WindowRoof> roofs)
    {
        foreach (var layer in layers) layer.Floor.Clear();
        foreach (var roof in roofs) roof.Snow.Clear();
        Scene.ClearSnow();
    }

    // ---------------- 模拟 ----------------

    internal void Update(float dt, List<ScreenLayer> layers, List<WindowRoof> roofs)
    {
        Wind.Strength = settings.WindFactor;
        Wind.Update(dt);
        bool accumulate = settings.Accumulate;

        // 生成：顶部之外 + 上风方向扩展一段，保证大风时屏幕边缘也有雪飘进来
        float union = float.MaxValue, unionR = float.MinValue, bottom = float.MinValue;
        ScreenLayer primary = null;
        foreach (var layer in layers)
        {
            if (layer.Primary) primary = layer;
            Scene.SyncGroundShelter(layer);
            union = Math.Min(union, layer.Bounds.Left);
            unionR = Math.Max(unionR, layer.Bounds.Right);
            bottom = Math.Max(bottom, layer.Bounds.Bottom);
            float scale = layer.Scale, w = layer.Bounds.Width, h = layer.Bounds.Height;
            float drift = Wind.Mean / 55f * h;          // 雪从顶落到底的水平漂移量
            float extL = Math.Max(.06f * w, Math.Min(.9f * w, drift)), extR = Math.Max(.06f * w, Math.Min(.9f * w, -drift));
            float span = w + extL + extR;
            layer.SpawnCredit += SnowBank.Clamp(w / scale / 43, 16, 55) * settings.SpawnFactor * (span / w) * dt;
            while (layer.SpawnCredit >= 1)
            {
                layer.SpawnCredit--;
                Spawn(layer, layer.Bounds.Left - extL + Random() * span, layer.Bounds.Top - (4 + Random() * 20) * scale);
            }
        }
        float margin = (unionR - union) * .9f;

        foreach (var roof in roofs) roof.Simulate(dt, this);
        foreach (var layer in layers) layer.Floor.Simulate(dt, .0015f);
        if (primary != null) Scene.Update(dt, primary, this);

        float drag = 1 - (float)Math.Exp(-dt / .4f);
        for (int i = flakes.Count - 1; i >= 0; i--)
        {
            Flake f = flakes[i];
            float previousX = f.X, previous = f.Y, s = f.Scale;
            f.Age += dt;
            switch (f.Kind)
            {
                case Kind.Chunk:
                    bool loose = f.DesktopChunk && !f.Packed;
                    f.Vy = Math.Min(f.Vy + (loose ? 510 : 900) * s * dt, (loose ? 245 : 520) * s);
                    f.Vx += (Wind.SampleX(f.X, f.Y) * s - f.Vx) * Math.Min(1, dt * (loose ? 1.9f : .8f));
                    if (f.RoofFragment != null) f.Angle += f.Spin * dt;
                    break;
                case Kind.Puff:
                    f.Vy += 260 * s * dt;
                    f.Vx *= 1 - Math.Min(1, 3 * dt);
                    f.Vy *= 1 - Math.Min(1, 1.5f * dt);
                    break;
                default:
                    float p = Parallax(f.Z);
                    float sway = (float)Math.Sin(f.Phase + f.Age * f.Freq);
                    float wind = Wind.SampleX(f.X, f.Y) * p * s;
                    float tx = f.Amp * sway * p * s;
                    float ty = (f.Fall * (1.08f - .22f * sway * sway) + Wind.SampleY(f.X, f.Y)) * p * s;
                    // 风停后保留漂移惯性，局部摆动继续，整片雪不会被拉回去。
                    f.WindVelocity += (wind - f.WindVelocity) * drag;
                    f.Vx += (tx - f.Vx) * drag;
                    f.Vy += (ty - f.Vy) * drag;
                    if (f.Kind == Kind.Crystal) f.Angle += f.Spin * dt;
                    break;
            }
            f.X += (f.Vx + f.WindVelocity) * dt;
            f.Y += f.Vy * dt;

            if (f.Kind == Kind.Puff)
            {
                if (f.Age > f.Life) flakes.RemoveAt(i);
                continue;
            }

            // 碰撞：窗口顶（只有中近景的空中雪花会落在窗口上）
            WindowRoof target = null;
            float impact = float.PositiveInfinity;
            if (f.Kind != Kind.Chunk && f.Z >= LandingDepth)
            {
                foreach (var roof in roofs)
                {
                    if (!roof.Exposed || roof.Opacity == 0 || f.X < roof.Left || f.X > roof.Left + roof.Snow.Width) continue;
                    float y = roof.Edge - roof.Snow.Depth(f.X - roof.Left) * roof.Compression;
                    if (y < previous || y > f.Y || y >= impact || roof.IsCovered(f.X, y)) continue;
                    impact = y;
                    target = roof;
                }
            }
            // 碰撞：任务栏上方的地面积雪
            ScreenLayer floor = null;
            foreach (var layer in layers)
            {
                if (f.X < layer.WorkArea.Left || f.X >= layer.WorkArea.Right) continue;
                float y = layer.WorkArea.Bottom - layer.Floor.Depth(f.X - layer.WorkArea.Left);
                if (previous < layer.WorkArea.Bottom && f.Y >= y && y <= impact)
                {
                    impact = y;
                    floor = layer;
                }
            }

            // 窗沿雪和自然落雪可从树顶开始接住，超载滑雪只会再碰到下方枝条。
            if (accumulate && primary != null && f.Z >= LandingDepth && f.FirstCatchTier >= 0 && f.Y >= previous)
            {
                int part;
                float endY = Math.Min(f.Y, impact);
                float endX = endY < f.Y && f.Y > previous ? previousX + (f.X - previousX) * (endY - previous) / (f.Y - previous) : f.X;
                float y = Scene.CatchHeight(primary, endX, previous, endY, out part, f.FirstCatchTier, previousX);
                if (y < impact)
                {
                    // 冲量用于枝条弹动和帽檐反馈，枝头滑雪取决于累积负载。
                    bool heavy = f.Kind == Kind.Chunk && f.Mass * f.Vy >= 1400 * s * s * s;
                    Scene.Land(primary, part, f.Mass, heavy, this);
                    RemoveFlake(i);
                    continue;
                }
            }

            if (floor != null && (f.Z >= LandingDepth || f.Kind == Kind.Chunk))
            {
                if (accumulate)
                {
                    float x = f.X - floor.WorkArea.Left;
                    if (f.RoofFragment == null) floor.Floor.Deposit(x, f.Mass);
                    else
                    {
                        float spread = f.FragmentWidth * .30f;
                        floor.Floor.Deposit(x - spread, f.Mass * .26f);
                        floor.Floor.Deposit(x, f.Mass * .48f);
                        floor.Floor.Deposit(x + spread, f.Mass * .26f);
                    }
                }
                if (f.Kind == Kind.Chunk && !f.DesktopChunk)
                    Puff(f.X, impact, s, 3 + (int)Math.Min(5, f.Mass / (s * s * 4)));
                RemoveFlake(i);
            }
            else if (target != null)
            {
                if (accumulate) target.Land(f.X, f.Mass);
                RemoveFlake(i);
            }
            else if (floor != null || f.Age > f.Life || f.Y > bottom + 10 || f.X < union - margin || f.X > unionR + margin)
                RemoveFlake(i);
        }
    }

    private void RemoveFlake(int index)
    {
        Flake flake = flakes[index];
        if (flake.RoofFragment != null)
        {
            flake.RoofFragment.Dispose();
            flake.FragmentFill.Dispose();
        }
        flakes.RemoveAt(index);
    }

    // ---------------- 绘制 ----------------

    internal void DrawDesktopScenery(Graphics g, ScreenLayer layer)
    {
        Scene.SyncGroundShelter(layer);
        g.InterpolationMode = InterpolationMode.NearestNeighbor;
        g.CompositingQuality = CompositingQuality.HighSpeed;
        if (layer.Primary) Scene.DrawScene(g, layer, Wind);
        if (settings.Accumulate) layer.Floor.Draw(g, layer.WorkArea.Left, layer.WorkArea.Bottom, Crest, Shade);
        if (settings.Lights) Scene.DrawLights(g, layer, Wind.Time);
        if (layer.Primary) Scene.DrawSnowball(g, layer);
    }

    internal void DrawSnowflakes(Graphics g, ScreenLayer layer, LayerPixels target = null)
    {
        SpriteSet set = Sprites(layer.Scale);
        Rectangle view = layer.Bounds;
        if (target == null) g.InterpolationMode = InterpolationMode.Bilinear;
        foreach (var f in flakes)
        {
            if (f.Kind == Kind.Chunk || f.Kind == Kind.Puff || !Visible(f, view, layer.WorkArea.Bottom)) continue;
            Sprite sprite = FlakeSprite(set, f);
            if (target == null) sprite.Draw(g, f.X, f.Y);
            else sprite.DrawPixels(target.Pixels, view, f.X, f.Y);
        }
    }

    internal void DrawDesktopFragments(Graphics g, ScreenLayer layer, LayerPixels target = null)
    {
        Rectangle area = Rectangle.Intersect(layer.Bounds, layer.WorkArea);
        GraphicsState state = g.Save();
        g.SetClip(area, CombineMode.Intersect);
        bool pendingGraphics = Plow.Layer == layer;
        if (pendingGraphics) Plow.Draw(g);
        g.InterpolationMode = InterpolationMode.Bilinear;
        SpriteSet set = Sprites(layer.Scale);
        foreach (var flake in flakes)
        {
            if (!flake.DesktopChunk || !Visible(flake, area, area.Bottom)) continue;
            if (flake.RoofFragment != null)
            {
                DrawRoofFragment(g, flake);
                pendingGraphics = true;
            }
            else
            {
                Sprite sprite = FlakeSprite(set, flake);
                if (target == null) sprite.Draw(g, flake.X, flake.Y);
                else
                {
                    if (pendingGraphics) g.Flush(FlushIntention.Sync);
                    pendingGraphics = false;
                    sprite.DrawPixels(target.Pixels, layer.Bounds, flake.X, flake.Y, area);
                }
            }
        }
        g.Restore(state);
    }

    internal bool HasFallingSnow()
    {
        foreach (var flake in flakes)
            if (flake.Kind == Kind.Chunk || flake.Kind == Kind.Puff) return true;
        return false;
    }

    internal bool HasWindowParticles()
    {
        foreach (var flake in flakes)
            if (!flake.DesktopChunk && (flake.Kind == Kind.Chunk || flake.Kind == Kind.Puff)) return true;
        return false;
    }

    internal void Draw(Graphics g, ScreenLayer layer, List<WindowRoof> roofs, List<Rectangle> occluders,
        List<Rectangle> menus = null, List<WindowRoof> collapsing = null, bool includeDesktop = true, LayerPixels target = null)
    {
        SpriteSet set = Sprites(layer.Scale);
        g.InterpolationMode = InterpolationMode.NearestNeighbor;
        g.CompositingQuality = CompositingQuality.HighSpeed;
        Rectangle view = layer.Bounds;
        GraphicsState scene = g.Save();
        if (menus != null)
            foreach (var menu in menus)
                if (menu.IntersectsWith(view)) ClipMenu(g, menu, layer.Scale);

        if (includeDesktop)
        {
            GraphicsState background = g.Save();
            foreach (var bounds in occluders)
                if (bounds.IntersectsWith(view)) g.ExcludeClip(bounds);
            DrawDesktopScenery(g, layer);
            DrawSnowflakes(g, layer);
            DrawDesktopFragments(g, layer);
            g.Restore(background);
        }

        // 失去支撑前，积雪短暂留在原窗沿，已掉落的雪仍受其它窗口遮挡。
        if (collapsing != null)
            foreach (var roof in collapsing)
                roof.DrawCollapsingRoof(g, Crest, Shade);

        // 第二层：窗口顶上的积雪（只排除盖在它上面的其它窗口）
        foreach (var roof in roofs)
        {
            if (!roof.Exposed || roof.Opacity == 0 || !roof.IsWindowOnScreen()
                || roof.Bounds.Right <= view.Left || roof.Bounds.Left >= view.Right
                || roof.Edge < view.Top || roof.Edge > layer.WorkArea.Bottom + 16 * roof.Snow.Scale)
                continue;
            GraphicsState state = g.Save();
            roof.ApplyClip(g);
            roof.Snow.Draw(g, roof.Left, roof.Edge, Color.FromArgb((int)(Crest.A * roof.Opacity), Crest),
                Color.FromArgb((int)(Shade.A * roof.Opacity), Shade), roof.Compression);
            g.Restore(state);
        }

        // 第三层：从窗口上甩下来的雪块和溅起的雪粉（在窗口前面）
        g.InterpolationMode = InterpolationMode.Bilinear;
        bool blendPixels = target != null && (menus == null || menus.Count == 0);
        bool flushed = false;
        foreach (var f in flakes)
        {
            if (f.DesktopChunk || (f.Kind != Kind.Chunk && f.Kind != Kind.Puff)) continue;
            if (!Visible(f, view, view.Bottom)) continue;
            Sprite sprite = FlakeSprite(set, f);
            if (!blendPixels) sprite.Draw(g, f.X, f.Y);
            else
            {
                if (!flushed) g.Flush(FlushIntention.Sync);
                flushed = true;
                sprite.DrawPixels(target.Pixels, view, f.X, f.Y);
            }
        }
        g.Restore(scene);
    }

    private static Sprite FlakeSprite(SpriteSet set, Flake f)
    {
        if (f.Kind == Kind.Crystal) return Crystal(set, f);
        if (f.Kind == Kind.Clump || f.Kind == Kind.Chunk) return set.Clumps[f.Bucket, f.Variant];
        if (f.Kind == Kind.Puff) return set.Dots[Math.Max(0, (int)(f.Bucket * (1 - f.Age / f.Life)))];
        return set.Dots[f.Bucket];
    }

    private static void DrawRoofFragment(Graphics g, Flake f)
    {
        GraphicsState state = g.Save();
        g.TranslateTransform(f.X, f.Y);
        g.RotateTransform(f.Angle);
        g.FillPath(f.FragmentFill, f.RoofFragment);
        g.Restore(state);
    }

    private static void PrepareRoofFragment(Flake f, float[] ridge, float peak)
    {
        var fragment = new GraphicsPath();
        float x = -f.FragmentWidth * .5f, step = f.FragmentWidth / (ridge.Length - 1);
        float endScale = f.Packed ? .55f : .32f;
        float y = -ridge[0] * endScale;
        for (int i = 1; i < ridge.Length; i++)
        {
            float nextY = -ridge[i] * (i == ridge.Length - 1 ? endScale : 1);
            fragment.AddBezier(x, y, x + .40f * step, y, x + .65f * step, nextY, x + step, nextY);
            x += step;
            y = nextY;
        }
        float underside = Math.Max(.7f * f.Scale, (f.Packed ? .23f : .68f) * peak);
        fragment.AddBezier(x, y, x + .3f * step, 0, x - .8f * step, underside, x - step, underside);
        fragment.AddBezier(x - step, underside, x * .35f, underside * 1.65f,
            -x * .5f, underside * .4f, -x + step, underside * .65f);
        fragment.AddBezier(-x + step, underside * .65f, -x + .35f * step, underside * .55f,
            -x - .2f * step, 0, -x, -ridge[0] * endScale);
        fragment.CloseFigure();
        f.FragmentFill = new LinearGradientBrush(new PointF(0, -peak - 1), new PointF(0, underside + 1), Crest, Shade);
        f.RoofFragment = fragment;
    }

    private static void ClipMenu(Graphics g, Rectangle menu, float scale)
    {
        float d = Math.Min(16 * scale, Math.Min(menu.Width, menu.Height));
        using (var path = new GraphicsPath())
        {
            path.AddArc(menu.Left, menu.Top, d, d, 180, 90);
            path.AddArc(menu.Right - d, menu.Top, d, d, 270, 90);
            path.AddArc(menu.Right - d, menu.Bottom - d, d, d, 0, 90);
            path.AddArc(menu.Left, menu.Bottom - d, d, d, 90, 90);
            path.CloseFigure();
            using (var region = new Region(path)) g.ExcludeClip(region);
        }
    }

    private static bool Visible(Flake f, Rectangle view, float bottom)
    {
        float r = Math.Max(10 * f.Scale, f.FragmentExtent);
        return f.X + r >= view.Left && f.X - r <= view.Right && f.Y + r >= view.Top && f.Y - r <= bottom;
    }

    private static Sprite Crystal(SpriteSet set, Flake f)
    {
        float a = f.Angle % 60f;
        if (a < 0) a += 60;
        return set.Crystals[f.Bucket, f.Variant, Math.Min(SpriteSet.Turns - 1, (int)(a / 60f * SpriteSet.Turns))];
    }

}
