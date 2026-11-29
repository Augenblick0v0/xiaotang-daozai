using System.Security.Principal;
using System.Text.Json;
using LibreHardwareMonitor.Hardware;
using LibreHardwareMonitor.PawnIo;

if (args is ["--self-test"])
    return SelfTest();
if (args.Length != 0)
{
    Console.Error.WriteLine("Usage: CpuTemperatureProbe [--self-test]");
    return 64;
}

try
{
    using var identity = WindowsIdentity.GetCurrent();
    bool elevated = new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator);
    if (!PawnIo.IsInstalled)
        return Emit("driver_not_detected", elevated, null, []);

    var computer = new Computer { IsCpuEnabled = true };
    try
    {
        computer.Open();
        var cpus = computer.Hardware.Where(h => h.HardwareType == HardwareType.Cpu).ToArray();
        for (int i = 0; i < 3; i++)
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
    Console.WriteLine("5 sensor selection checks passed. 3 package power checks passed.");
    return 0;

    static void Check(string cpu, (string Name, float? Value)[] input, Reading? expected)
    {
        if (Select(cpu, input) != expected)
            throw new InvalidOperationException("Unexpected temperature selection: " + cpu);
    }
}

internal sealed record Reading(string Cpu, string? Sensor, float? Celsius, float? PackageWatts = null);
