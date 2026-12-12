using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;
using System.Windows.Forms;

internal sealed class TrayMenuStyle : ToolStripRenderer
{
    private static readonly Color Paper = Color.FromArgb(252, 250, 246);
    private static readonly Color Blush = Color.FromArgb(242, 230, 227);
    private static readonly Color Berry = Color.FromArgb(156, 85, 91);
    private static readonly Color Ink = Color.FromArgb(50, 47, 45);
    private static readonly Color Quiet = Color.FromArgb(102, 96, 90);
    private static readonly Color Muted = Color.FromArgb(152, 146, 141);
    private static readonly Color Rule = Color.FromArgb(221, 215, 207);
    private readonly List<ToolStripDropDownMenu> levels = new List<ToolStripDropDownMenu>();
    private Font font;
    private int dpi;

    internal static void Apply(ContextMenuStrip menu)
    {
        if (SystemInformation.HighContrast) return;
        var style = new TrayMenuStyle();
        style.Attach(menu);
        style.ResizeFor(DpiAt(Cursor.Position));
        menu.Opening += delegate { style.ResizeFor(DpiAt(Cursor.Position)); };
        menu.Opened += delegate { style.ResizeFor((int)Native.GetDpiForWindow(menu.Handle)); };
        menu.Disposed += delegate { if (style.font != null) style.font.Dispose(); };
    }

    private void Attach(ToolStripDropDownMenu menu)
    {
        levels.Add(menu);
        menu.Renderer = this;
        menu.BackColor = Paper;
        menu.ForeColor = Ink;
        menu.ShowImageMargin = true;
        menu.ShowCheckMargin = false;
        menu.SizeChanged += delegate { RoundCorners(menu); };
        foreach (ToolStripItem item in menu.Items)
        {
            var entry = item as ToolStripMenuItem;
            if (entry != null && entry.HasDropDownItems)
            {
                Attach((ToolStripDropDownMenu)entry.DropDown);
                entry.DropDownOpened += delegate { entry.Invalidate(); };
                entry.DropDownClosed += delegate { entry.Invalidate(); };
            }
        }
    }

    private int Px(float dip) { return (int)Math.Round(dip * dpi / 96f); }

    private void ResizeFor(int value)
    {
        if (value <= 0 || dpi == value) return;
        dpi = value;
        Font old = font;
        font = new Font("Microsoft YaHei UI", 14f * dpi / 96f, FontStyle.Regular, GraphicsUnit.Pixel);
        foreach (var menu in levels)
        {
            menu.SuspendLayout();
            menu.Font = font;
            menu.Padding = new Padding(Px(2), Px(5), Px(2), Px(5));
            menu.ImageScalingSize = new Size(Px(18), Px(18));
            bool root = menu is ContextMenuStrip;
            int textX = Px(root ? 40 : 32), width = Px(root ? 210 : 130);
            foreach (ToolStripItem item in menu.Items)
            {
                var entry = item as ToolStripMenuItem;
                if (entry == null) continue;
                int required = textX + TextWidth(entry.Text) + Px(entry.HasDropDownItems ? 31 : 16);
                if (!string.IsNullOrEmpty(entry.ShortcutKeyDisplayString))
                    required += Px(16) + TextWidth(entry.ShortcutKeyDisplayString);
                width = Math.Max(width, required);
            }
            var widthLimit = new Size(width + menu.Padding.Horizontal, 0);
            menu.MinimumSize = widthLimit;
            menu.MaximumSize = widthLimit;
            foreach (ToolStripItem item in menu.Items)
            {
                item.AutoSize = false;
                item.Size = new Size(width, Px(item is ToolStripSeparator ? 7 : 30));
            }
            menu.ResumeLayout(true);
            RoundCorners(menu);
        }
        if (old != null) old.Dispose();
    }

    private int TextWidth(string text)
    {
        return TextRenderer.MeasureText(text, font, Size.Empty, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding).Width;
    }

    private static GraphicsPath Rounded(RectangleF box, float radius)
    {
        float d = Math.Min(radius * 2, Math.Min(box.Width, box.Height));
        var path = new GraphicsPath();
        path.AddArc(box.Left, box.Top, d, d, 180, 90);
        path.AddArc(box.Right - d, box.Top, d, d, 270, 90);
        path.AddArc(box.Right - d, box.Bottom - d, d, d, 0, 90);
        path.AddArc(box.Left, box.Bottom - d, d, d, 90, 90);
        path.CloseFigure();
        return path;
    }

    private void RoundCorners(ToolStripDropDownMenu menu)
    {
        if (dpi == 0 || menu.Width < Px(16) || menu.Height < Px(16)) return;
        using (var outline = Rounded(menu.ClientRectangle, Px(7)))
        {
            Region old = menu.Region;
            menu.Region = new Region(outline);
            if (old != null) old.Dispose();
        }
    }

    protected override void OnRenderToolStripBackground(ToolStripRenderEventArgs e) { e.Graphics.Clear(Paper); }
    protected override void OnRenderImageMargin(ToolStripRenderEventArgs e) { }

    protected override void OnRenderToolStripBorder(ToolStripRenderEventArgs e)
    {
        var rect = new RectangleF(.5f, .5f, e.ToolStrip.Width - 1, e.ToolStrip.Height - 1);
        using (var outline = Rounded(rect, Px(7)))
        using (var pen = new Pen(Rule))
        {
            e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
            e.Graphics.DrawPath(pen, outline);
        }
    }

    protected override void OnRenderMenuItemBackground(ToolStripItemRenderEventArgs e)
    {
        var item = (ToolStripMenuItem)e.Item;
        if (!item.Enabled || !(item.Selected || item.Pressed)) return;
        var box = new RectangleF(Px(3), Px(1), item.Width - Px(6), item.Height - Px(2));
        e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var shape = Rounded(box, Px(4)))
        using (var fill = new SolidBrush(Blush)) e.Graphics.FillPath(fill, shape);
        using (var line = new Pen(Berry, Math.Max(1, Px(2))) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            e.Graphics.DrawLine(line, Px(6), box.Top + box.Height * .30f, Px(6), box.Bottom - box.Height * .30f);
    }

    protected override void OnRenderItemText(ToolStripItemTextRenderEventArgs e)
    {
        var entry = (ToolStripMenuItem)e.Item;
        if (e.Text != entry.Text) return;
        bool selected = entry.Selected || entry.Pressed;
        int left = Px(entry.Owner is ContextMenuStrip ? 40 : 32);
        int right = entry.Width - Px(entry.HasDropDownItems ? 31 : 14);
        var flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPadding
            | (e.TextFormat & TextFormatFlags.HidePrefix);
        var label = Rectangle.FromLTRB(left, 0, right, entry.Height);
        string value = entry.ShortcutKeyDisplayString;
        if (entry.ShowShortcutKeys && !string.IsNullOrEmpty(value))
        {
            TextRenderer.DrawText(e.Graphics, value, font, label, entry.Enabled ? Quiet : Muted, flags | TextFormatFlags.Right);
            label.Width -= TextWidth(value) + Px(8);
        }
        Color ink = !entry.Enabled ? Muted : selected ? Color.FromArgb(108, 57, 62) : Ink;
        TextRenderer.DrawText(e.Graphics, entry.Text, font, label, ink, flags | TextFormatFlags.EndEllipsis);
    }

    protected override void OnRenderItemImage(ToolStripItemImageRenderEventArgs e)
    {
        if (e.Image == null) return;
        int side = Px(18), x = Px(13);
        var target = new Rectangle(x, (e.Item.Height - side) / 2, side, side);
        var state = e.Graphics.Save();
        e.Graphics.InterpolationMode = InterpolationMode.HighQualityBicubic;
        e.Graphics.PixelOffsetMode = PixelOffsetMode.HighQuality;
        if (e.Item.Enabled) e.Graphics.DrawImage(e.Image, target, 0, 0, e.Image.Width, e.Image.Height, GraphicsUnit.Pixel);
        else
        {
            using (Image faded = CreateDisabledImage(e.Image))
                e.Graphics.DrawImage(faded, target, 0, 0, faded.Width, faded.Height, GraphicsUnit.Pixel);
        }
        e.Graphics.Restore(state);
    }

    protected override void OnRenderItemCheck(ToolStripItemImageRenderEventArgs e)
    {
        float cx = Px(17), cy = e.Item.Height * .5f, s = dpi / 96f;
        e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var pen = new Pen(e.Item.Enabled ? Berry : Muted, 1.55f * s) { StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round })
            e.Graphics.DrawLines(pen, new[] { new PointF(cx - 5 * s, cy), new PointF(cx - 1.5f * s, cy + 3.3f * s), new PointF(cx + 5.2f * s, cy - 4 * s) });
    }

    protected override void OnRenderArrow(ToolStripArrowRenderEventArgs e)
    {
        var item = e.Item as ToolStripMenuItem;
        if (item == null) { base.OnRenderArrow(e); return; }
        bool left = e.Direction == ArrowDirection.Left;
        if (item.DropDown.Visible)
            left = item.DropDown.Left < item.Owner.PointToScreen(item.Bounds.Location).X;
        float x = item.Width - Px(16), y = item.Height * .5f;
        float w = (left ? -1 : 1) * Px(2.3f), h = Px(4.5f);
        e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var pen = new Pen(!item.Enabled ? Muted : item.Selected || item.Pressed ? Berry : Quiet, 1.25f * dpi / 96f) { LineJoin = LineJoin.Round })
            e.Graphics.DrawLines(pen, new[] { new PointF(x - w, y - h), new PointF(x + w, y), new PointF(x - w, y + h) });
    }

    protected override void OnRenderSeparator(ToolStripSeparatorRenderEventArgs e)
    {
        int y = e.Item.Height / 2;
        using (var pen = new Pen(Rule)) e.Graphics.DrawLine(pen, Px(10), y, e.Item.Width - Px(10), y);
    }

    private static int DpiAt(Point point)
    {
        uint x, y;
        return GetDpiForMonitor(MonitorFromPoint(point, 2), 0, out x, out y) == 0 && x != 0 ? (int)x : 96;
    }

    [DllImport("user32.dll")] private static extern IntPtr MonitorFromPoint(Point point, uint flags);
    [DllImport("shcore.dll")] private static extern int GetDpiForMonitor(IntPtr monitor, int type, out uint x, out uint y);
}
