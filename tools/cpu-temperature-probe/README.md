# CPU package temperature and power feasibility probe (Windows x64)

采集助手默认只启用 LibreHardwareMonitor 的 CPU 传感器。PawnIO 驱动需单独安装。
验收版请求显卡功耗时，助手以两秒为间隔读取受支持的 AMD / Intel 显卡功耗。只发布整卡、封装或核心中可信的读数；同品牌多卡无法安全区分时留空。不发送其他 GPU 传感器。

With .NET 10 SDK, in this directory:

```powershell
dotnet build -c Release
dotnet run -c Release --no-build -- --self-test
dotnet run -c Release --no-build
```

The real probe prints one versioned JSON record and exits. Exit codes: 0 valid package
temperature and/or power sample; 2 driver install marker not detected; 3 no valid package sample (may include
an inaccessible or stopped driver); 4 explicit permission error; 5 other error;
64 bad arguments. The process token’s elevation status is included, not modified.

验收版将采集助手放在主程序相邻的 `cpu-temperature-probe` 目录。从岛仔的「系统性能」设置启动时，助手申请管理员权限，通过当前会话的共享内存提供读数，随岛仔退出。

## 硬件验收

1. On Windows x64 without PawnIO, require exit 2, empty readings, and no setup prompt.
2. On Intel i5-12450H and AMD Ryzen 7 5800H, after explicitly approved installation
   of the official signed PawnIO driver, run as standard user and elevated, separately.
   Compare source-labelled package/die temperatures and package watts at idle, load and after sleep
   against the corresponding reading from LibreHardwareMonitor. Do not compare a
   hottest-core reading to a package/die value as if they were identical.
3. With insufficient privilege, blocked or missing driver, or an unsupported sensor,
   do not invent a value. A missing reading must not block the main app.
4. Any eventual privileged component must expose only bounded local temperature
   data, not generic hardware operations; do not loosen PawnIO permissions, turn off
   security features, or use WinRing0. Test a normal-user main process before shipping.

Upstream: [LibreHardwareMonitorLib 0.9.6](https://www.nuget.org/packages/LibreHardwareMonitorLib/0.9.6)
(MPL-2.0), [PawnIO official project](https://pawnio.eu/)。PawnIO 驱动由官方提供。
