using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Windows.Forms;

internal sealed class Snowplow : IDisposable
{
    private const float Width = 120, Half = Width / 2, FallTime = .86f, Speed = 225, BucketCapacity = 290;
    private const float RearWheel = -37, FrontWheel = -.2f, WheelCenter = (RearWheel + FrontWheel) / 2;
    private Bitmap body, wheel;
    private float scale, x, age, wheelAngle, puffDelay, speed, bucketSnow, bump;
    private float rideHeight, slope;
    private int facing;
    internal ScreenLayer Layer { get; private set; }

    internal void Start(ScreenLayer layer)
    {
        if (body == null) body = Load("Snowplow.png");
        if (wheel == null) wheel = Load("SnowplowWheel.png");
        Layer = layer;
        scale = Math.Min(layer.Scale, layer.WorkArea.Width / (Width + 2));
        x = layer.WorkArea.Left + Math.Max(Half * scale, .24f * layer.WorkArea.Width);
        age = wheelAngle = puffDelay = speed = bucketSnow = bump = rideHeight = slope = 0;
        facing = 1;
    }

    internal void Stop()
    {
        if (Layer == null) return;
        UnloadBucket();
        Layer = null;
    }

    internal void Update(float dt, int direction, Snowfall snow)
    {
        var layer = Layer;
        var area = layer.WorkArea;
        float previousAge = age;
        age = Math.Min(FallTime + 1, age + dt);
        FollowTerrain(dt, snow.CanPlow, previousAge < FallTime);
        if (age < FallTime) return;
        float half = Half * scale;
        if (previousAge < FallTime)
        {
            if (snow.CanPlow)
            {
                float removed = layer.Floor.Shear(x - half - area.Left, x + half - area.Left, shallow: true);
                if (removed > 0)
                {
                    float sprayMass = removed * .5f;
                    layer.Floor.Deposit(x - half - area.Left - layer.Floor.Step, sprayMass);
                    layer.Floor.Deposit(x + half - area.Left + layer.Floor.Step, sprayMass);
                    float impactY = area.Bottom - rideHeight - 4 * scale;
                    snow.Puff(x - half * .6f, impactY, scale, 13, -1);
                    snow.Puff(x + half * .6f, impactY, scale, 13, 1);
                }
            }
            return;
        }
        puffDelay -= dt;
        bump = Math.Max(0, bump - dt * 4.8f);
        float depth = snow.CanPlow ? layer.Floor.Depth(x + facing * half - area.Left) / scale : 0;
        float load = Math.Min(.48f, .008f * depth + .29f * bucketSnow / BucketCapacity);
        bool braking = direction == 0 || speed * direction < 0;
        float terrainDrag = Math.Min(.38f, rideHeight / (145 * scale));
        float target = braking ? 0 : direction * Speed * (1 - load) * (1 - terrainDrag);
        float change = (braking ? 1180 : 490) * dt;
        speed += SnowBank.Clamp(target - speed, -change, change);
        if (speed == 0) return;

        int movement = Math.Sign(speed);
        float next = SnowBank.Clamp(x + speed * scale * dt, area.Left + half, area.Right - half);
        float distance = Math.Abs(next - x);
        if (distance == 0) { speed = 0; return; }
        if (movement != facing)
        {
            UnloadBucket();
            facing = movement;
        }
        bool atEdge = next == (facing > 0 ? area.Right - half : area.Left + half);
        float from = x + facing * half - area.Left;
        float to = atEdge ? (facing > 0 ? layer.Floor.Width : 0) : next + facing * half - area.Left;
        x = next;
        wheelAngle = (wheelAngle + distance / (15 * scale) * 57.3f) % 360;

        if (snow.Scene.HitSnowmenWithPlow(layer, area.Left + from, area.Left + to, snow))
        {
            speed *= .51f;
            bump = 1;
        }
        if (!snow.CanPlow) return;
        depth = layer.Floor.Depth(to);
        // 车在雪面上时铲刀也抬高，等车轮沿刚铲过的雪面下沉，再逐层铲低。
        float bladeHeight = Math.Max(0, rideHeight - 17 * scale);
        float cleared = layer.Floor.Shear(from, to, retainDepth: bladeHeight) / (scale * scale);
        bucketSnow += cleared;
        if (atEdge)
        {
            // 把边沿最后几列和铲斗里的雪一起推出去。
            bucketSnow += layer.Floor.Shear(to - facing * Math.Max(16 * scale, layer.Floor.Step * 2), to) / (scale * scale);
            if (bucketSnow > 0)
                snow.Puff(area.Left + to - facing * 9 * scale, area.Bottom - Math.Max(rideHeight, 6 * scale), scale, 11, facing);
            bucketSnow = 0;
            speed = 0;
            return;
        }
        // 铲斗把松雪推到前面，厚雪会从铲口翻出去。
        float spill = Math.Max(bucketSnow - BucketCapacity, bucketSnow * distance / (125 * scale));
        bucketSnow -= spill;
        float spillAt = to + facing * Math.Max(25 * scale, layer.Floor.Step * 3);
        if (spill > 0 && spillAt > 0 && spillAt < layer.Floor.Width)
            layer.Floor.Deposit(spillAt, spill * scale * scale);
        if (cleared <= 0 || puffDelay > 0) return;
        float sprayHeight = rideHeight + Math.Min(31 * scale, Math.Max(depth - rideHeight, 16 * scale * BucketFill));
        snow.Puff(area.Left + to, area.Bottom - sprayHeight, scale,
            2 + (int)Math.Min(4, cleared / 9), facing);
        puffDelay = .07f;
    }

    private float BucketFill { get { return (float)Math.Sqrt(bucketSnow / BucketCapacity); } }

    private void FollowTerrain(float dt, bool hasSnow, bool falling)
    {
        float at = x - Layer.WorkArea.Left;
        float rear = hasSnow ? Layer.Floor.SurfaceDepth(at + facing * RearWheel * scale) : 0;
        float front = hasSnow ? Layer.Floor.SurfaceDepth(at + facing * FrontWheel * scale) : 0;
        // 普通雪深保持贴地，厚雪在 36 到 54 个逻辑像素之间平滑过渡。
        float lift = SnowBank.Clamp((Math.Max(rear, front) / Layer.Scale - 36) / 18, 0, 1);
        lift = lift * lift * (3 - 2 * lift);
        float height = .5f * (rear + front) * lift;
        float angle = (float)Math.Atan2(facing * (rear - front), (FrontWheel - RearWheel) * scale) * 57.3f;
        angle = SnowBank.Clamp(angle, -15, 15) * lift;

        if (falling)
        {
            rideHeight = height;
            slope = angle;
            return;
        }
        float follow = Math.Min(1, 10 * dt);
        float travel = 145 * scale * dt;
        rideHeight += SnowBank.Clamp((height - rideHeight) * follow, -travel, travel);
        if (height == 0 && rideHeight < .25f * scale) rideHeight = 0;
        slope += (angle - slope) * follow;
        if (angle == 0 && Math.Abs(slope) < .1f) slope = 0;
    }

    internal bool Hit(Point point)
    {
        float contact = Layer.WorkArea.Bottom - rideHeight;
        float tilt = Math.Abs(slope) * scale * .65f;
        return age >= FallTime && Math.Abs(point.X - x) <= Half * scale
            && point.Y <= contact + tilt && point.Y >= contact - Width * body.Height / body.Width * scale - tilt;
    }

    private void UnloadBucket()
    {
        if (bucketSnow <= 0) return;
        float blade = x - Layer.WorkArea.Left + facing * Half * scale;
        Layer.Floor.Deposit(blade + facing * 5 * scale, bucketSnow * scale * scale * .6f);
        Layer.Floor.Deposit(blade + facing * 18 * scale, bucketSnow * scale * scale * .4f);
        bucketSnow = 0;
    }

    internal void Draw(Graphics g)
    {
        var state = g.Save();
        g.SetClip(Layer.WorkArea, CombineMode.Intersect);
        g.InterpolationMode = InterpolationMode.HighQualityBilinear;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        float fall = Math.Min(1, age / FallTime);
        float floor = Layer.WorkArea.Bottom - rideHeight;
        float impact = Math.Max(0, age - FallTime);
        float y = Layer.WorkArea.Top + (floor - Layer.WorkArea.Top) * fall * fall;
        float spring = fall < 1 ? 0 : (float)(Math.Exp(-12 * impact) * Math.Cos(29 * impact));
        float bounce = fall == 1 ? Math.Max(0, -spring) * 19 * scale : 0;
        float height = Width * body.Height / body.Width;
        if (fall > .6f)
        {
            using (var shade = new SolidBrush(Color.FromArgb((int)(fall * 120), 59, 69, 83)))
                g.FillEllipse(shade, x - 45 * scale, floor - 5 * scale, 90 * scale, 8 * scale);
        }

        y -= bounce;
        g.TranslateTransform(x + facing * WheelCenter * scale, y);
        g.RotateTransform(slope);
        g.ScaleTransform(facing * scale * (1 + .05f * spring), scale * (1 - .23f * spring - .043f * bump));
        g.TranslateTransform(-WheelCenter, 0);
        if (fall < 1)
        {
            using (var streak = new Pen(Color.FromArgb(210, 217, 234, 247), 2f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            {
                g.DrawLine(streak, -48, -height + 14, -48, -height - 18 - 35 * fall);
                g.DrawLine(streak, 40, -height + 33, 40, -height - 26 * fall);
                g.DrawLine(streak, -19, -height - 5, -19, -height - 29 - 33 * fall);
            }
        }
        g.DrawImage(body, new RectangleF(-Half, -height, Width, height));
        DrawWheel(g, RearWheel, -15.7f);
        DrawWheel(g, FrontWheel, -15.7f);
        if (fall == 1 && impact < .28f)
        {
            using (var ray = new Pen(Color.FromArgb(245, 174, 63), 1.5f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            {
                g.DrawLine(ray, 1, -height - 3, 0, -height - 7);
                g.DrawLine(ray, 13, -height - 2, 16, -height - 5);
            }
        }
        if (bucketSnow > 2)
        {
            g.TranslateTransform(52, -1);
            DrawBucketSnow(g, BucketFill);
        }
        g.Restore(state);
    }

    private static void DrawBucketSnow(Graphics g, float fill)
    {
        float w = 10 + 36 * fill, h = 3 + 22 * fill;
        using (var drift = new GraphicsPath())
        using (var paint = new LinearGradientBrush(new RectangleF(-w, -h, 2 * w, h),
            Color.FromArgb(252, 255, 255), Color.FromArgb(188, 209, 231), LinearGradientMode.Vertical))
        {
            drift.AddBezier(-.62f * w, 0, -.54f * w, -.14f * h, -.52f * w, -.66f * h, -.25f * w, -.62f * h);
            drift.AddBezier(-.25f * w, -.62f * h, -.07f * w, -1.16f * h, .23f * w, -.93f * h, .31f * w, -.59f * h);
            drift.AddBezier(.31f * w, -.59f * h, .58f * w, -.72f * h, .69f * w, -.18f * h, .92f * w, 0);
            drift.CloseFigure();
            g.FillPath(paint, drift);
            using (var shine = new Pen(Color.FromArgb(239, 249, 255), 1.7f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
                g.DrawBezier(shine, -.36f * w, -.4f * h, -.23f * w, -.42f * h, -.19f * w, -.67f * h, -.02f * w, -.68f * h);
        }
    }

    private void DrawWheel(Graphics g, float cx, float cy)
    {
        var state = g.Save();
        g.TranslateTransform(cx, cy);
        g.RotateTransform(wheelAngle);
        g.DrawImage(wheel, new RectangleF(-5.45f, -5.45f, 10.9f, 10.9f));
        g.Restore(state);
    }

    private static Bitmap Load(string name)
    {
        using (var stream = typeof(Snowplow).Assembly.GetManifestResourceStream(name))
        using (var png = new Bitmap(stream))
            return new Bitmap(png);
    }

    public void Dispose()
    {
        Stop();
        if (body != null) body.Dispose();
        if (wheel != null) wheel.Dispose();
    }
}

/// <summary>显示铲雪车按键，在其他应用取得焦点后提示如何继续。</summary>
internal sealed class SnowplowControls : Form
{
    private readonly Font hintFont;
    private bool drivingKeys;

    internal SnowplowControls(ScreenLayer layer)
    {
        Text = "铲雪车";
        FormBorderStyle = FormBorderStyle.None;
        StartPosition = FormStartPosition.Manual;
        ShowInTaskbar = false;
        AutoScaleMode = AutoScaleMode.None;
        BackColor = SystemInformation.HighContrast ? SystemColors.Window : Color.FromArgb(38, 55, 61);
        ForeColor = SystemInformation.HighContrast ? SystemColors.WindowText : Color.WhiteSmoke;
        hintFont = new Font("Microsoft YaHei UI", 13 * layer.Scale, FontStyle.Regular, GraphicsUnit.Pixel);
        var area = layer.WorkArea;
        int width = Math.Min(area.Width, (int)Math.Ceiling(248 * layer.Scale));
        int height = (int)Math.Ceiling(30 * layer.Scale);
        int bottom = area.Bottom - (int)(110 * layer.Scale);
        Bounds = new Rectangle(area.Left + (area.Width - width) / 2, Math.Max(area.Top, bottom - height), width, height);
    }

    internal void ShowDrivingKeys(bool available)
    {
        if (drivingKeys == available) return;
        drivingKeys = available;
        Invalidate();
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        base.OnPaint(e);
        string hint = drivingKeys ? "← →  /  A D  驾驶     Esc  收车" : "点击继续驾驶";
        TextRenderer.DrawText(e.Graphics, hint, hintFont, ClientRectangle, ForeColor,
            TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
    }

    protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
    {
        if (keyData == Keys.Left || keyData == Keys.Right || keyData == Keys.A || keyData == Keys.D) return true;
        if (keyData != Keys.Escape) return base.ProcessCmdKey(ref msg, keyData);
        Close();
        return true;
    }

    protected override bool ShowWithoutActivation { get { return true; } }

    protected override void Dispose(bool disposing)
    {
        if (disposing) hintFont.Dispose();
        base.Dispose(disposing);
    }
}
