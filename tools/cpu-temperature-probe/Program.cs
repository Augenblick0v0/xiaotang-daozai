using System.Diagnostics;
using System.IO.MemoryMappedFiles;
using System.Security.Principal;
using System.Text.Json;
using LibreHardwareMonitor.Hardware;
using LibreHardwareMonitor.Hardware.Gpu;
using System.Globalization;
using LibreHardwareMonitor.PawnIo;

if (args is ["--self-test"])
    return SelfTest();
int parentPid = 0;
if (args.Length != 0 &&
    (args is not ["--serve", var pid] || !int.TryParse(pid, out parentPid) || parentPid <= 0))
{
    Console.Error.WriteLine("Usage: CpuTemperatureProbe [--self-test | --serve <daozai PID>]");
    return 64;
}

try
{
    using var identity = WindowsIdentity.GetCurrent();
    bool elevated = new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator);
    if (!PawnIo.IsInstalled)
        return Emit("driver_not_detected", elevated, null, []);

    if (parentPid != 0 && !elevated)
        return Emit("access_denied", false, PawnIo.Version?.ToString(), []);

    var computer = new Computer { IsCpuEnabled = true };
    try
    {
        computer.Open();
        var cpus = computer.Hardware.Where(h => h.HardwareType == HardwareType.Cpu).ToArray();
        if (parentPid != 0)
            return Serve(parentPid, computer, cpus);
        for (int i = 0; i < 3; i++)
        {
            var readings = ReadPackages(cpus);

            if (readings.Count != 0 && (i == 2 || readings.All(r =>
                r.Celsius is not null && r.PackageWatts is not null)))
                return Emit("ok", elevated, PawnIo.Version?.ToString(), readings);
            if (i < 2)
                Thread.Sleep(500);
        }
        return Emit("no_package_reading", elevated, PawnIo.Version?.ToString(), []);
    }
    finally
    {
        computer.Close();
    }
}
catch (Exception ex)
{
    Console.Error.WriteLine(ex.GetType().Name + ": " + ex.Message);
    return Emit(ex is UnauthorizedAccessException ? "access_denied" : "probe_failed", null, null, []);
}

static List<Reading> ReadPackages(IHardware[] cpus)
{
    var readings = new List<Reading>();
    foreach (var cpu in cpus)
    {
        cpu.Update();
        var reading = Select(cpu.Name, cpu.Sensors
            .Where(s => s.SensorType == SensorType.Temperature)
            .Select(s => (s.Name, s.Value)));
        float? packageWatts = SelectPackagePower(cpu.Sensors
            .Where(s => s.SensorType == SensorType.Power)
            .Select(s => (s.Name, s.Value)));
        if (reading is not null || packageWatts is not null)
            readings.Add(new Reading(cpu.Name, reading?.Sensor, reading?.Celsius, packageWatts));
    }
    return readings;
}

static int Serve(int parentPid, Computer computer, IHardware[] cpus)
{
    using var parent = Process.GetProcessById(parentPid);
    if (!parent.ProcessName.Equals("daozai", StringComparison.OrdinalIgnoreCase))
        return 64;

    // 同一会话内只发布温度和功耗，岛仔以只读方式映射。父进程退出后随即结束。
    using var mapping = MemoryMappedFile.CreateNew(
        $@"Local\Daozai.CpuSensor.{parentPid}", 24, MemoryMappedFileAccess.ReadWrite);
    using var view = mapping.CreateViewAccessor(0, 24);
    using var gpuMapping = MemoryMappedFile.CreateNew(
        $@"Local\Daozai.GpuSensor.{parentPid}", 40, MemoryMappedFileAccess.ReadWrite);
    using var gpuView = gpuMapping.CreateViewAccessor(0, 40);
    uint sequence = 0;
    uint gpuSequence = 0;
    gpuView.Write(4, 1u);
    int gpuInterval = 0;
    bool gpuFailureLogged = false;
    view.Write(4, 1u);
    do
    {
        var readings = ReadPackages(cpus);
        float temperature = readings.Max(r => r.Celsius) ?? float.NaN;
        float power = readings.Count == cpus.Length && readings.All(r => r.PackageWatts.HasValue)
            ? readings.Sum(r => r.PackageWatts.GetValueOrDefault())
            : float.NaN;
        view.Write(0, ++sequence);
        Thread.MemoryBarrier();
        view.Write(8, Environment.TickCount64);
        view.Write(16, temperature);
        view.Write(20, power);
        Thread.MemoryBarrier();
        view.Write(0, ++sequence);
        if (gpuInterval++ % 2 == 0)
        {
            GpuReading amd = default, intel = default;
            try
            {
                bool requested = GpuPowerRequested(parentPid);
                if (computer.IsGpuEnabled != requested)
                    computer.IsGpuEnabled = requested;
                if (requested)
                {
                    amd = ReadGpuPower(computer.Hardware, HardwareType.GpuAmd);
                    intel = ReadGpuPower(computer.Hardware, HardwareType.GpuIntel);
                }
            }
            catch (Exception ex)
            {
                // GPU telemetry is optional. Never stop publishing CPU samples if a provider fails.
                if (!gpuFailureLogged)
                    Console.Error.WriteLine("GPU telemetry: " + ex.GetType().Name);
                gpuFailureLogged = true;
            }
            gpuView.Write(0, ++gpuSequence);
            Thread.MemoryBarrier();
            gpuView.Write(8, Environment.TickCount64);
            gpuView.Write(16, amd.Kind);
            gpuView.Write(20, amd.Watts);
            gpuView.Write(24, amd.Device);
            gpuView.Write(28, intel.Kind);
            gpuView.Write(32, intel.Watts);
            gpuView.Write(36, intel.Device);
            Thread.MemoryBarrier();
            gpuView.Write(0, ++gpuSequence);
        }
    } while (!parent.WaitForExit(1000));
    return 0;
}

static bool GpuPowerRequested(int parentPid)
{
    if (!EventWaitHandle.TryOpenExisting($@"Local\Daozai.GpuDemand.{parentPid}", out var requested))
        return false;
    using (requested)
        return requested.WaitOne(0);
}

static GpuReading ReadGpuPower(IEnumerable<IHardware> hardware, HardwareType type)
{
    var candidates = hardware.Where(gpu => gpu.HardwareType == type).Take(2).ToArray();
    if (candidates.Length != 1)
        return default;
    if (candidates[0] is not GenericGpu adapter ||
        PciDevice(adapter.DeviceId, type == HardwareType.GpuAmd ? "1002" : "8086") is not uint device)
        return default;
    adapter.Update();
    // LHM distinguishes Intel iGPU from Arc through the adapter identifier.
    bool integratedIntel = type == HardwareType.GpuIntel &&
        adapter.Identifier.ToString().StartsWith("/gpu-intel-integrated/", StringComparison.Ordinal);
    return SelectGpuPower(type, integratedIntel, adapter.Sensors
        .Where(s => s.SensorType == SensorType.Power).Select(s => (s.Name, s.Value))) with { Device = device };
}

static uint? PciDevice(string id, string vendor)
{
    // ADL and IGCL supply a Windows PCI PnP ID; backend reports using
    // generic/virtual IDs cannot be associated with a DXGI adapter.
    string prefix = "VEN_" + vendor + "&DEV_";
    int at = id.IndexOf(prefix, StringComparison.OrdinalIgnoreCase);
    int start = at + prefix.Length;
    return at >= 0 && id.Length >= start + 4 &&
        uint.TryParse(id.AsSpan(start, 4), NumberStyles.HexNumber, CultureInfo.InvariantCulture, out uint device) &&
        device > 0 ? device : null;
}

static GpuReading SelectGpuPower(HardwareType type, bool integratedIntel, IEnumerable<(string Name, float? Value)> sensors)
{
    // Names follow the pinned LibreHardwareMonitor 0.9.6. Do not add these
    // readings together or substitute a power limit for measured watts.
    (string Name, uint Kind)[] priorities = type switch
    {
        HardwareType.GpuAmd => [("GPU Package", 2), ("GPU Core", 3)],
        HardwareType.GpuIntel when integratedIntel => [("GPU Power", 3)],
        HardwareType.GpuIntel => [("GPU Total", 1), ("GPU Package", 2)],
        _ => []
    };
    var values = sensors.ToArray();
    foreach (var key in priorities)
        foreach (var (name, value) in values)
            if (name == key.Name && value is float w && float.IsFinite(w) && w is > 0f and <= 2000f)
                return new(key.Kind, w);
    return default;
}

static int Emit(string status, bool? elevated, string? driverVersion, IReadOnlyList<Reading> readings)
{
    Console.WriteLine(JsonSerializer.Serialize(new { schema = 1, status, elevated, driverVersion, readings },
        new JsonSerializerOptions { PropertyNamingPolicy = JsonNamingPolicy.CamelCase }));
    return status switch
    {
        "ok" => 0,
        "driver_not_detected" => 2,
        "no_package_reading" => 3,
        "access_denied" => 4,
        _ => 5
    };
}

static float? SelectPackagePower(IEnumerable<(string Name, float? Value)> sensors)
{
    foreach (var (name, value) in sensors)
        if (name is "CPU Package" or "Package" && value is float w && float.IsFinite(w) && w is > 0f and <= 2000f)
            return w;
    return null;
}

static Reading? Select(string cpu, IEnumerable<(string Name, float? Value)> sensors)
{
    // LHM 0.9.6: Intel package, or AMD die temperature (prefer Tdie to Tctl).
    // An isolated core, CCD, ACPI thermal zone, or offset Tctl is not interchangeable.
    return sensors
        .Where(s => s.Value is float t && float.IsFinite(t) && t is > 0f and <= 150f)
        .Select(s => (s.Name, Value: s.Value!.Value, Rank: s.Name switch
        {
            "CPU Package" or "Core (Tdie)" => 0,
            "Core (Tctl/Tdie)" => 1,
            _ => 2
        }))
        .Where(s => s.Rank < 2)
        .OrderBy(s => s.Rank)
        .ThenByDescending(s => s.Value)
        .Select(s => new Reading(cpu, s.Name, s.Value))
        .FirstOrDefault();
}

static int SelfTest()
{
    Check("Intel", [("CPU Core #1", 82), ("CPU Package", 64)], new("Intel", "CPU Package", 64));
    Check("AMD", [("Core (Tctl)", 85), ("Core (Tdie)", 63), ("Core (Tctl/Tdie)", 72)], new("AMD", "Core (Tdie)", 63));
    Check("AMD paired", [("Core (Tdie)", null), ("Core (Tctl/Tdie)", 55)], new("AMD paired", "Core (Tctl/Tdie)", 55));
    Check("invalid", [("CPU Package", float.NaN), ("CPU Package", float.PositiveInfinity),
        ("CPU Package", 0), ("CPU Package", 151), ("Core (Tctl)", 66), ("CCD1 (Tdie)", 53)], null);
    Check("empty", [], null);
    if (SelectPackagePower([("CPU Cores", 16), ("CPU Package", 28.5f)]) != 28.5f ||
        SelectPackagePower([("Package", 15), ("SoC", 9)]) != 15f ||
        SelectPackagePower([("Package", float.NaN), ("CPU Cores", 11)]) is not null)
        throw new InvalidOperationException("Unexpected package power selection");
    if (SelectGpuPower(HardwareType.GpuAmd, false, [("GPU Core", 30), ("GPU Package", 75)]) != new GpuReading(2, 75) ||
        SelectGpuPower(HardwareType.GpuAmd, false, [("GPU PPT", 150), ("GPU Core", 15)]) != new GpuReading(3, 15) ||
        SelectGpuPower(HardwareType.GpuIntel, false, [("GPU Package", 40), ("GPU Total", 60)]) != new GpuReading(1, 60) ||
        SelectGpuPower(HardwareType.GpuIntel, false, [("GPU Total", float.NaN), ("GPU Package", 41)]) != new GpuReading(2, 41) ||
        SelectGpuPower(HardwareType.GpuIntel, true, [("GPU Power", 4)]) != new GpuReading(3, 4) ||
        SelectGpuPower(HardwareType.GpuIntel, true, [("GPU Power", 0)]).Kind != 0)
        throw new InvalidOperationException("Unexpected GPU power selection");
    if (PciDevice(@"PCI\VEN_1002&DEV_73DF&SUBSYS_12345678", "1002") != 0x73df ||
        PciDevice(@"PCI\VEN_1002&DEV_73DF", "8086") is not null ||
        PciDevice("PCI adapter without usable ID", "1002") is not null)
        throw new InvalidOperationException("Unexpected GPU device identification");
    Console.WriteLine("5 temperature, 3 CPU power, 6 GPU power and 3 device ID checks passed.");
    return 0;

    static void Check(string cpu, (string Name, float? Value)[] input, Reading? expected)
    {
        if (Select(cpu, input) != expected)
            throw new InvalidOperationException("Unexpected temperature selection: " + cpu);
    }
}

internal sealed record Reading(string Cpu, string? Sensor, float? Celsius, float? PackageWatts = null);

internal readonly record struct GpuReading(uint Kind, float Watts, uint Device = 0);
