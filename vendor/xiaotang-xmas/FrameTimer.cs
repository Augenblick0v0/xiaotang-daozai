using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32.SafeHandles;

internal struct FrameCadence
{
    private double period, next;

    internal long Deadline(long now, double refreshRate)
    {
        double interval = Stopwatch.Frequency / refreshRate;
        if (period != interval)
        {
            period = interval;
            next = now;
        }
        return (long)Math.Ceiling(next);
    }

    internal void Advance(long renderedAt)
    {
        // 错过的刷新直接跳过，下一帧仍沿显示器原来的节奏走。
        if (renderedAt >= next) next += (Math.Floor((renderedAt - next) / period) + 1) * period;
    }
}

internal sealed class FrameTimer : NativeWindow, IDisposable
{
    private const int FrameMessage = 0x8001;
    private readonly System.Windows.Forms.Timer fallback = new System.Windows.Forms.Timer();
    private readonly EventWaitHandle deadline;
    private readonly ManualResetEvent shutdown;
    private readonly Thread clock;
    private readonly object timingLock = new object();
    private int generation;
    private long dueAt;

    internal bool Enabled { get; private set; }
    internal event EventHandler Tick;

    internal FrameTimer()
    {
        fallback.Tick += (sender, args) =>
        {
            fallback.Stop();
            if (Enabled) OnTick();
        };
        IntPtr handle = CreateWaitableTimerEx(IntPtr.Zero, null, 2, 0x100002);
        if (handle == IntPtr.Zero) handle = CreateWaitableTimerEx(IntPtr.Zero, null, 0, 0x100002);
        if (handle == IntPtr.Zero) return;
        deadline = new EventWaitHandle(false, EventResetMode.AutoReset);
        deadline.SafeWaitHandle = new SafeWaitHandle(handle, true);
        CreateHandle(new CreateParams { Parent = new IntPtr(-3) });
        shutdown = new ManualResetEvent(false);
        clock = new Thread(WaitForFrames) { IsBackground = true };
        clock.Start();
    }

    internal void Start()
    {
        if (Enabled) return;
        Enabled = true;
        Schedule(Stopwatch.GetTimestamp());
    }

    internal void Schedule(long timestamp)
    {
        if (!Enabled) return;
        lock (timingLock)
        {
            dueAt = timestamp;
            if (deadline != null && Arm(timestamp - Stopwatch.GetTimestamp())) return;
            dueAt = 0;
        }
        double delay = (timestamp - Stopwatch.GetTimestamp()) * 1000d / Stopwatch.Frequency;
        fallback.Interval = Math.Max(1, (int)Math.Ceiling(delay));
        fallback.Start();
    }

    internal void Stop()
    {
        Enabled = false;
        fallback.Stop();
        lock (timingLock)
        {
            dueAt = 0;
            generation++;
            if (deadline != null) CancelWaitableTimer(deadline.SafeWaitHandle);
        }
    }

    private bool Arm(long ticks)
    {
        long due = -Math.Max(1, (long)Math.Ceiling(ticks * (10000000d / Stopwatch.Frequency)));
        return SetWaitableTimer(deadline.SafeWaitHandle, ref due, 0, IntPtr.Zero, IntPtr.Zero, false);
    }

    private void WaitForFrames()
    {
        var handles = new WaitHandle[] { shutdown, deadline };
        int retryAfter = Timeout.Infinite;
        while (WaitHandle.WaitAny(handles, retryAfter) != 0)
            lock (timingLock)
            {
                retryAfter = Timeout.Infinite;
                if (dueAt == 0) continue;
                long remaining = dueAt - Stopwatch.GetTimestamp();
                if (remaining > 0 && Arm(remaining)) continue;
                if (Native.PostMessage(Handle, FrameMessage, new IntPtr(generation), IntPtr.Zero)) dueAt = 0;
                // 消息队列暂时接不下时，保留这一帧并稍后重试。
                else retryAfter = 16;
            }
    }

    private void OnTick()
    {
        if (Tick != null) Tick(this, EventArgs.Empty);
    }

    protected override void WndProc(ref Message message)
    {
        if (message.Msg != FrameMessage) { base.WndProc(ref message); return; }
        if (Enabled && message.WParam.ToInt32() == generation) OnTick();
    }

    public void Dispose()
    {
        Stop();
        fallback.Dispose();
        if (clock != null)
        {
            shutdown.Set();
            clock.Join();
            shutdown.Dispose();
            deadline.Dispose();
        }
        if (Handle != IntPtr.Zero) DestroyHandle();
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr CreateWaitableTimerEx(IntPtr attributes, string name, uint flags, uint access);
    [DllImport("kernel32.dll")]
    private static extern bool SetWaitableTimer(SafeWaitHandle timer, ref long due, int period, IntPtr callback, IntPtr data, bool resume);
    [DllImport("kernel32.dll")]
    private static extern bool CancelWaitableTimer(SafeWaitHandle timer);
}
