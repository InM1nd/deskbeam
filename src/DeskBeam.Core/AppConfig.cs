using System.Text.Json;

namespace DeskBeam.Core;

/// <summary>Persisted as %LOCALAPPDATA%\DeskBeam\config.json.</summary>
public sealed class AppConfig
{
    /// <summary>Persistent client UUID sent as clientId in hello/auth/pair.</summary>
    public string ClientId { get; set; } = Guid.NewGuid().ToString("D");

    public List<PairedMac> PairedMacs { get; set; } = new();

    /// <summary>Optional manual "host[:port]" override (for networks where mDNS is blocked, Tailscale, ...).</summary>
    public string? ManualHost { get; set; }

    /// <summary><c>Screen.DeviceName</c> of the monitor the viewer opens on; null = primary.</summary>
    public string? PreferredMonitorDeviceName { get; set; }

    public bool StartFullscreen { get; set; } = true;

    public bool AutoUpdateCheck { get; set; } = true;

    /// <summary>Remote control: send Windows Ctrl as Mac Cmd (and Win as Ctrl), so Ctrl+C / Ctrl+V act as Cmd+C / Cmd+V.</summary>
    public bool SwapCtrlCmd { get; set; }

    public PairedMac? FindPaired(string? deviceId) =>
        string.IsNullOrEmpty(deviceId)
            ? null
            : PairedMacs.FirstOrDefault(m => string.Equals(m.DeviceId, deviceId, StringComparison.OrdinalIgnoreCase));

    private static readonly JsonSerializerOptions JsonOptions = new(JsonSerializerDefaults.Web) { WriteIndented = true };

    public string ToJson() => JsonSerializer.Serialize(this, JsonOptions);

    /// <summary>Returns a valid config even for empty/corrupt JSON (a fresh one in that case).</summary>
    public static AppConfig FromJson(string? json)
    {
        AppConfig? config = null;
        if (!string.IsNullOrWhiteSpace(json))
        {
            try { config = JsonSerializer.Deserialize<AppConfig>(json, JsonOptions); }
            catch (JsonException) { config = null; }
        }

        config ??= new AppConfig();
        if (!Guid.TryParse(config.ClientId, out _)) config.ClientId = Guid.NewGuid().ToString("D");
        config.PairedMacs ??= new List<PairedMac>();
        config.PairedMacs.RemoveAll(m => m is null || string.IsNullOrEmpty(m.DeviceId));
        return config;
    }
}

public sealed class PairedMac
{
    public string DeviceId { get; set; } = string.Empty;
    public string DeviceName { get; set; } = string.Empty;

    /// <summary>Base64 of the DPAPI (CurrentUser) protected UTF-8 sharedSecret.</summary>
    public string EncryptedSecret { get; set; } = string.Empty;

    public string? LastHost { get; set; }
    public int LastPort { get; set; }
}
