using System.Security.Cryptography;
using System.Text;
using DeskBeam.Core;
using Microsoft.Win32;

namespace DeskBeam;

/// <summary>Loads/saves %LOCALAPPDATA%\DeskBeam\config.json; DPAPI-protects pairing secrets; manages autostart.</summary>
internal sealed class ConfigStore
{
    public static readonly string Folder =
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "DeskBeam");

    private static readonly string FilePath = Path.Combine(Folder, "config.json");
    private readonly object _gate = new();

    public AppConfig Config { get; }

    public ConfigStore()
    {
        string? json = null;
        try
        {
            if (File.Exists(FilePath)) json = File.ReadAllText(FilePath, Encoding.UTF8);
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }

        Config = AppConfig.FromJson(json);
        if (json is null) Save(); // persist the newly generated clientId right away
    }

    /// <summary>Thread-safe; writes atomically via a temp file.</summary>
    public void Save()
    {
        lock (_gate)
        {
            try
            {
                Directory.CreateDirectory(Folder);
                string tmp = FilePath + ".tmp";
                File.WriteAllText(tmp, Config.ToJson(), new UTF8Encoding(false));
                File.Move(tmp, FilePath, overwrite: true);
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    /// <summary>Stores/updates a paired Mac and persists. Secret is DPAPI (CurrentUser) protected.</summary>
    public void UpsertPairedMac(string deviceId, string deviceName, string sharedSecret, string host, int port)
    {
        lock (_gate)
        {
            var mac = Config.FindPaired(deviceId);
            if (mac is null)
            {
                mac = new PairedMac { DeviceId = deviceId };
                Config.PairedMacs.Add(mac);
            }
            mac.DeviceName = deviceName;
            mac.EncryptedSecret = Protect(sharedSecret);
            mac.LastHost = host;
            mac.LastPort = port;
        }
        Save();
    }

    public void UpdateLastEndpoint(string deviceId, string? deviceName, string host, int port)
    {
        lock (_gate)
        {
            var mac = Config.FindPaired(deviceId);
            if (mac is null) return;
            if (!string.IsNullOrEmpty(deviceName)) mac.DeviceName = deviceName;
            mac.LastHost = host;
            mac.LastPort = port;
        }
        Save();
    }

    /// <summary>Decrypted sharedSecret of a paired Mac, or null if unknown / undecryptable (other user/PC).</summary>
    public string? GetSecret(string? deviceId)
    {
        PairedMac? mac;
        lock (_gate) mac = Config.FindPaired(deviceId);
        if (mac is null || string.IsNullOrEmpty(mac.EncryptedSecret)) return null;
        try
        {
            byte[] plain = ProtectedData.Unprotect(Convert.FromBase64String(mac.EncryptedSecret), null, DataProtectionScope.CurrentUser);
            return Encoding.UTF8.GetString(plain);
        }
        catch (CryptographicException) { return null; }
        catch (FormatException) { return null; }
    }

    public void RemovePairedMacs(IReadOnlyCollection<string> deviceIds)
    {
        lock (_gate)
        {
            Config.PairedMacs.RemoveAll(m => deviceIds.Contains(m.DeviceId, StringComparer.OrdinalIgnoreCase));
        }
        Save();
    }

    public List<PairedMac> SnapshotPairedMacs()
    {
        lock (_gate) return Config.PairedMacs.ToList();
    }

    private static string Protect(string secret) =>
        Convert.ToBase64String(ProtectedData.Protect(Encoding.UTF8.GetBytes(secret), null, DataProtectionScope.CurrentUser));

    // --- Autostart: HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DeskBeam ---

    private const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
    private const string RunValue = "DeskBeam";

    public static bool IsAutostartEnabled()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKey, writable: false);
            return key?.GetValue(RunValue) is string;
        }
        catch (Exception) { return false; }
    }

    public static void SetAutostart(bool enabled)
    {
        try
        {
            using var key = Registry.CurrentUser.CreateSubKey(RunKey, writable: true);
            if (enabled && Environment.ProcessPath is { } exe)
                key.SetValue(RunValue, $"\"{exe}\"", RegistryValueKind.String);
            else
                key.DeleteValue(RunValue, throwOnMissingValue: false);
        }
        catch (Exception)
        {
            // Policy-restricted registry: ignore, the checkbox simply won't stick.
        }
    }

    /// <summary>Keeps the Run entry pointing at the current exe (e.g. after the user moved it or after an update).</summary>
    public static void RefreshAutostartPath()
    {
        if (IsAutostartEnabled()) SetAutostart(true);
    }
}
