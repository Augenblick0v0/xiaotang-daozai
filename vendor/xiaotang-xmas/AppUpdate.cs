using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Reflection;
using System.Runtime.Serialization;
using System.Runtime.Serialization.Json;
using System.Security.Cryptography;
using System.Windows.Forms;

[assembly: AssemblyVersion("1.2.1.0")]
[assembly: AssemblyProduct("圣诞桌面")]

internal sealed class AppUpdate
{
    internal const string Repository = "Renly1994/xiaotang-xmas";
    private const string AssetName = "ChristmasDesktop.exe";
    private const int MaxBytes = 32 * 1024 * 1024;
    internal static readonly Version Current = typeof(AppUpdate).Assembly.GetName().Version;
    internal readonly Version Version;
    private readonly string file, digest;

    private AppUpdate(Version version, string file, string digest)
    {
        Version = version;
        this.file = file;
        this.digest = digest;
    }

    [DataContract]
    private class Release
    {
        [DataMember] public string tag_name { get; set; }
        [DataMember] public bool draft { get; set; }
        [DataMember] public bool prerelease { get; set; }
        [DataMember] public Asset[] assets { get; set; }
    }

    [DataContract]
    private class Asset
    {
        [DataMember] public string name { get; set; }
        [DataMember] public long size { get; set; }
        [DataMember] public string digest { get; set; }
    }

    private static string Hash(Stream stream)
    {
        using (var sha = SHA256.Create())
            return BitConverter.ToString(sha.ComputeHash(stream)).Replace("-", "").ToLowerInvariant();
    }

    private static void Verify(Stream stream, string expected)
    {
        if (Hash(stream) != expected) throw new InvalidDataException("更新包校验失败。");
    }

    internal static AppUpdate Check()
    {
        ServicePointManager.SecurityProtocol |= SecurityProtocolType.Tls12;
        using (var client = new HttpClient { Timeout = TimeSpan.FromSeconds(40), MaxResponseContentBufferSize = MaxBytes })
        {
            client.DefaultRequestHeaders.UserAgent.ParseAdd("ChristmasDesktop/" + Current.ToString(3));
            string api = "https://api.github.com/repos/" + Repository + "/releases/latest";
            Release release;
            using (var json = new MemoryStream(client.GetByteArrayAsync(api).GetAwaiter().GetResult()))
                release = (Release)new DataContractJsonSerializer(typeof(Release)).ReadObject(json);

            Version tag;
            if (release == null || release.draft || release.prerelease || release.tag_name == null ||
                !release.tag_name.StartsWith("v", StringComparison.Ordinal) ||
                !System.Version.TryParse(release.tag_name.Substring(1), out tag) || tag.Build < 0 ||
                tag.Revision >= 0 || release.tag_name != "v" + tag)
                throw new InvalidDataException("发布版本号无效。");
            var next = new Version(tag.Major, tag.Minor, tag.Build, 0);
            if (next <= Current) return null;
            var asset = (release.assets ?? new Asset[0]).SingleOrDefault(a => a.name == AssetName);
            if (asset == null || asset.size <= 0 || asset.size > MaxBytes || asset.digest == null ||
                !System.Text.RegularExpressions.Regex.IsMatch(asset.digest, @"\Asha256:[a-f0-9]{64}\z"))
                throw new InvalidDataException("发布包缺少有效的文件或校验值。");
            string expected = asset.digest.Substring(7);
            string download = "https://github.com/" + Repository + "/releases/download/" + release.tag_name + "/" + AssetName;
            byte[] bytes = client.GetByteArrayAsync(download).GetAwaiter().GetResult();
            if (bytes.LongLength != asset.size) throw new InvalidDataException("更新包大小不完整。");
            using (var data = new MemoryStream(bytes)) Verify(data, expected);
            string cache = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "ChristmasDesktop", "Updates");
            Directory.CreateDirectory(cache);
            string path = Path.Combine(cache, "ChristmasDesktop.next.exe");
            string temp = Path.Combine(cache, Guid.NewGuid().ToString("N") + ".tmp");
            try
            {
                File.WriteAllBytes(temp, bytes);
                var candidate = AssemblyName.GetAssemblyName(temp);
                if (candidate.Name != typeof(AppUpdate).Assembly.GetName().Name || candidate.Version != next)
                    throw new InvalidDataException("更新包与发布版本不符。");
                if (File.Exists(path)) File.Replace(temp, path, null);
                else File.Move(temp, path);
            }
            finally { File.Delete(temp); }
            return new AppUpdate(next, path, expected);
        }
    }

    internal void InstallOnExit(bool restart)
    {
        string target = Application.ExecutablePath;
        string args = "--apply-update " + Process.GetCurrentProcess().Id + " \"" + target + "\" " + digest + (restart ? " restart" : " exit");
        using (var locked = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.Read))
        {
            Verify(locked, digest);
            using (Process.Start(new ProcessStartInfo(file, args) { UseShellExecute = false })) { }
        }
    }

    internal static void Apply(string[] args)
    {
        int pid;
        if (args.Length != 5 || !int.TryParse(args[1], out pid) ||
            (args[4] != "exit" && args[4] != "restart")) return;
        string target = Path.GetFullPath(args[2]), source = Application.ExecutablePath;
        if (!Path.GetExtension(target).Equals(".exe", StringComparison.OrdinalIgnoreCase) ||
            string.Equals(source, target, StringComparison.OrdinalIgnoreCase)) return;
        bool restart = args[4] == "restart";
        string temp = Path.Combine(Path.GetDirectoryName(target), ".xmas-" + Guid.NewGuid().ToString("N") + ".tmp");
        string backup = temp + ".bak";
        try
        {
            try
            {
                using (var parent = Process.GetProcessById(pid))
                    if (!parent.WaitForExit(15000)) throw new IOException("请先退出正在运行的圣诞桌面。");
            }
            catch (ArgumentException) { } // 原进程已经退出。
            var previous = AssemblyName.GetAssemblyName(target);
            if (previous.Name != typeof(AppUpdate).Assembly.GetName().Name || previous.Version >= Current) return;
            File.Copy(source, temp);
            using (var staged = File.OpenRead(temp)) Verify(staged, args[3]);
            File.Replace(temp, target, backup);
            if (restart)
            {
                try { Launch(target); }
                catch { File.Replace(backup, target, null); throw; }
            }
            File.Delete(backup);
        }
        catch (Exception error)
        {
            MessageBox.Show("更新未完成。\n" + error.Message, "圣诞桌面", MessageBoxButtons.OK, MessageBoxIcon.Information);
            if (restart && File.Exists(target)) Launch(target);
        }
        finally { if (File.Exists(temp)) File.Delete(temp); }
    }

    private static void Launch(string path)
    {
        using (Process.Start(new ProcessStartInfo(path) { WorkingDirectory = Path.GetDirectoryName(path), UseShellExecute = false })) { }
    }
}
