using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;

internal enum SceneItem { None, Tree, Snowman, BuiltSnowman, Snowball }

internal sealed partial class Decorations
{
    private readonly Settings settings;
    private const int FirHeight = 202, TreeCanvasTop = FirHeight + 17;
    private static readonly Bitmap Fir = LoadFir();
    private static readonly Bitmap FirOrnaments = ReadOrnaments();
    private static readonly float FirHalf = FirHeight * .5f * Fir.Width / Fir.Height;
    private static readonly int TreeCanvasHalf = (int)Math.Ceiling(FirHalf) + 10;
    private static readonly int FirRows = Fir.Height;
    private static readonly byte[] FirMask = new byte[Fir.Width * FirRows];
    private static readonly float[] FirSkyline = ReadSkyline();
    private static readonly float[] BranchWidth = { FirHalf * .60f, FirHalf * .79f, FirHalf * .91f, FirHalf * .99f };
    private static readonly float[] BranchRoot = { -132, -99, -66, -34 };
    private static readonly float[] BranchTip = { -144, -108, -76, -46 };
    // 左右枝不对称。落点标在原画各簇针叶的上缘，再从透明度和叶色变化取出实际轮廓。
    private static readonly SnowPerch[][] Perches = {
        new[] { new SnowPerch(93, 117, 65, 110), new SnowPerch(148, 122, 128, 125), new SnowPerch(128, 77, 99, 75) },
        new[] { new SnowPerch(162, 149, 184, 145), new SnowPerch(206, 147, 239, 134), new SnowPerch(156, 85, 196, 73) },
        new[] { new SnowPerch(55, 188, 28, 178), new SnowPerch(148, 199, 115, 200) },
        new[] { new SnowPerch(163, 199, 186, 196), new SnowPerch(222, 197, 262, 184) },
        new[] { new SnowPerch(60, 247, 18, 240), new SnowPerch(136, 258, 95, 248) },
        new[] { new SnowPerch(156, 253, 179, 248), new SnowPerch(243, 251, 280, 241) },
        new[] { new SnowPerch(54, 313, 7, 297), new SnowPerch(119, 312, 75, 310) },
        new[] { new SnowPerch(164, 312, 199, 301), new SnowPerch(230, 311, 288, 297) }
    };
    private readonly float[] branchSnow = new float[8]; // 面积均用 DIP² 保存
    private readonly float[] branchSpring = new float[8], branchSpeed = new float[8];
    private readonly float[] paintedDepth = new float[8];
    private Bitmap treeImage, foliageImage, builtImage;
    private Bitmap scaledFir, scaledOrnaments;
    private Region treeFootMask;
    private float imageScale;
    private bool treeDirty = true, foliageDirty = true, treeLights, treeSeeded;
    private float foliageDelay, paintedLeftBend, paintedRightBend;
    private float hatSnow, hatTime, shakeTime;
    private bool placing, placingTreeOnly, rolling, thinTrail;
    private int selectedBuilt = -1;
    private float ballPosition, rollProgress;
    private SnowBank rolledFloor;
    private readonly Dictionary<int, float> trail = new Dictionary<int, float>();

    private float HatDepth { get { return Math.Min(6, hatSnow / 12); } }
    private float HatTilt { get { return hatTime <= 0 ? 0 : (float)Math.Sin((.65f - hatTime) * 13) * 23 * hatTime / .65f; } }
    private const float StarterRadius = 7;
    private const float BaseRadius = 15, BodyRadius = 11, HeadRadius = 8;
    private const float BuiltSnowArea = BaseRadius * BaseRadius + BodyRadius * BodyRadius + HeadRadius * HeadRadius;
    private const float BaseOffset = .87f, BodySpacing = .77f, HeadSpacing = .78f;
    private const float BuiltHeight = BaseRadius * BaseOffset + (BaseRadius + BodyRadius) * BodySpacing
        + (BodyRadius + HeadRadius) * HeadSpacing + HeadRadius;
    private float BallProgress { get { return rolling ? rollProgress : settings.BallProgress; } }
    private float BallRadius { get { return (float)Math.Sqrt(StarterRadius * StarterRadius
        + (TargetRadius * TargetRadius - StarterRadius * StarterRadius) * BallProgress); } }
    private int BallStage { get { return settings.StackBase <= 0 ? 0 : settings.StackMiddle <= 0 ? 1 : 2; } }
    private float TargetRadius { get { return BallStage == 0 ? BaseRadius : BallStage == 1 ? BodyRadius : HeadRadius; } }
    private float SnowThickness { get { return BallStage == 0 ? 2.8f : BallStage == 1 ? 1.6f : .8f; } }
    private bool BallReady { get { return BallProgress >= .999999f; } }

    internal void Placing(bool active, bool treeOnly = false)
    {
        placing = active;
        placingTreeOnly = active && treeOnly;
    }
    internal SceneItem HoverHint;

    private float BallSpawn(ScreenLayer layer)
    {
        if (settings.BallProgress > 0) return settings.BallPosition;
        float width = layer.WorkArea.Width / layer.Scale;
        float near = settings.StackBase > 0 ? settings.StackPosition : settings.Snowman ? settings.SnowmanPosition : .55f;
        float spawn = near + (near < .5f ? 44 : -44) / width;
        if (settings.Tree)
        {
            float tree = (Anchor(layer, SceneItem.Tree).X - layer.WorkArea.Left) / layer.WorkArea.Width;
            float clearance = (FirHalf + StarterRadius + 2) / width;
            if (Math.Abs(spawn - tree) < clearance)
            {
                bool placeLeft = tree + clearance > 1 || (tree >= clearance && spawn < tree);
                spawn = tree + (placeLeft ? -clearance : clearance);
            }
        }
        return spawn;
    }

    private static float Position(ScreenLayer layer, float fraction, float margin)
    {
        float width = layer.WorkArea.Width;
        margin = Math.Min(width / 2, margin * layer.Scale);
        return layer.WorkArea.Left + SnowBank.Clamp(fraction * width, margin, width - margin);
    }

    private static PointF Foot(ScreenLayer layer, float x)
    {
        return new PointF(x, layer.WorkArea.Bottom - .45f * layer.Floor.Depth(x - layer.WorkArea.Left));
    }

    private static PointF BuiltFoot(ScreenLayer layer, float fraction)
    {
        return Foot(layer, Position(layer, fraction, 22));
    }

    internal PointF Anchor(ScreenLayer layer, SceneItem item)
    {
        switch (item)
        {
            case SceneItem.Tree: return new PointF(Position(layer, settings.TreePosition, TreeCanvasHalf), layer.WorkArea.Bottom);
            case SceneItem.Snowman: return Foot(layer, Position(layer, settings.SnowmanPosition, 27));
            case SceneItem.BuiltSnowman:
                return selectedBuilt >= 0 && selectedBuilt < settings.BuiltSnowmen.Count
                    ? BuiltFoot(layer, settings.BuiltSnowmen[selectedBuilt]) : PointF.Empty;
            case SceneItem.Snowball:
                float x = Position(layer, rolling ? ballPosition : BallSpawn(layer), BallRadius + 2);
                return new PointF(x, layer.WorkArea.Bottom - layer.Floor.Depth(x - layer.WorkArea.Left));
            default: return PointF.Empty;
        }
    }

    internal void SetPosition(ScreenLayer layer, SceneItem item, float screenX)
    {
        float fraction = (screenX - layer.WorkArea.Left) / layer.WorkArea.Width;
        switch (item)
        {
            case SceneItem.Snowman: settings.SnowmanPosition = SnowBank.Clamp(fraction, 0, 1); break;
            case SceneItem.Tree:
                settings.TreePosition = SnowBank.Clamp(fraction, 0, 1);
                SyncGroundShelter(layer);
                break;
            case SceneItem.BuiltSnowman:
                if (selectedBuilt >= 0 && selectedBuilt < settings.BuiltSnowmen.Count)
                    settings.BuiltSnowmen[selectedBuilt] = SnowBank.Clamp(fraction, 0, 1);
                break;
        }
    }

    internal void SyncGroundShelter(ScreenLayer layer)
    {
        if (layer.Primary && settings.Tree)
            layer.Floor.SetShelter(Anchor(layer, SceneItem.Tree).X - layer.WorkArea.Left, FirHalf * layer.Scale);
        else layer.Floor.SetShelter(0, 0);
    }

    internal void SeedTreeSnow(ScreenLayer layer)
    {
        if (!layer.Primary || treeSeeded) return;
        treeSeeded = true;
        if (!settings.Tree || !settings.Accumulate) return;
        float x = Anchor(layer, SceneItem.Tree).X - layer.WorkArea.Left;
        float distance = (FirHalf + 12) * layer.Scale;
        float depth = .5f * (layer.Floor.Depth(x - distance) + layer.Floor.Depth(x + distance)) / layer.Scale;
        for (int j = 0; j < branchSnow.Length; j++)
            branchSnow[j] = Math.Min(3, depth * (.35f + (j * 3 % 7) * .065f)) * SnowMassPerDip(j);
        treeDirty = foliageDirty = true;
    }

    internal RectangleF BoundsFor(ScreenLayer layer, SceneItem item)
    {
        if (!layer.Primary || (item == SceneItem.Snowball && !rolling && (!settings.Accumulate || placing)) || (item == SceneItem.Tree && !settings.Tree)
            || (item == SceneItem.Snowman && !settings.Snowman) || item == SceneItem.None) return RectangleF.Empty;
        if (item == SceneItem.BuiltSnowman && (selectedBuilt < 0 || selectedBuilt >= settings.BuiltSnowmen.Count))
            return RectangleF.Empty;
        PointF foot = Anchor(layer, item);
        float half = item == SceneItem.Tree ? TreeCanvasHalf : item == SceneItem.Snowball ? BallRadius + 2 : item == SceneItem.Snowman ? 25 : 19;
        float height = item == SceneItem.Tree ? TreeCanvasTop : item == SceneItem.Snowball ? 2 * half : item == SceneItem.Snowman ? 82 : 61;
        return new RectangleF(foot.X - half * layer.Scale, foot.Y - height * layer.Scale, 2 * half * layer.Scale, height * layer.Scale);
    }

    private static bool Circle(float x, float y, float cy, float radius)
    {
        return x * x + (y - cy) * (y - cy) <= radius * radius;
    }

    internal bool Hit(ScreenLayer layer, SceneItem item, Point p)
    {
        if (!layer.Primary) return false;
        float s = layer.Scale;
        if (item == SceneItem.BuiltSnowman)
        {
            for (int i = settings.BuiltSnowmen.Count - 1; i >= 0; i--)
            {
                PointF at = BuiltFoot(layer, settings.BuiltSnowmen[i]);
                float bx = (p.X - at.X) / s, by = (p.Y - at.Y) / s;
                if (Circle(bx, by, -13, 16) || Circle(bx, by, -33, 12) || Circle(bx, by, -48, 9))
                {
                    selectedBuilt = i;
                    return true;
                }
            }
            return false;
        }
        if (!BoundsFor(layer, item).Contains(p)) return false;
        PointF foot = Anchor(layer, item);
        float x = (p.X - foot.X) / s, y = (p.Y - foot.Y) / s;
        if (item == SceneItem.Snowball) return Circle(x, y, -BallRadius, BallRadius + 2);
        if (item == SceneItem.Snowman)
            return Circle(x, y, -14, 16) || Circle(x, y, -36, 12) || Circle(x, y, -54, 9.5f)
                || (Math.Abs(x) <= 8 && y < -59 && y > -79);
        EnsureTree(s);
        int px = p.X - (int)Math.Round(foot.X - TreeCanvasHalf * s);
        int py = p.Y - (int)Math.Round(foot.Y - TreeCanvasTop * s);
        return px >= 0 && py >= 0 && px < treeImage.Width && py < treeImage.Height && treeImage.GetPixel(px, py).A >= 80;
    }

    private static float SnowMassPerDip(int part) { return BranchWidth[part / 2] * .64f; }
    private float SnowDepth(int part) { return branchSnow[part] / SnowMassPerDip(part); }

    private float BranchY(int part, float u)
    {
        int t = part / 2;
        float side = (part % 2 == 0 ? 0 : t == 0 ? 12 : t == 1 ? 4 : 1);
        return BranchRoot[t] + (BranchTip[t] - BranchRoot[t]) * u + side * (.55f + .45f * u)
            + (13 + part % 3 * 2) * u * (1 - u);
    }

    private float Sway { get { return shakeTime <= 0 ? 0 : .039f * shakeTime / 1.4f * (float)Math.Sin((1.4f - shakeTime) * 14); } }

    private float Bend(int side)
    {
        float drop = 0;
        for (int j = side; j < branchSnow.Length; j += 2)
            drop += (.6f * Math.Min(6, SnowDepth(j)) + branchSpring[j]) * .25f;
        return (side == 0 ? -1 : 1) * drop / FirHalf;
    }

    private PointF TreePoint(float x, float y)
    {
        y += x * Bend(x < 0 ? 0 : 1);
        return new PointF(x - Sway * y, y);
    }

    internal float CatchHeight(ScreenLayer layer, float x, float previousY, float nextY, out int part,
        int firstTier = 0, float previousX = float.NaN)
    {
        part = -1;
        if (!layer.Primary || nextY < layer.WorkArea.Bottom - (TreeCanvasTop + 26) * layer.Scale || previousY > nextY)
            return float.PositiveInfinity;
        float s = layer.Scale, height = float.PositiveInfinity;
        if (settings.Snowman)
        {
            PointF man = Anchor(layer, SceneItem.Snowman);
            float dx = (x - man.X) / s;
            float y = man.Y - (74 + HatDepth + dx * .14f) * s;
            if (Math.Abs(dx) <= 6.5f && previousY <= y && nextY >= y) { height = y; part = 8; }
        }
        if (!settings.Tree) return height;
        PointF tree = Anchor(layer, SceneItem.Tree);
        if (float.IsNaN(previousX)) previousX = x;
        float y0 = (previousY - tree.Y) / s, y1 = (nextY - tree.Y) / s;
        float sway = Sway, start = (previousX - tree.X) / s + sway * y0, end = (x - tree.X) / s + sway * y1;
        if (Math.Min(start, end) >= FirHalf || Math.Max(start, end) <= -FirHalf) return height;
        int firstSide = Math.Min(start, end) < 0 ? 0 : 1, lastSide = Math.Max(start, end) < 0 ? 0 : 1;
        float leftBend = firstSide == 0 ? Bend(0) : 0, rightBend = lastSide == 1 ? Bend(1) : 0;
        if (Math.Abs(end - start) < .001f && Math.Abs(end) < FirHalf)
        {
            int col = Math.Min(FirSkyline.Length - 1, (int)((end + FirHalf) / (2 * FirHalf) * FirSkyline.Length));
            float sky = FirSkyline[col], outer = tree.Y + (sky + (end < 0 ? leftBend : rightBend) * end) * s;
            int tier = TreeTier(sky);
            if (tier >= firstTier && previousY <= outer && outer <= nextY && outer < height)
            { height = outer; part = 2 * tier + firstSide; }
        }
        else
        {
            // 沿轨迹采样原画的针叶遮罩；针叶间的透明缝允许雪穿过。
            float dy = y1 - y0, dx = end - start;
            int steps = Math.Max(1, (int)Math.Ceiling(Math.Max(Math.Abs(dx), Math.Abs(dy)) * FirRows / FirHeight));
            bool outside = !InsideFir(start, y0 - start * (start < 0 ? leftBend : rightBend));
            for (int i = 1; i <= steps; i++)
            {
                float t = (float)i / steps, localX = start + dx * t;
                float localY = y0 + dy * t - localX * (localX < 0 ? leftBend : rightBend);
                bool inside = InsideFir(localX, localY);
                int tier = TreeTier(localY);
                if (outside && inside && tier >= firstTier)
                {
                    float contact = previousY + (nextY - previousY) * t;
                    if (contact < height) { height = contact; part = 2 * tier + (localX < 0 ? 0 : 1); }
                    break;
                }
                outside = !inside;
            }
        }
        for (int j = 2 * firstTier; j < Perches.Length; j++)
        {
            int side = j % 2;
            if (side < firstSide || side > lastSide) continue;
            float bend = side == 0 ? leftBend : rightBend, depth = SnowDepth(j);
            foreach (var perch in Perches[j])
            {
                float t = perch.Contact(start, end, y0 - bend * start + depth, y1 - bend * end + depth);
                if (t <= 1)
                {
                    float contact = previousY + (nextY - previousY) * t;
                    if (contact < height) { height = contact; part = j; }
                }
            }
        }
        return height;
    }

    private static int TreeTier(float y) { return y < -132 ? 0 : y < -101 ? 1 : y < -66 ? 2 : 3; }

    private static bool InsideFir(float x, float y)
    {
        if (x < -FirHalf || x >= FirHalf || y < -FirHeight || y >= 0) return false;
        int w = FirSkyline.Length;
        int col = Math.Min(w - 1, (int)((x + FirHalf) * w / (2 * FirHalf)));
        int row = Math.Min(FirRows - 1, (int)((y / FirHeight + 1) * FirRows));
        return FirMask[row * w + col] != 0;
    }

    internal void Land(ScreenLayer layer, int part, float mass, bool heavy, Snowfall snow)
    {
        float s = layer.Scale;
        if (part == 8)
        {
            hatSnow += mass / (s * s);
            if (hatSnow > 68 || heavy) ShakeHat(layer, snow);
            return;
        }
        if (part < 0 || part >= branchSnow.Length) return;
        branchSnow[part] += mass / (s * s);
        float capacity = (6 + part % 3) * SnowMassPerDip(part);
        if (branchSnow[part] > capacity)
        {
            // 表层滑开后留一点承重余量，避免每一片新雪都触发一次滑落。
            branchSpeed[part] = Math.Min(22, branchSpeed[part] + 12);
            ShedBranch(layer, part, branchSnow[part] - .9f * capacity, true, snow);
        }
        else if (heavy) branchSpeed[part] = Math.Min(18, branchSpeed[part] + 8);
        float depth = Math.Min(8, SnowDepth(part)), previous = paintedDepth[part];
        if (Math.Abs(depth - previous) * imageScale >= .35f || (depth >= .14f) != (previous >= .14f))
            foliageDirty = true;
    }

    private void ShedBranch(ScreenLayer layer, int j, float amount, bool sliding, Snowfall snow)
    {
        if (amount < .3f) return;
        branchSnow[j] -= amount;
        foliageDirty = true;
        int n = Math.Max(1, Math.Min(12, (int)Math.Ceiling(amount / 11)));
        float s = layer.Scale, sign = j % 2 == 0 ? -1 : 1;
        PointF tree = Anchor(layer, SceneItem.Tree);
        for (int k = 0; k < n; k++)
        {
            var perch = Perches[j][k % Perches[j].Length];
            float u = sliding ? .68f + .27f * snow.Random() : .12f + .76f * snow.Random();
            PointF p = TreePoint(perch.X + perch.Width * u, perch.Height(u));
            snow.DropDecorationSnow(tree.X + p.X * s,
                tree.Y + p.Y * s, sign * (6 + snow.Random() * 24) * s,
                (5 + snow.Random() * 16) * s, amount * s * s / n, s, sliding ? j / 2 + 1 : -1);
        }
    }

    internal void ShakeTree(ScreenLayer layer, Snowfall snow)
    {
        if (!settings.Tree || !layer.Primary) return;
        treeDirty = true;
        foliageDelay = 0;
        shakeTime = 1.4f;
        for (int j = 0; j < branchSnow.Length; j++)
        {
            branchSpeed[j] = (j % 2 == 0 ? 1 : -1) * (38 + 4 * j);
            ShedBranch(layer, j, branchSnow[j] * .9f, false, snow);
        }
    }

    private void ShakeHat(ScreenLayer layer, Snowfall snow)
    {
        PointF at = Anchor(layer, SceneItem.Snowman);
        float s = layer.Scale;
        float amount = hatSnow;
        hatSnow = 0;
        hatTime = .65f;
        int n = Math.Max(1, Math.Min(12, (int)Math.Ceiling(amount / 10)));
        for (int k = 0; k < n; k++)
            snow.DropDecorationSnow(at.X + (3 + 9 * snow.Random()) * s, at.Y - 74 * s,
                (30 + 48 * snow.Random()) * s, -18 * s, amount * s * s / n, s);
    }

    internal void Update(float dt, ScreenLayer layer, Snowfall snow)
    {
        if (!layer.Primary) return;
        if (settings.Accumulate && !placing) CollapseBuriedSnowmen(layer, snow);
        if (shakeTime > 0) treeDirty = true;
        shakeTime = Math.Max(0, shakeTime - dt);
        hatTime = Math.Max(0, hatTime - dt);
        foliageDelay = Math.Max(0, foliageDelay - dt);
        for (int j = 0; j < branchSnow.Length; j++)
        {
            if (branchSpeed[j] == 0 && branchSpring[j] == 0) continue;
            float h = Math.Min(dt, .04f);
            branchSpeed[j] += (-130 * branchSpring[j] - 9 * branchSpeed[j]) * h;
            branchSpring[j] += branchSpeed[j] * h;
            if (Math.Abs(branchSpeed[j]) + Math.Abs(branchSpring[j]) < .02f)
                branchSpeed[j] = branchSpring[j] = 0;
        }
    }

    private void CollapseBuriedSnowmen(ScreenLayer layer, Snowfall snow)
    {
        bool collapsed = false;
        float scale = layer.Scale;
        int edge = layer.WorkArea.Bottom, left = layer.WorkArea.Left;
        for (int i = settings.BuiltSnowmen.Count - 1; i >= 0; i--)
        {
            PointF foot = BuiltFoot(layer, settings.BuiltSnowmen[i]);
            float surface = edge - layer.Floor.SurfaceDepth(foot.X - left);
            if (surface >= foot.Y - (BuiltHeight + .75f) * scale) continue;

            settings.BuiltSnowmen.RemoveAt(i);
            collapsed = true;
            ScatterSnowman(layer, snow, foot, BaseRadius, BuiltSnowArea, 0);
        }
        if (collapsed)
        {
            selectedBuilt = -1;
            settings.Save();
        }
    }

    internal bool HitSnowmenWithPlow(ScreenLayer layer, float from, float to, Snowfall snow)
    {
        if (!settings.PlowBreaksSnowmen || from == to) return false;
        float left = Math.Min(from, to), right = Math.Max(from, to);
        float scale = layer.Scale;
        int direction = Math.Sign(to - from);
        bool hit = false;
        if (settings.Snowman)
        {
            PointF foot = Anchor(layer, SceneItem.Snowman);
            if (OverlapsPlow(foot.X, 15 * scale, left, right))
            {
                settings.Snowman = false;
                hatSnow = hatTime = 0;
                ScatterSnowman(layer, snow, foot, 15, BuiltSnowArea, direction);
                hit = true;
            }
        }

        for (int i = settings.BuiltSnowmen.Count - 1; i >= 0; i--)
        {
            PointF foot = BuiltFoot(layer, settings.BuiltSnowmen[i]);
            if (!OverlapsPlow(foot.X, BaseRadius * scale, left, right)) continue;
            settings.BuiltSnowmen.RemoveAt(i);
            ScatterSnowman(layer, snow, foot, BaseRadius, BuiltSnowArea, direction);
            hit = true;
        }

        if (settings.StackBase > 0)
        {
            PointF foot = BuiltFoot(layer, settings.StackPosition);
            float radius = settings.StackBase, middle = settings.StackMiddle;
            if (OverlapsPlow(foot.X, radius * scale, left, right))
            {
                // 保留手里的雪球大小，按新底座的尺寸重算进度。
                settings.BallProgress *= (TargetRadius * TargetRadius - StarterRadius * StarterRadius)
                    / (BaseRadius * BaseRadius - StarterRadius * StarterRadius);
                settings.StackBase = settings.StackMiddle = 0;
                ScatterSnowman(layer, snow, foot, radius, radius * radius + middle * middle, direction);
                hit = true;
            }
        }

        if (hit)
        {
            selectedBuilt = -1;
            settings.Save();
        }
        return hit;
    }

    private static bool OverlapsPlow(float center, float radius, float left, float right)
    {
        return center + radius >= left && center - radius <= right;
    }

    private static void ScatterSnowman(ScreenLayer layer, Snowfall snow, PointF foot, float radius, float area, int direction)
    {
        const int pieces = 12;
        float s = layer.Scale, mass = (float)Math.PI * area * s * s / pieces;
        for (int k = 0; k < pieces; k++)
        {
            float offset = (2f * k / (pieces - 1) - 1) * radius;
            float x = foot.X + offset * s;
            float relativeX = x - layer.WorkArea.Left;
            float depth = Math.Max(layer.Floor.Depth(relativeX), layer.Floor.SurfaceDepth(relativeX));
            float lift = direction == 0 ? 1 : 3 + k * 2.7f;
            snow.DropDecorationSnow(x, layer.WorkArea.Bottom - depth - lift * s,
                (Math.Sign(offset) * (35 + snow.Random() * 45) + direction * 104) * s,
                -(55 + snow.Random() * 45) * s, mass, s);
        }
    }

    internal void ClearSnow()
    {
        treeDirty = foliageDirty = true;
        foliageDelay = 0;
        treeSeeded = true;
        hatSnow = 0;
        Array.Clear(branchSnow, 0, branchSnow.Length);
        ResetBall();
    }

    internal void BeginBall(ScreenLayer layer)
    {
        CancelBall(layer);
        ballPosition = BallSpawn(layer);
        rolledFloor = layer.Floor;
        rollProgress = settings.BallProgress;
        thinTrail = false;
        rolling = true;
    }

    internal void RollBall(ScreenLayer layer, float screenX)
    {
        if (!rolling || layer.Floor != rolledFloor) return;
        float s = layer.Scale;
        float width = layer.WorkArea.Width, oldX = ballPosition * width;
        ballPosition = SnowBank.Clamp((screenX - layer.WorkArea.Left) / width, 0, 1);
        float newX = ballPosition * width;
        // 球心停在屏内，球贴边时让本次扫过的接触区延伸到最外列。
        float edge = (BallRadius + 2) * s + 1;
        oldX = oldX <= edge ? 0 : oldX >= width - edge ? width : oldX;
        newX = newX <= edge ? 0 : newX >= width - edge ? width : newX;
        // 工作区宽度乘等效浮雪厚度，均换算成物理像素，和地面取出的面积直接相除。
        float target = layer.WorkArea.Width * SnowThickness * s;
        float collected = rolledFloor.CollectTrail(oldX, newX, BallRadius * s, (1 - rollProgress) * target, trail);
        if (oldX != newX) thinTrail = collected < Math.Abs(newX - oldX) * .15f * s;
        rollProgress = Math.Min(1, rollProgress + collected / target);
    }

    internal bool FinishBall(ScreenLayer layer)
    {
        if (!rolling || rolledFloor != layer.Floor)
        {
            CancelBall(layer);
            return false;
        }
        float x = (Anchor(layer, SceneItem.Snowball).X - layer.WorkArea.Left) / layer.WorkArea.Width;
        if (!BallReady)
        {
            bool changed = rollProgress > 0 && (settings.BallProgress != rollProgress || settings.BallPosition != x);
            if (changed) { settings.BallProgress = rollProgress; settings.BallPosition = x; }
            EndRoll();
            return changed;
        }
        if (BallStage == 0)
        {
            settings.StackBase = TargetRadius;
            settings.StackPosition = x;
        }
        else if (BallStage == 1) settings.StackMiddle = TargetRadius;
        else
        {
            settings.BuiltSnowmen.Add(settings.StackPosition);
            settings.StackBase = settings.StackMiddle = 0;
        }
        ResetBall();
        return true;
    }

    internal void CancelBall(ScreenLayer layer)
    {
        if (rolling && rolledFloor != null) rolledFloor.ReturnTrail(trail);
        EndRoll();
    }

    internal void ResetBall()
    {
        settings.BallProgress = 0;
        settings.BallPosition = .55f;
        EndRoll();
    }

    private void EndRoll()
    {
        trail.Clear();
        rolling = false;
        rolledFloor = null;
        rollProgress = 0;
    }

    internal void DrawScene(Graphics g, ScreenLayer layer, Wind wind)
    {
        if (!layer.Primary) return;
        float s = layer.Scale;
        EnsureScale(s);
        if (settings.Tree)
        {
            EnsureTree(s);
            DrawAt(g, treeImage, Anchor(layer, SceneItem.Tree), TreeCanvasHalf, TreeCanvasTop, s);
        }
        if (settings.Snowman) DrawSnowman(g, layer, wind);
        if (settings.BuiltSnowmen.Count > 0)
        {
            if (builtImage == null)
            {
                builtImage = NewImage(45, 62, s);
                using (var canvas = Graphics.FromImage(builtImage))
                {
                    canvas.SmoothingMode = SmoothingMode.AntiAlias;
                    canvas.ScaleTransform(s, s);
                    canvas.TranslateTransform(22, 59);
                    PaintStack(canvas, BaseRadius, BodyRadius, true);
                }
            }
            foreach (float position in settings.BuiltSnowmen)
                DrawAt(g, builtImage, BuiltFoot(layer, position), 22, 59, s);
        }
        if (settings.StackBase > 0)
        {
            PointF at = BuiltFoot(layer, settings.StackPosition);
            GraphicsState state = g.Save();
            g.TranslateTransform(at.X, at.Y);
            g.ScaleTransform(s, s);
            PaintStack(g, settings.StackBase, settings.StackMiddle, false);
            g.Restore(state);
        }
        if (placing && (!placingTreeOnly || settings.Tree))
        {
            RectangleF bounds = RectangleF.Empty;
            if (settings.Tree) bounds = BoundsFor(layer, SceneItem.Tree);
            else if (settings.Snowman) bounds = BoundsFor(layer, SceneItem.Snowman);
            else if (settings.BuiltSnowmen.Count > 0)
            {
                PointF at = BuiltFoot(layer, settings.BuiltSnowmen[0]);
                bounds = new RectangleF(at.X - 18 * s, at.Y - 58 * s, 36 * s, 58 * s);
            }
            if (!bounds.IsEmpty) DrawHint(g, layer, bounds.Left + bounds.Width / 2, bounds.Top - 4 * s,
                placingTreeOnly ? "拖动圣诞树 · Esc 取消" : "拖动装饰 · Esc 取消");
            using (var pen = new Pen(Color.FromArgb(210, 183, 226, 244), 1.3f * s))
            {
                pen.DashStyle = DashStyle.Dot;
                if (settings.Tree) DrawGuide(g, pen, BoundsFor(layer, SceneItem.Tree));
                if (placingTreeOnly) return;
                if (settings.Snowman) DrawGuide(g, pen, BoundsFor(layer, SceneItem.Snowman));
                foreach (float fraction in settings.BuiltSnowmen)
                {
                    PointF at = BuiltFoot(layer, fraction);
                    DrawGuide(g, pen, new RectangleF(at.X - 18 * s, at.Y - 58 * s, 36 * s, 58 * s));
                }
            }
        }
    }

    internal void DrawSnowball(Graphics g, ScreenLayer layer)
    {
        if (placing) return;
        float s = layer.Scale;
        if (settings.Tree && HoverHint == SceneItem.Tree && !rolling)
        {
            RectangleF tree = BoundsFor(layer, SceneItem.Tree);
            DrawHint(g, layer, tree.Left + tree.Width / 2, tree.Top - 3 * s, "点一下摇落枝头雪");
        }
        if (!settings.Accumulate) return;
        PointF foot = Anchor(layer, SceneItem.Snowball);
        float radius = BallRadius;
        GraphicsState state = g.Save();
        g.TranslateTransform(foot.X, foot.Y);
        g.ScaleTransform(s, s);
        using (var shadow = new SolidBrush(Color.FromArgb(62, 87, 119, 147)))
            g.FillEllipse(shadow, -radius * .8f, -2, 1.6f * radius, 3);
        using (var outline = new Pen(Color.FromArgb(217, 122, 158, 185)))
            Ball(g, outline, 0, -radius, radius);
        g.Restore(state);
        if (!rolling && HoverHint != SceneItem.Snowball) return;
        string stage = BallStage == 0 ? "底座" : BallStage == 1 ? "身体" : "脑袋";
        string progress = stage + (BallProgress > 0 && BallProgress < .01f ? " 不足 1%" : " " + (int)(100 * BallProgress) + "%");
        string hint;
        if (!rolling) hint = BallProgress > 0 ? progress + " · 拖动续滚" : "按住雪球，沿雪地拖动";
        else if (BallReady) hint = stage + "已滚满 · 松手堆起";
        else if (thinTrail) hint = progress + " · 可松手等雪积厚";
        else hint = progress + " · 松手可续滚";
        DrawHint(g, layer, foot.X, foot.Y - (2 * radius + 8) * s, hint);
    }

    private static Bitmap NewImage(int width, int height, float s)
    {
        return new Bitmap((int)Math.Ceiling(width * s), (int)Math.Ceiling(height * s),
            System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
    }

    private void EnsureScale(float s)
    {
        if (imageScale == s) return;
        if (treeImage != null) treeImage.Dispose();
        if (foliageImage != null) foliageImage.Dispose();
        if (builtImage != null) builtImage.Dispose();
        if (scaledFir != null) scaledFir.Dispose();
        if (scaledOrnaments != null) scaledOrnaments.Dispose();
        foliageImage = treeImage = builtImage = null;
        scaledFir = scaledOrnaments = null;
        imageScale = s;
        treeDirty = foliageDirty = true;
    }

    private void EnsureTree(float s)
    {
        EnsureScale(s);
        if (treeImage == null) treeImage = NewImage(TreeCanvasHalf * 2, TreeCanvasTop + 5, s);
        if (foliageDirty && (foliageImage == null || foliageDelay == 0))
        {
            RefreshFoliage(s);
            foliageDelay = .12f;
            treeDirty = true;
        }
        float leftBend = Bend(0), rightBend = Bend(1);
        float bendChange = Math.Max(Math.Abs(leftBend - paintedLeftBend), Math.Abs(rightBend - paintedRightBend));
        if (!treeDirty && treeLights == settings.Lights && bendChange * FirHalf * s < .48f) return;
        using (var canvas = Graphics.FromImage(treeImage))
        {
            canvas.Clear(Color.Transparent);
            canvas.SmoothingMode = SmoothingMode.AntiAlias;
            canvas.InterpolationMode = InterpolationMode.Bilinear;
            canvas.PixelOffsetMode = PixelOffsetMode.HighQuality;
            canvas.ScaleTransform(s, s);
            canvas.TranslateTransform(TreeCanvasHalf, TreeCanvasTop);
            PaintFir(canvas);
        }
        if (treeFootMask != null) treeFootMask.Dispose();
        treeFootMask = settings.Lights ? GetTreeFootMask(s) : null;
        treeDirty = false;
        treeLights = settings.Lights;
        paintedLeftBend = leftBend;
        paintedRightBend = rightBend;
    }

    private unsafe Region GetTreeFootMask(float s)
    {
        int top = Math.Max(0, (int)((TreeCanvasTop - 40) * s));
        var band = Rectangle.FromLTRB(0, top, treeImage.Width, treeImage.Height);
        var bits = treeImage.LockBits(band, System.Drawing.Imaging.ImageLockMode.ReadOnly, treeImage.PixelFormat);
        try
        {
            using (var path = new GraphicsPath(FillMode.Winding))
            {
                var regions = new List<Rectangle>();
                for (int y = 0; y < band.Height; y++)
                {
                    byte* row = (byte*)bits.Scan0 + y * bits.Stride;
                    int start = -1;
                    for (int x = 0; x <= band.Width; x++)
                    {
                        if (x < band.Width && row[x * 4 + 3] >= 80) { if (start < 0) start = x; }
                        else if (start >= 0)
                        {
                            regions.Add(new Rectangle(start, top + y, x - start, 1));
                            start = -1;
                        }
                    }
                }
                if (regions.Count > 0) path.AddRectangles(regions.ToArray());
                return new Region(path);
            }
        }
        finally { treeImage.UnlockBits(bits); }
    }

    private static void DrawAt(Graphics g, Bitmap image, PointF anchor, float dx, float dy, float s)
    {
        Rectangle target = new Rectangle((int)Math.Round(anchor.X - dx * s), (int)Math.Round(anchor.Y - dy * s), image.Width, image.Height);
        g.DrawImage(image, target, 0, 0, image.Width, image.Height, GraphicsUnit.Pixel);
    }

    private static void DrawGuide(Graphics g, Pen pen, RectangleF bounds)
    {
        bounds.Inflate(pen.Width * 2, pen.Width * 2);
        g.DrawRectangle(pen, bounds.Left, bounds.Top, bounds.Width, bounds.Height);
    }

    private static void DrawHint(Graphics g, ScreenLayer layer, float x, float bottom, string text)
    {
        float s = layer.Scale;
        using (var font = new Font("Microsoft YaHei UI", 11 * s, FontStyle.Regular, GraphicsUnit.Pixel))
        using (var shade = new SolidBrush(Color.FromArgb(248, 34, 51, 61)))
        using (var ink = new SolidBrush(Color.WhiteSmoke))
        {
            SizeF size = g.MeasureString(text, font);
            float w = size.Width + 12 * s, h = size.Height + 5 * s;
            float left = SnowBank.Clamp(x - w / 2, layer.WorkArea.Left + 2 * s, layer.WorkArea.Right - w - 2 * s);
            g.FillRectangle(shade, left, bottom - h, w, h);
            g.DrawString(text, font, ink, left + 6 * s, bottom - h + 2 * s);
        }
    }

    private static void PaintStack(Graphics g, float bottom, float middle, bool complete)
    {
        using (var outline = new Pen(Color.FromArgb(175, 143, 173, 196)))
        {
            float y = -bottom * BaseOffset;
            Ball(g, outline, 0, y, bottom);
            if (middle <= 0) return;
            y -= (bottom + middle) * BodySpacing;
            Ball(g, outline, 0, y, middle);
            if (!complete) return;
            g.FillEllipse(Brushes.SaddleBrown, -1.4f, y - 1, 2.8f, 3);
            float head = y - (middle + HeadRadius) * HeadSpacing;
            Ball(g, outline, 0, head, HeadRadius);
            using (var scarf = new Pen(Color.FromArgb(193, 80, 57), 3.6f))
            {
                g.DrawArc(scarf, -7, head + 2, 14, 7, 8, 160);
                g.DrawLine(scarf, 4, head + 8, 7, head + 16);
            }
            g.FillEllipse(Brushes.DarkSlateGray, -3.8f, head - 1.8f, 2, 2);
            g.FillEllipse(Brushes.DarkSlateGray, 1.5f, head - 2, 2, 2);
            g.FillPolygon(Brushes.DarkOrange, new[] { new PointF(0, head), new PointF(8, head + 2), new PointF(0, head + 3) });
        }
    }

    private static Bitmap LoadFir()
    {
        using (var data = typeof(Decorations).Assembly.GetManifestResourceStream("ChristmasFir.png"))
        using (var png = new Bitmap(data))
        {
            var texture = NewImage(png.Width, png.Height, 1);
            using (Graphics canvas = Graphics.FromImage(texture))
                canvas.DrawImage(png, new Rectangle(0, 0, png.Width, png.Height), 0, 0,
                    png.Width, png.Height, GraphicsUnit.Pixel);
            return texture;
        }
    }

    private static unsafe float[] ReadSkyline()
    {
        var outline = new float[Fir.Width];
        var rect = new Rectangle(0, 0, Fir.Width, Fir.Height);
        var bits = Fir.LockBits(rect, System.Drawing.Imaging.ImageLockMode.ReadOnly,
            System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
        try
        {
            for (int x = 0; x < outline.Length; x++) outline[x] = float.PositiveInfinity;
            // 一次提取针叶的上缘和透明遮罩，后续碰撞只需查表。
            for (int y = 0; y < rect.Height; y++)
            {
                byte* row = (byte*)bits.Scan0 + y * bits.Stride;
                for (int x = 0; x < rect.Width; x++)
                {
                    if (row[4 * x + 3] < 100) continue;
                    if (float.IsPositiveInfinity(outline[x])) outline[x] = FirHeight * ((float)y / rect.Height - 1);
                    FirMask[y * rect.Width + x] = 1;
                }
            }
        }
        finally { Fir.UnlockBits(bits); }
        return outline;
    }

    private static unsafe Bitmap ReadOrnaments()
    {
        // 枝上积雪位于前排缎带和彩球背后。保留它们随枝条一起摆动的遮挡轮廓。
        var rect = new Rectangle(0, 0, Fir.Width, Fir.Height);
        Bitmap ornaments = Fir.Clone(rect, Fir.PixelFormat);
        var bits = ornaments.LockBits(rect, System.Drawing.Imaging.ImageLockMode.ReadWrite, ornaments.PixelFormat);
        try
        {
            for (int y = 0; y < rect.Height; y++)
            {
                byte* row = (byte*)bits.Scan0 + y * bits.Stride;
                for (int x = 0; x < rect.Width; x++)
                {
                    byte* pixel = row + x * 4;
                    if (pixel[2] - pixel[1] < 10 || pixel[2] * 10 < pixel[1] * 11)
                        *(int*)pixel = 0;
                }
            }
        }
        finally { ornaments.UnlockBits(bits); }
        return ornaments;
    }

    private void RefreshFoliage(float s)
    {
        if (foliageImage == null) foliageImage = NewImage(TreeCanvasHalf * 2, TreeCanvasTop + 5, s);
        if (scaledFir == null) scaledFir = ScaleFir(Fir, s);
        if (scaledOrnaments == null) scaledOrnaments = ScaleFir(FirOrnaments, s);
        using (var g = Graphics.FromImage(foliageImage))
        {
            g.Clear(Color.Transparent);
            g.DrawImageUnscaled(scaledFir, 0, 0);
            var state = g.Save();
            g.ScaleTransform(s, s);
            g.TranslateTransform(TreeCanvasHalf, TreeCanvasTop);
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            bool covered = false;
            for (int j = 0; j < branchSnow.Length; j++)
            {
                paintedDepth[j] = Math.Min(8, SnowDepth(j));
                if (paintedDepth[j] >= .14f) { PaintBranchSnow(g, j); covered = true; }
            }
            g.Restore(state);
            if (covered) g.DrawImageUnscaled(scaledOrnaments, 0, 0);
        }
        foliageDirty = false;
    }

    private static Bitmap ScaleFir(Bitmap source, float s)
    {
        var image = NewImage(TreeCanvasHalf * 2, TreeCanvasTop + 5, s);
        using (var g = Graphics.FromImage(image))
        {
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            g.ScaleTransform(s, s);
            g.TranslateTransform(TreeCanvasHalf, TreeCanvasTop);
            var target = new RectangleF(-FirHalf, -FirHeight, FirHalf * 2, FirHeight);
            g.DrawImage(source, target, new RectangleF(0, 0, source.Width, source.Height), GraphicsUnit.Pixel);
        }
        return image;
    }

    private void PaintFir(Graphics g)
    {
        // 树干中线共用同一根轴，两侧独立轻垂；树尖比根部摇得更远。
        float half = TreeCanvasHalf * imageScale;
        for (int side = 0; side < 2; side++)
        {
            var state = g.Save();
            float bend = Bend(side);
            using (var warp = new Matrix(1 - Sway * bend, bend, -Sway, 1, 0, 0))
                g.MultiplyTransform(warp);
            var source = new RectangleF(side * half, 0, half, foliageImage.Height);
            var target = new RectangleF((side - 1) * TreeCanvasHalf, -TreeCanvasTop, TreeCanvasHalf, foliageImage.Height / imageScale);
            g.DrawImage(foliageImage, target, source, GraphicsUnit.Pixel);
            g.Restore(state);
        }

        PaintBauble(g, 0, .76f, 3.3f, true);
        PaintBauble(g, 3, .42f, 3.7f, false);
        PaintBauble(g, 4, .80f, 3.9f, false);
        PaintBauble(g, 7, .63f, 4.2f, true);
        if (settings.Lights)
        {
            for (int j = 0; j < branchSnow.Length; j += 2)
            {
                float u = .28f + (j % 3) * .21f;
                float x = (j % 4 == 0 ? -1 : 1) * BranchWidth[j / 2] * u;
                PointF lamp = TreePoint(x, BranchY(j, u) + 5);
                using (var haze = new SolidBrush(Color.FromArgb(34, 255, 207, 130)))
                    g.FillEllipse(haze, lamp.X - 2.8f, lamp.Y - 2.8f, 5.6f, 5.6f);
                using (var light = new SolidBrush(Color.FromArgb(245, 227, 169)))
                    g.FillEllipse(light, lamp.X - 1.15f, lamp.Y - 1.15f, 2.3f, 2.3f);
            }
        }
        PointF tip = TreePoint(0, -FirHeight - 3);
        var star = new PointF[10];
        for (int i = 0; i < star.Length; i++)
        {
            double a = i * Math.PI / 5 - Math.PI / 2;
            float r = (i & 1) == 0 ? 9 : 3.8f;
            star[i] = new PointF(tip.X + (float)Math.Cos(a) * r, tip.Y + (float)Math.Sin(a) * r);
        }
        using (var gold = new LinearGradientBrush(new PointF(tip.X - 6, tip.Y - 9), new PointF(tip.X + 6, tip.Y + 7),
            Color.FromArgb(255, 237, 184), Color.FromArgb(203, 149, 69)))
            g.FillPolygon(gold, star);
        for (int i = 0; i < 10; i += 2)
            using (var facet = new SolidBrush(Color.FromArgb(i < 4 ? 53 : 28, 148, 96, 48)))
                g.FillPolygon(facet, new[] { tip, star[i], star[i + 1] });
    }

    private void PaintBauble(Graphics g, int j, float u, float r, bool red)
    {
        float x = (j % 2 == 0 ? -1 : 1) * BranchWidth[j / 2] * u;
        PointF root = TreePoint(x, BranchY(j, u) + 2.2f);
        float swing = shakeTime <= 0 ? 0 : (float)Math.Sin((1.4f - shakeTime) * 12 + j * .48f) * shakeTime * 3.7f;
        float cx = root.X + swing, top = root.Y + 4;
        using (var cord = new Pen(Color.FromArgb(235, 209, 168, 85), .7f))
            g.DrawLine(cord, root.X, root.Y, cx, top);
        var globe = new RectangleF(cx - r, top + .9f, 2 * r, 2 * r);
        using (var path = new GraphicsPath())
        {
            path.AddEllipse(globe);
            using (var glass = new PathGradientBrush(path))
            {
                glass.CenterPoint = new PointF(cx - .34f * r, top + .68f * r);
                glass.CenterColor = red ? Color.FromArgb(229, 105, 96) : Color.FromArgb(248, 220, 151);
                glass.SurroundColors = new[] { red ? Color.FromArgb(133, 36, 50) : Color.FromArgb(165, 112, 51) };
                g.FillPath(glass, path);
            }
        }
        g.FillRectangle(Brushes.DarkGoldenrod, cx - 1.2f, top - .3f, 2.4f, 1.7f);
        using (var highlight = new SolidBrush(Color.FromArgb(155, 255, 239, 207)))
            g.FillEllipse(highlight, cx - r * .48f, top + r * .54f, r * .4f, r * .26f);
    }

    private sealed class SnowPerch
    {
        internal readonly float X, Width;
        private readonly float[] heights = new float[13];

        internal SnowPerch(float x1, float y1, float x2, float y2)
        {
            X = (x1 / 150 - 1) * FirHalf;
            Width = (x2 - x1) / 150 * FirHalf;
            for (int i = 0; i < heights.Length; i++)
            {
                float u = (float)i / (heights.Length - 1);
                int px = (int)((x1 + (x2 - x1) * u) / 300 * Fir.Width);
                float line = (y1 + (y2 - y1) * u) / 386 * Fir.Height;
                int chosen = (int)line;
                float best = float.MinValue;
                for (int y = (int)line - 12; y <= line + 12; y++)
                {
                    Color leaf = Fir.GetPixel(px, y), above = Fir.GetPixel(px, y - 5);
                    if (leaf.A < 130 || leaf.G <= Math.Max(leaf.R, leaf.B) + 4) continue;
                    float score = leaf.G - above.G * above.A / 255f - Math.Abs(y - line) * 2.1f;
                    if (score > best) { chosen = y; best = score; }
                }
                heights[i] = FirHeight * ((float)chosen / Fir.Height - 1);
            }
            var raw = (float[])heights.Clone();
            for (int i = 1; i < heights.Length - 1; i++)
                heights[i] = .23f * raw[i - 1] + .54f * raw[i] + .23f * raw[i + 1];
        }

        internal float Height(float u)
        {
            float col = SnowBank.Clamp(u, 0, 1) * (heights.Length - 1);
            int i = (int)col;
            return i + 1 == heights.Length ? heights[i] : heights[i] + (heights[i + 1] - heights[i]) * (col - i);
        }

        internal float Contact(float x0, float x1, float y0, float y1)
        {
            float u = (x0 - X) / Width, du = (x1 - x0) / Width;
            if (Math.Min(u, u + du) > 1 || Math.Max(u, u + du) < 0) return float.PositiveInfinity;
            float begin = 0, end = 1;
            if (du != 0)
            {
                float a = -u / du, b = (1 - u) / du;
                begin = Math.Max(0, Math.Min(a, b));
                end = Math.Min(1, Math.Max(a, b));
            }
            // 先裁到枝托宽度，再比较相对雪面的高度。只接从上方跨过雪面的轨迹。
            float dy = y1 - y0, t0 = begin, d0 = y0 + dy * t0 - Height(u + du * t0);
            int steps = Math.Max(1, (int)Math.Ceiling(Math.Abs(du) * (end - begin) * (heights.Length - 1)));
            for (int i = 1; i <= steps; i++)
            {
                float t = begin + (end - begin) * i / steps, d = y0 + dy * t - Height(u + du * t);
                if (d0 <= 0 && d >= 0) return d == d0 ? t0 : t0 + (t - t0) * (-d0 / (d - d0));
                t0 = t; d0 = d;
            }
            return float.PositiveInfinity;
        }
    }

    private void PaintBranchSnow(Graphics g, int j)
    {
        float depth = Math.Min(8, SnowDepth(j));
        float spread = Math.Min(.97f, .24f + .20f * depth);
        for (int k = 0; k < Perches[j].Length; k++)
        {
            SnowPerch perch = Perches[j][k];
            float h = depth * (1.16f + ((j + k) % 3) * .09f);
            var top = new PointF[9];
            var underside = new PointF[top.Length];
            for (int i = 0; i < top.Length; i++)
            {
                float t = (float)i / (top.Length - 1), u = .5f + (t - .5f) * spread;
                float x = perch.X + perch.Width * u, y = perch.Height(u);
                float mound = (float)Math.Sin(Math.PI * t);
                float tuft = (float)Math.Cos(t * Math.PI * 4 + j + k);
                top[i] = new PointF(x, y - h * (.34f + mound * (.63f + .20f * tuft)));
                underside[top.Length - i - 1] = new PointF(x, y + h * (.11f + mound * (.17f + .07f * tuft)));
            }
            int last = top.Length - 1;
            float round = Math.Sign(perch.Width) * Math.Min(1.7f, .45f * h);
            using (var cap = new GraphicsPath())
            {
                cap.AddCurve(top, .38f);
                cap.AddBezier(top[last], new PointF(top[last].X + round, top[last].Y),
                    new PointF(underside[0].X + round, underside[0].Y), underside[0]);
                cap.AddCurve(underside, .36f);
                cap.AddBezier(underside[last], new PointF(underside[last].X - round, underside[last].Y),
                    new PointF(top[0].X - round, top[0].Y), top[0]);
                cap.CloseFigure();
                RectangleF bounds = cap.GetBounds();
                using (var powder = new LinearGradientBrush(new PointF(0, bounds.Top - .05f), new PointF(0, bounds.Bottom + .05f),
                    Color.FromArgb(255, 250, 253, 255), Color.FromArgb(248, 175, 202, 224)))
                    g.FillPath(powder, cap);
            }
        }
    }
}
