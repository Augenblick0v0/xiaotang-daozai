using System;
using System.Collections.Concurrent;
using System.Diagnostics;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

internal sealed class DesktopMouse : NativeWindow, IDisposable
{
    internal enum Action { Place, Roll, Tree }

    internal sealed class Target
    {
        internal readonly Action Action;
        internal readonly Point Point;
        internal readonly IntPtr Surface, Foreground;
        internal readonly int Generation;
        internal readonly long Expires = Stopwatch.GetTimestamp() + Stopwatch.Frequency / 8;

        internal Target(Action action, Point point, IntPtr surface, int generation)
        {
            Action = action;
            Point = point;
            Surface = surface;
            Foreground = Native.GetForegroundWindow();
            Generation = generation;
        }
    }

    internal struct Button
    {
        internal readonly int Message;
        internal readonly Point Point;
        internal readonly Target Target;

        internal Button(int message, Point point, Target target)
        {
            Message = message;
            Point = point;
            Target = target;
        }
    }

    private const int ListenMessage = 0x8002, QuitMessage = 0x8003;
    private readonly ConcurrentQueue<Button> buttons = new ConcurrentQueue<Button>();
    private readonly MouseProc callback;
    private readonly Thread thread;
    private readonly Size dragArea = SystemInformation.DragSize;
    private volatile Target target;
    private volatile bool listening, observeButtons;
    private Target pressed;
    private IntPtr hook;
    private long position;

    internal DesktopMouse()
    {
        callback = OnMouse;
        var ready = new TaskCompletionSource<bool>();
        thread = new Thread(() =>
        {
            try { CreateHandle(new CreateParams { Parent = new IntPtr(-3) }); }
            catch (Exception error)
            {
                ready.SetException(error);
                return;
            }
            ready.SetResult(true);
            Application.Run();
            DestroyHandle();
        }) { IsBackground = true };
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        ready.Task.GetAwaiter().GetResult();
    }

    internal void Listen(Target next, bool observe)
    {
        target = next;
        observeButtons = observe;
        bool want = observe || next != null;
        if (listening == want) return;
        listening = want;
        Native.PostMessage(Handle, ListenMessage, IntPtr.Zero, IntPtr.Zero);
    }

    internal bool Read(out Button button) { return buttons.TryDequeue(out button); }

    internal Point Position
    {
        get
        {
            long point = Interlocked.Read(ref position);
            return new Point((int)(point >> 32), unchecked((int)point));
        }
    }

    private void Move(Point point)
    {
        Interlocked.Exchange(ref position, ((long)point.X << 32) | (uint)point.Y);
    }

    private IntPtr OnMouse(int code, IntPtr message, IntPtr data)
    {
        if (code >= 0)
        {
            bool captured = HandleMouse(message.ToInt32(), data);
            if (!listening && pressed == null) Unhook();
            if (captured) return new IntPtr(1);
        }
        return CallNextHookEx(IntPtr.Zero, code, message, data);
    }

    private bool HandleMouse(int message, IntPtr data)
    {
        Target active = pressed;
        if (active == null && (!listening || message == 0x200)) return false;
        Point point = new Point(Marshal.ReadInt32(data), Marshal.ReadInt32(data, 4));
        if (message == 0x200)
        {
            if (active.Action != Action.Tree) Move(point);
            else if (Math.Abs(point.X - active.Point.X) * 2 >= dragArea.Width ||
                Math.Abs(point.Y - active.Point.Y) * 2 >= dragArea.Height)
            {
                pressed = null;
                buttons.Enqueue(new Button(message, point, active));
            }
            return false;
        }
        if (message == 0x202 && active != null)
        {
            pressed = null;
            buttons.Enqueue(new Button(message, point, active));
            return active.Action != Action.Tree;
        }
        if (message == 0x201)
        {
            if (active != null)
            {
                // 失焦后如果系统吞掉了松开消息，下一次按下不能继承上次捕获。
                pressed = null;
                buttons.Enqueue(new Button(0x200, point, active));
            }
            Target candidate = target;
            // 只接管上一帧已确认的位置。普通点击直接交还鼠标消息链。
            if (candidate != null && point == candidate.Point && Stopwatch.GetTimestamp() <= candidate.Expires
                && Native.GetForegroundWindow() == candidate.Foreground && WindowFromPoint(point) == candidate.Surface
                && !DesktopPlay.ModifiersDown() && !DesktopPlay.OtherButtonsDown())
            {
                pressed = candidate;
                target = null;
                Move(point);
                buttons.Enqueue(new Button(message, point, candidate));
                return candidate.Action != Action.Tree;
            }
        }
        if (observeButtons && (message == 0x201 || message == 0x204 || message == 0x207 || message == 0x20b))
            buttons.Enqueue(new Button(message, point, null));
        else if (active != null && active.Action == Action.Tree && message != 0x202)
        {
            pressed = null;
            buttons.Enqueue(new Button(0x200, point, active));
        }
        return false;
    }

    protected override void WndProc(ref Message message)
    {
        if (message.Msg == ListenMessage)
        {
            if (listening && hook == IntPtr.Zero)
                hook = SetWindowsHookEx(14, callback, GetModuleHandle(null), 0);
            else if (!listening && pressed == null) Unhook();
        }
        else if (message.Msg == QuitMessage)
        {
            Unhook();
            Application.ExitThread();
        }
        else base.WndProc(ref message);
    }

    private void Unhook()
    {
        if (hook == IntPtr.Zero) return;
        UnhookWindowsHookEx(hook);
        hook = IntPtr.Zero;
    }

    public void Dispose()
    {
        Native.PostMessage(Handle, QuitMessage, IntPtr.Zero, IntPtr.Zero);
        thread.Join();
    }

    private delegate IntPtr MouseProc(int code, IntPtr message, IntPtr data);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr SetWindowsHookEx(int id, MouseProc callback, IntPtr module, uint thread);
    [DllImport("user32.dll")]
    private static extern bool UnhookWindowsHookEx(IntPtr hook);
    [DllImport("user32.dll")]
    private static extern IntPtr CallNextHookEx(IntPtr hook, int code, IntPtr message, IntPtr data);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr GetModuleHandle(string name);
    [DllImport("user32.dll")]
    private static extern IntPtr WindowFromPoint(Point point);
}
