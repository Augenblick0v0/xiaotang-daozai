using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Windows.Forms;

internal struct DesktopAttachment
{
    internal IntPtr Parent, IconWindow, WallpaperWindow;

    internal static DesktopAttachment Find()
    {
        IntPtr desktop = Native.FindWindow("Progman", null);
        if (desktop == IntPtr.Zero) return default(DesktopAttachment);
        IntPtr icons = Native.FindWindowEx(desktop, IntPtr.Zero, "SHELLDLL_DefView", null);
        bool raised = (Native.GetWindowLongPtr(desktop, -20).ToInt64() & 0x200000) != 0;
        if (raised && icons != IntPtr.Zero)
        {
            IntPtr worker = Native.FindWindowEx(desktop, IntPtr.Zero, "WorkerW", null);
            if (worker == IntPtr.Zero)
            {
                // 壁纸窗口就绪前使用备用画层，避免晚创建的壁纸盖住飘雪。
                Native.PostMessage(desktop, 0x052c, new IntPtr(13), new IntPtr(1));
                return default(DesktopAttachment);
            }
            if (Native.FindWindowEx(desktop, icons, "WorkerW", null) != worker) return default(DesktopAttachment);
            return new DesktopAttachment { Parent = desktop, IconWindow = icons, WallpaperWindow = worker };
        }

        IntPtr wallpaper = IntPtr.Zero;
        Native.EnumWindows((hwnd, unused) =>
        {
            if (Native.FindWindowEx(hwnd, IntPtr.Zero, "SHELLDLL_DefView", null) == IntPtr.Zero) return true;
            for (IntPtr worker = Native.FindWindowEx(IntPtr.Zero, hwnd, "WorkerW", null);
                worker != IntPtr.Zero; worker = Native.FindWindowEx(IntPtr.Zero, worker, "WorkerW", null))
            {
                if (!Native.IsWindowVisible(worker)) continue;
                wallpaper = worker;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return new DesktopAttachment { Parent = wallpaper };
    }
}

internal sealed class LayerPixels : IDisposable
{
    internal readonly IntPtr Dc, Pixels;
    internal readonly Graphics Canvas;
    private readonly IntPtr dib, previous;
    private readonly Bitmap bitmap;
    private readonly long bytes;

    internal LayerPixels(Rectangle bounds)
    {
        bytes = (long)bounds.Width * bounds.Height * 4;
        try
        {
            Dc = Native.CreateCompatibleDC(IntPtr.Zero);
            if (Dc == IntPtr.Zero) throw new Win32Exception();
            var info = new Native.BitmapInfo
            {
                Size = 40, Width = bounds.Width, Height = -bounds.Height, Planes = 1, BitCount = 32
            };
            dib = Native.CreateDIBSection(Dc, ref info, 0, out Pixels, IntPtr.Zero, 0);
            if (dib == IntPtr.Zero) throw new Win32Exception();
            previous = Native.SelectObject(Dc, dib);
            if (previous == IntPtr.Zero || previous == new IntPtr(-1)) throw new Win32Exception();
            bitmap = new Bitmap(bounds.Width, bounds.Height, bounds.Width * 4, PixelFormat.Format32bppPArgb, Pixels);
            Canvas = Graphics.FromImage(bitmap);
            Canvas.SmoothingMode = SmoothingMode.AntiAlias;
            Canvas.TranslateTransform(-bounds.Left, -bounds.Top);
        }
        catch
        {
            Dispose();
            throw;
        }
    }

    internal unsafe void CopyFrom(LayerPixels source)
    {
        Buffer.MemoryCopy(source.Pixels.ToPointer(), Pixels.ToPointer(), bytes, bytes);
    }

    internal bool Present(IntPtr window, Rectangle bounds)
    {
        Canvas.Flush(FlushIntention.Sync);
        // 显式提交覆盖层的位置和大小，避免系统接受绘制却不显示窗沿积雪。
        var at = new Native.Point(bounds.X, bounds.Y);
        var size = new Native.Point(bounds.Width, bounds.Height);
        var origin = new Native.Point(0, 0);
        var alpha = new Native.Blend { Opacity = 255, Format = 1 };
        return Native.UpdateLayeredWindow(window, IntPtr.Zero, ref at, ref size, Dc, ref origin, 0, ref alpha, 2);
    }

    public void Dispose()
    {
        if (Canvas != null) Canvas.Dispose();
        if (bitmap != null) bitmap.Dispose();
        if (previous != IntPtr.Zero && previous != new IntPtr(-1)) Native.SelectObject(Dc, previous);
        if (dib != IntPtr.Zero) Native.DeleteObject(dib);
        if (Dc != IntPtr.Zero) Native.DeleteDC(Dc);
    }
}

internal sealed class DesktopSnowLayer : NativeWindow, IDisposable
{
    private const int ColorKey = 0x00ff00ff;
    private readonly DesktopAttachment desktop;
    private readonly Rectangle bounds;
    private readonly LayerPixels surface, scenery;
    private long nextScenery;
    private bool visible;

    internal DesktopSnowLayer(DesktopAttachment desktop, Rectangle bounds)
    {
        this.desktop = desktop;
        this.bounds = bounds;
        var position = new Native.Point(bounds.Left, bounds.Top);
        if (!Native.ScreenToClient(desktop.Parent, ref position)) throw new Win32Exception();

        CreateHandle(new CreateParams
        {
            Parent = desktop.Parent, Caption = "圣诞桌面飘雪层",
            X = position.X, Y = position.Y, Width = bounds.Width, Height = bounds.Height,
            Style = 0x40000000, ExStyle = 0x080800a0
        });
        try
        {
            // Explorer 的壁纸窗口可能接收逐像素透明提交却不显示，桌面子窗口使用色键。
            if (!Native.SetLayeredWindowAttributes(Handle, ColorKey, 255, 3)) throw new Win32Exception();
            surface = new LayerPixels(bounds);
            scenery = new LayerPixels(bounds);
        }
        catch
        {
            Dispose();
            throw;
        }
    }

    internal bool Matches(DesktopAttachment other)
    {
        if (Handle == IntPtr.Zero || !Native.IsWindow(Handle) || desktop.Parent != other.Parent
            || desktop.IconWindow != other.IconWindow || desktop.WallpaperWindow != other.WallpaperWindow) return false;
        return !visible || other.WallpaperWindow == IntPtr.Zero
            || Native.FindWindowEx(other.Parent, Handle, "WorkerW", null) == other.WallpaperWindow;
    }

    internal bool TryDraw(Snowfall snow, ScreenLayer layer, bool interacting)
    {
        if (Handle == IntPtr.Zero || !Native.IsWindowVisible(visible ? Handle : desktop.Parent)) return false;
        long now = Stopwatch.GetTimestamp();
        if (interacting || !visible) DrawScenery(snow, layer, now);
        surface.CopyFrom(scenery);
        snow.DrawSnowflakes(surface.Canvas, layer, surface);
        snow.DrawDesktopFragments(surface.Canvas, layer, surface);
        // 从桌面底图重新绘制飘雪和雪块，只提交一次完整画面。
        surface.Canvas.Flush(FlushIntention.Sync);
        ApplyColorKey();
        if (!visible)
            visible = Native.SetWindowPos(Handle, desktop.IconWindow, 0, 0, 0, 0, 0x253) && Native.IsWindowVisible(Handle);
        if (visible)
        {
            Native.InvalidateRect(Handle, IntPtr.Zero, false);
            Native.UpdateWindow(Handle);
            Native.GdiFlush();
        }
        // 慢速变化的灯串和地面积雪在提交后准备，飘雪不用等这一轮绘制。
        if (visible && now >= nextScenery) DrawScenery(snow, layer, now);
        return visible;
    }

    private void DrawScenery(Snowfall snow, ScreenLayer layer, long now)
    {
        scenery.Canvas.Clear(Color.Transparent);
        snow.DrawDesktopScenery(scenery.Canvas, layer);
        scenery.Canvas.Flush(FlushIntention.Sync);
        nextScenery = now + Stopwatch.Frequency / 30;
    }

    private unsafe void ApplyColorKey()
    {
        const ulong emptyPair = ((ulong)ColorKey << 32) | ColorKey;
        const ulong solid = 0xfc000000fc000000UL, rgb = 0x00ffffff00ffffffUL;
        int* pixels = (int*)surface.Pixels.ToPointer();
        int size = bounds.Width * bounds.Height, i = 0;
        for (; i + 3 < size; i += 4)
        {
            ulong* pair = (ulong*)(pixels + i);
            if ((pair[0] | pair[1]) == 0)
            {
                pair[0] = emptyPair;
                pair[1] = emptyPair;
                continue;
            }
            // 四个像素的 Alpha 都至少为 252 时，原算法的提亮量为零。
            if ((pair[0] & pair[1] & solid) == solid)
            {
                pair[0] &= rgb;
                pair[1] &= rgb;
                continue;
            }
            pixels[i] = ToColorKey(pixels[i]);
            pixels[i + 1] = ToColorKey(pixels[i + 1]);
            pixels[i + 2] = ToColorKey(pixels[i + 2]);
            pixels[i + 3] = ToColorKey(pixels[i + 3]);
        }
        for (; i < size; i++) pixels[i] = ToColorKey(pixels[i]);
    }

    private static int ToColorKey(int color)
    {
        int alpha = (int)((uint)color >> 24);
        if (alpha < 48) return ColorKey;
        if (alpha == 255) return color;
        return (color & 0xffffff) + ((255 - alpha) * 72 / 255) * 0x010101;
    }

    internal void Hide()
    {
        if (!visible) return;
        Native.ShowWindow(Handle, 0);
        visible = false;
    }

    protected override void WndProc(ref Message message)
    {
        if (message.Msg == 0xf && surface != null)
        {
            Native.Rect area;
            if (Native.GetUpdateRect(Handle, out area, false))
            {
                IntPtr target = Native.GetDC(Handle);
                if (target != IntPtr.Zero)
                {
                    Native.BitBlt(target, area.Left, area.Top, area.Right - area.Left, area.Bottom - area.Top,
                        surface.Dc, area.Left, area.Top, 0x00cc0020);
                    Native.ReleaseDC(Handle, target);
                }
            }
            Native.ValidateRect(Handle, IntPtr.Zero);
            message.Result = IntPtr.Zero;
            return;
        }
        if (message.Msg == 0x84) { message.Result = new IntPtr(-1); return; }
        if (message.Msg == 0x21) { message.Result = new IntPtr(3); return; }
        if (message.Msg == 0x14) { message.Result = new IntPtr(1); return; }
        base.WndProc(ref message);
    }

    public void Dispose()
    {
        DestroyHandle();
        if (surface != null) surface.Dispose();
        if (scenery != null) scenery.Dispose();
    }
}
