using System;
using System.Diagnostics;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Tasks;
using Accessibility;

/// <summary>在露出的桌面装饰上识别轻点和拖动，保留 Explorer 的图标与框选操作。</summary>
internal sealed class DesktopPlay : IDisposable
{
    private readonly Func<Point, bool> beginDrag, canBegin;
    private readonly Action<Point> dragTo;
    private readonly Action<bool> endAction;
    private Func<Point, bool> hitTree, hitIdleBall, beginDirectRoll;
    private Action shakeTree;
    private readonly DesktopMouse mouse = new DesktopMouse();
    private readonly uint hostProcess;
    private static readonly uint OwnProcess = (uint)Process.GetCurrentProcess().Id;
    private IntPtr foreground;
    private int generation;
    private long armedAt;
    private bool allowTrayRestore, dragging, directRoll;
    private Point delivered;
    private Task<bool> hoverQuery;
    private Point hoverPoint;
    private IntPtr hoverSurface;
    private long hoverAt;
    private Point treeDown;
    private long treeDownAt, treeUpAt;
    private Task<bool> treeDownBackground, treeUpBackground;
    private readonly Size dragArea = System.Windows.Forms.SystemInformation.DragSize;

    internal bool Active { get; private set; }
    internal bool DirectTreeHovered { get; private set; }
    internal bool DirectBallHovered { get; private set; }

    internal DesktopPlay(Func<Point, bool> beginDrag, Action<Point> dragTo, Action<bool> endAction,
        Func<Point, bool> canBegin = null, uint hostProcess = 0)
    {
        this.beginDrag = beginDrag;
        this.dragTo = dragTo;
        this.endAction = endAction;
        this.canBegin = canBegin;
        this.hostProcess = hostProcess;
    }

    internal void SetDirectActions(Func<Point, bool> hitTree, Action shakeTree,
        Func<Point, bool> hitIdleBall, Func<Point, bool> beginDirectRoll)
    {
        this.hitTree = hitTree;
        this.shakeTree = shakeTree;
        this.hitIdleBall = hitIdleBall;
        this.beginDirectRoll = beginDirectRoll;
    }

    internal bool Arm()
    {
        if (Active) return false;
        ResetDirect();
        generation++;
        foreground = Native.GetForegroundWindow();
        allowTrayRestore = foreground == IntPtr.Zero || IsTrayOrOwnWindow(foreground);
        armedAt = Stopwatch.GetTimestamp();
        GetAsyncKeyState(0x1b);
        Active = true;
        PreviewHover();
        return true;
    }

    private void HandleButton(DesktopMouse.Button button, bool allowDirect)
    {
        var target = button.Target;
        if (target == null)
        {
            if (Active && (button.Message != 0x201 || !IsDesktopSurface(WindowFromPoint(button.Point))))
                Finish(false);
            return;
        }
        if (target.Generation != generation) return;
        Point point = button.Point;
        if (target.Action == DesktopMouse.Action.Tree)
        {
            if (Active || !allowDirect) return;
            if (button.Message == 0x201)
            {
                if (!hitTree(point)) return;
                treeDown = point;
                treeDownAt = Stopwatch.GetTimestamp();
                treeDownBackground = QueryBackground(target.Surface, point);
            }
            else if (button.Message == 0x202 && treeDownBackground != null && !LeftClickMoved(point))
            {
                IntPtr surface = WindowFromPoint(point);
                if (ModifiersDown() || !hitTree(point) || !IsDesktopSurface(surface)) ResetDirect();
                else
                {
                    treeUpAt = Stopwatch.GetTimestamp();
                    treeUpBackground = QueryBackground(surface, point);
                }
            }
            else ResetDirect();
            return;
        }

        if (button.Message == 0x201)
        {
            if (target.Action == DesktopMouse.Action.Place)
            {
                if (!Active || dragging || !beginDrag(point)) return;
            }
            else
            {
                if (Active || !allowDirect || !beginDirectRoll(point)) return;
                Active = directRoll = true;
                allowTrayRestore = false;
                foreground = target.Foreground;
                GetAsyncKeyState(0x1b);
            }
            dragging = true;
            delivered = point;
            mouse.Listen(null, true);
        }
        else if (dragging)
        {
            if (button.Message == 0x202 && point != delivered) dragTo(point);
            Finish(button.Message == 0x202);
        }
    }

    private bool LeftClickMoved(Point point)
    {
        return Math.Abs(point.X - treeDown.X) * 2 >= dragArea.Width ||
            Math.Abs(point.Y - treeDown.Y) * 2 >= dragArea.Height;
    }

    internal void Update(bool allowDirect = true)
    {
        DesktopMouse.Button button;
        while (mouse.Read(out button)) HandleButton(button, allowDirect);
        if (!Active)
        {
            if (allowDirect && hitTree != null) UpdateDirect();
            else Cancel();
            return;
        }
        if ((directRoll && !allowDirect) ||
            (GetAsyncKeyState(0x1b) & 0x8001) != 0 || SwitchedToApplication())
        {
            Cancel();
            return;
        }
        if (dragging)
        {
            Point point = mouse.Position;
            if (point != delivered) { delivered = point; dragTo(point); }
        }
        else PreviewHover();
    }

    internal void Cancel()
    {
        if (Active) Finish(false);
        else
        {
            generation++;
            ResetDirect();
            hoverQuery = null;
            mouse.Listen(null, false);
        }
    }

    private void ResetDirect()
    {
        treeDownBackground = treeUpBackground = null;
        DirectTreeHovered = DirectBallHovered = false;
    }

    internal static bool OtherButtonsDown()
    {
        return GetAsyncKeyState(0x02) < 0 || GetAsyncKeyState(0x04) < 0 ||
            GetAsyncKeyState(0x05) < 0 || GetAsyncKeyState(0x06) < 0;
    }

    internal static bool EscapeDown { get { return GetAsyncKeyState(0x1b) < 0; } }

    internal static bool KeyDown(System.Windows.Forms.Keys key) { return GetAsyncKeyState((int)key) < 0; }

    private void UpdateDirect()
    {
        if (treeDownBackground != null)
        {
            long now = Stopwatch.GetTimestamp();
            Point currentPoint;
            if (ModifiersDown() || GetAsyncKeyState(0x1b) < 0 ||
                (treeUpBackground == null && GetCursorPos(out currentPoint) && LeftClickMoved(currentPoint)) ||
                (treeUpBackground == null ? now - treeDownAt > Stopwatch.Frequency / 2 :
                    now - treeUpAt > Stopwatch.Frequency / 4))
                ResetDirect();
            else if (treeUpBackground != null && treeUpBackground.IsCompleted && treeDownBackground.IsCompleted)
            {
                bool shake = IsConfirmed(treeDownBackground) && IsConfirmed(treeUpBackground)
                    && hitTree(treeDown) && IsDesktopSurface(WindowFromPoint(treeDown));
                ResetDirect();
                if (shake) shakeTree();
            }
            else return;
        }
        Point point;
        bool ball = false, tree = false;
        IntPtr surface = IntPtr.Zero;
        if (GetCursorPos(out point))
        {
            ball = hitIdleBall != null && hitIdleBall(point);
            tree = !ball && hitTree(point);
            if (ball || tree) surface = WindowFromPoint(point);
        }
        if (surface == IntPtr.Zero || !IsDesktopSurface(surface) || GetAsyncKeyState(1) < 0 ||
            OtherButtonsDown() || ModifiersDown())
        {
            DirectTreeHovered = DirectBallHovered = false;
            hoverQuery = null;
            mouse.Listen(null, false);
            return;
        }
        if (hoverQuery != null && !hoverQuery.IsCompleted)
        {
            mouse.Listen(tree ? new DesktopMouse.Target(DesktopMouse.Action.Tree, point, surface, generation) : null, false);
            return;
        }
        bool confirmed = point == hoverPoint && surface == hoverSurface && IsConfirmed(hoverQuery);
        QueryBackground(surface, point);
        DirectBallHovered = ball && confirmed;
        DirectTreeHovered = tree && confirmed;
        var action = ball ? DesktopMouse.Action.Roll : DesktopMouse.Action.Tree;
        mouse.Listen(tree || confirmed ? new DesktopMouse.Target(action, point, surface, generation) : null, false);
    }

    private static bool IsConfirmed(Task<bool> query)
    {
        return query != null && query.Status == TaskStatus.RanToCompletion && query.Result;
    }

    private void Finish(bool completed)
    {
        generation++;
        Active = dragging = directRoll = false;
        ResetDirect();
        hoverQuery = null;
        mouse.Listen(null, false);
        endAction(completed);
    }

    private bool SwitchedToApplication()
    {
        IntPtr current = Native.GetForegroundWindow();
        if (current == IntPtr.Zero || current == foreground) return false;
        foreground = current;
        if (IsDesktopSurface(current) || IsTrayOrOwnWindow(current)) return false;
        bool restoring = allowTrayRestore && GetAsyncKeyState(0x12) >= 0
            && Stopwatch.GetTimestamp() - armedAt < Stopwatch.Frequency;
        allowTrayRestore = false;
        return !restoring;
    }

    private bool IsTrayOrOwnWindow(IntPtr window)
    {
        uint process;
        Native.GetWindowThreadProcessId(window, out process);
        if (process == OwnProcess || (hostProcess != 0 && process == hostProcess)) return true;
        string name = ClassOf(GetAncestor(window, 2));
        return name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd" || name == "NotifyIconOverflowWindow"
            || name == "TopLevelWindowForOverflowXamlIsland";
    }

    internal static bool ModifiersDown()
    {
        return GetAsyncKeyState(0x10) < 0 || GetAsyncKeyState(0x11) < 0 || GetAsyncKeyState(0x12) < 0
            || GetAsyncKeyState(0x5b) < 0 || GetAsyncKeyState(0x5c) < 0;
    }

    private static string ClassOf(IntPtr window)
    {
        var name = new StringBuilder(96);
        return Native.GetClassName(window, name, name.Capacity) == 0 ? "" : name.ToString();
    }

    internal static bool IsDesktopSurface(IntPtr window)
    {
        if (window == IntPtr.Zero) return false;
        IntPtr root = GetAncestor(window, 2);
        string host = ClassOf(root);
        if (host != "Progman" && host != "WorkerW") return false;
        if (window == root) return true;
        string leaf = ClassOf(window);
        if (leaf == "SysListView32" || leaf == "SHELLDLL_DefView" || leaf == "WorkerW") return true;
        uint process;
        Native.GetWindowThreadProcessId(window, out process);
        // 少数 Explorer 布局会在飘雪像素上返回本进程的桌面子窗口。
        return process == OwnProcess;
    }

    private void PreviewHover()
    {
        DesktopMouse.Target target = null;
        Point point;
        if (GetCursorPos(out point) && (canBegin == null || canBegin(point)) &&
            (hoverQuery == null || hoverQuery.IsCompleted))
        {
            IntPtr surface = WindowFromPoint(point);
            if (IsDesktopSurface(surface) && IsConfirmed(QueryBackground(surface, point)))
                target = new DesktopMouse.Target(DesktopMouse.Action.Place, point, surface, generation);
        }
        mouse.Listen(target, true);
    }

    private Task<bool> QueryBackground(IntPtr surface, Point point)
    {
        long now = Stopwatch.GetTimestamp();
        if (hoverQuery != null && point == hoverPoint && surface == hoverSurface
            && now - hoverAt < Stopwatch.Frequency / 8) return hoverQuery;
        hoverAt = now;
        hoverPoint = point;
        hoverSurface = surface;
        hoverQuery = Task.Run(() => IsFreeDesktopPoint(surface, point));
        return hoverQuery;
    }

    private static bool IsFreeDesktopPoint(IntPtr surface, Point point)
    {
        IntPtr folder = Native.FindWindowEx(GetAncestor(surface, 2), IntPtr.Zero, "SHELLDLL_DefView", null);
        if (folder == IntPtr.Zero)
        {
            // 壁纸与图标位于不同 WorkerW 的 Explorer 布局。
            folder = Native.FindWindowEx(Native.FindWindow("Progman", null), IntPtr.Zero, "SHELLDLL_DefView", null);
            for (IntPtr worker = Native.FindWindowEx(IntPtr.Zero, IntPtr.Zero, "WorkerW", null);
                folder == IntPtr.Zero && worker != IntPtr.Zero;
                worker = Native.FindWindowEx(IntPtr.Zero, worker, "WorkerW", null))
                folder = Native.FindWindowEx(worker, IntPtr.Zero, "SHELLDLL_DefView", null);
        }
        IntPtr list = folder == IntPtr.Zero ? IntPtr.Zero : Native.FindWindowEx(folder, IntPtr.Zero, "SysListView32", null);
        if (list == IntPtr.Zero) return false;
        if (!Native.IsWindowVisible(list)) return true;
        return IsListBackground(list, point);
    }

    private static bool IsListBackground(IntPtr list, Point point)
    {
        IAccessible client = null;
        object hit = null;
        try
        {
            Guid iid = typeof(IAccessible).GUID;
            if (AccessibleObjectFromWindow(list, 0xfffffffc, ref iid, out client) != 0 || client == null) return false;
            hit = client.accHitTest(point.X, point.Y);
            return hit is int && (int)hit == 0;
        }
        catch (COMException) { return false; }
        catch (InvalidCastException) { return false; }
        finally
        {
            if (hit != null && !ReferenceEquals(hit, client) && Marshal.IsComObject(hit)) Marshal.ReleaseComObject(hit);
            if (client != null) Marshal.ReleaseComObject(client);
        }
    }

    public void Dispose()
    {
        Cancel();
        mouse.Dispose();
    }

    [DllImport("user32.dll")] private static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] private static extern bool GetCursorPos(out Point point);
    [DllImport("user32.dll")] private static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [DllImport("user32.dll")] private static extern short GetAsyncKeyState(int key);
    [DllImport("oleacc.dll")] private static extern int AccessibleObjectFromWindow(IntPtr window, uint objectId,
        ref Guid iid, [MarshalAs(UnmanagedType.Interface)] out IAccessible client);
}
