# CPU package temperature and power feasibility probe (Windows x64)

Standalone, pre-integration. Does not install or start a driver or service, change access
controls, start Core Temp, or change Daozai. The only enabled LibreHardwareMonitor
hardware group is CPU. Incidental CPU telemetry internally sampled by the library
is neither returned nor persisted. It does not poll GPU, fan controllers, or disk sensors.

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

## Acceptance before integration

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
(MPL-2.0), [PawnIO official project](https://pawnio.eu/). This spike does not redistribute
either the driver or the library binaries.
