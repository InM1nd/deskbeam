using System.Globalization;

namespace DeskBeam.Core;

/// <summary>A Mac DeskBeam sender we may connect to. DeviceId/Name are known from mDNS TXT or saved pairing.</summary>
public sealed record MacEndpoint(string Host, int Port, string? DeviceId, string? Name, string Source)
{
    public const int DefaultPort = 57820;

    public string Key => $"{Host.ToLowerInvariant()}:{Port}";

    /// <summary>ws://host:port/ (IPv6 literals are bracketed).</summary>
    public Uri WebSocketUri => new($"ws://{FormatHost(Host)}:{Port.ToString(CultureInfo.InvariantCulture)}/");

    public bool SameEndpoint(string host, int port) =>
        port == Port && string.Equals(host, Host, StringComparison.OrdinalIgnoreCase);

    public static string FormatHost(string host) =>
        host.Contains(':') && !host.StartsWith('[') ? $"[{host}]" : host;

    public override string ToString() =>
        string.IsNullOrEmpty(Name) ? $"{Host}:{Port}" : $"{Name} — {Host}:{Port}";

    /// <summary>
    /// Parses user input like "192.168.1.42:57820", "my-mac.tailnet.ts.net", "[fe80::1]:57820", "ws://host:port/".
    /// Port defaults to <see cref="DefaultPort"/>.
    /// </summary>
    public static bool TryParseHostPort(string? input, out string host, out int port)
    {
        host = string.Empty;
        port = DefaultPort;
        if (string.IsNullOrWhiteSpace(input)) return false;

        string s = input.Trim();
        if (s.StartsWith("ws://", StringComparison.OrdinalIgnoreCase)) s = s.Substring(5);
        s = s.TrimEnd('/');
        if (s.Length == 0 || s.Contains('/') || s.Any(char.IsWhiteSpace)) return false;

        string? portText = null;
        if (s.StartsWith('['))
        {
            int close = s.IndexOf(']');
            if (close < 0) return false;
            host = s.Substring(1, close - 1);
            string rest = s.Substring(close + 1);
            if (rest.Length > 0)
            {
                if (!rest.StartsWith(':')) return false;
                portText = rest.Substring(1);
            }
        }
        else
        {
            int first = s.IndexOf(':');
            int last = s.LastIndexOf(':');
            if (first >= 0 && first == last)
            {
                host = s.Substring(0, first);
                portText = s.Substring(first + 1);
            }
            else
            {
                host = s; // plain host, or bare IPv6 literal without port
            }
        }

        if (host.Length == 0) return false;
        if (portText is not null)
        {
            if (!int.TryParse(portText, NumberStyles.None, CultureInfo.InvariantCulture, out port) || port is < 1 or > 65535)
                return false;
        }
        return true;
    }
}
