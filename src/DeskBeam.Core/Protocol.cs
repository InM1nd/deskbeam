using System.Text.Json;

namespace DeskBeam.Core;

/// <summary>DeskBeam Wire Protocol v2 (backwards-compatible with v1) — JSON text messages exchanged on the control channel.</summary>
public static class Protocol
{
    public const string ServiceType = "_deskbeam._tcp.local.";

    // Outbound (Windows → Mac). Anonymous types keep the exact wire property names.
    private static readonly JsonSerializerOptions OutOptions = new();

    public static string HelloControl(string clientId, string clientName, string version,
        int screenWidth, int screenHeight, double devicePixelRatio) =>
        JsonSerializer.Serialize(new
        {
            type = "hello",
            role = "control",
            clientId,
            clientName,
            version,
            screenWidth,
            screenHeight,
            devicePixelRatio,
        }, OutOptions);

    public static string Auth(string hmac, string clientId, string clientName) =>
        JsonSerializer.Serialize(new { type = "auth", hmac, clientId, clientName }, OutOptions);

    public static string Pair(string code, string clientId, string clientName) =>
        JsonSerializer.Serialize(new { type = "pair", code, clientId, clientName }, OutOptions);

    public static string Ping(long ts) =>
        JsonSerializer.Serialize(new { type = "ping", ts }, OutOptions);

    public static string DisplayInfo(int width, int height, double devicePixelRatio) =>
        JsonSerializer.Serialize(new { type = "display_info", width, height, devicePixelRatio }, OutOptions);

    public static string ViewerClosed() => "{\"type\":\"viewer_closed\"}";

    /// <summary>Parses any inbound control message; null if it is not a JSON object with a string "type".</summary>
    public static InboundMessage? ParseInbound(string json)
    {
        try
        {
            var msg = JsonSerializer.Deserialize<InboundMessage>(json, InOptions);
            return string.IsNullOrEmpty(msg?.Type) ? null : msg;
        }
        catch (JsonException)
        {
            return null;
        }
    }

    private static readonly JsonSerializerOptions InOptions = new(JsonSerializerDefaults.Web);

    /// <summary>True for a 6-digit numeric pairing code.</summary>
    public static bool IsValidPairingCode(string? code) =>
        code is { Length: 6 } && code.All(c => c >= '0' && c <= '9');
}

/// <summary>
/// Union of every Mac → Windows control message:
/// challenge, auth_ok, auth_required, pair_ok, pair_error, pong, stream_start, stream_options, stream_stop.
/// </summary>
public sealed class InboundMessage
{
    public string Type { get; set; } = string.Empty;

    // challenge / auth_ok / pair_ok
    public string? Nonce { get; set; }
    public string? DeviceId { get; set; }
    public string? DeviceName { get; set; }

    // challenge / auth_required
    public bool? PairingActive { get; set; }

    // pair_ok / pair_error
    public string? SharedSecret { get; set; }
    public string? Reason { get; set; }

    // pong
    public double? Ts { get; set; }

    // stream_start
    public string? SessionToken { get; set; }
    public int? WsPort { get; set; }
    public string? Mode { get; set; }
    public string? Codec { get; set; }
    public double? Fps { get; set; }
    public int? Width { get; set; }
    public int? Height { get; set; }

    // stream_start / stream_options (v2; absent from v1 senders)
    public bool? Audio { get; set; }
    public bool? Control { get; set; }
}

public static class MessageTypes
{
    public const string Challenge = "challenge";
    public const string AuthOk = "auth_ok";
    public const string AuthRequired = "auth_required";
    public const string PairOk = "pair_ok";
    public const string PairError = "pair_error";
    public const string Pong = "pong";
    public const string StreamStart = "stream_start";
    public const string StreamOptions = "stream_options";
    public const string StreamStop = "stream_stop";
}
