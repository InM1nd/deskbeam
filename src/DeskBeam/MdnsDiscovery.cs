using System.Net;
using System.Net.Sockets;
using DeskBeam.Core;
using Zeroconf;

namespace DeskBeam;

/// <summary>
/// Finds Mac senders via Bonjour (_deskbeam._tcp.local., TXT v=1 / name / id) and merges in
/// manual-host and last-known endpoints, so connecting still works where mDNS is blocked
/// (public Wi-Fi, Tailscale). <see cref="ControlClient"/> drives the polling: it scans every 5 s
/// while disconnected and not at all while connected.
/// </summary>
internal sealed class MdnsDiscovery
{
    private readonly ConfigStore _store;

    public MdnsDiscovery(ConfigStore store) => _store = store;

    /// <summary>Macs seen by the most recent mDNS scan.</summary>
    public IReadOnlyList<MacEndpoint> LastDiscovered { get; private set; } = Array.Empty<MacEndpoint>();

    public async Task<IReadOnlyList<MacEndpoint>> ScanAsync(CancellationToken ct)
    {
        var found = new List<MacEndpoint>();
        try
        {
            IReadOnlyList<IZeroconfHost> hosts = await ZeroconfResolver.ResolveAsync(
                Protocol.ServiceType,
                scanTime: TimeSpan.FromSeconds(2),
                retries: 1,
                retryDelayMilliseconds: 500,
                cancellationToken: ct).ConfigureAwait(false);

            foreach (var host in hosts)
            {
                string? ip = PickAddress(host);
                if (ip is null) continue;

                foreach (var service in host.Services.Values)
                {
                    var txt = MergeTxt(service.Properties);
                    // Protocol v1 TXT: v=1, name=<Mac name>, id=<12-hex device id>
                    if (!txt.TryGetValue("v", out var v) || v != "1") continue;
                    if (service.Port <= 0) continue;

                    txt.TryGetValue("id", out var id);
                    string name = txt.TryGetValue("name", out var n) && !string.IsNullOrWhiteSpace(n) ? n : host.DisplayName;
                    found.Add(new MacEndpoint(ip, service.Port, string.IsNullOrEmpty(id) ? null : id.ToLowerInvariant(), name, "mdns"));
                }
            }
        }
        catch (OperationCanceledException) when (ct.IsCancellationRequested)
        {
            throw;
        }
        catch (Exception)
        {
            // mDNS can fail on locked-down networks (no multicast, firewall). Manual/last endpoints still work.
        }

        var distinct = found.GroupBy(e => e.Key).Select(g => g.First()).ToList();
        LastDiscovered = distinct;
        return distinct;
    }

    /// <summary>mDNS results, then manual host, then last-known endpoints of paired Macs (deduplicated).</summary>
    public async Task<IReadOnlyList<MacEndpoint>> GetCandidatesAsync(CancellationToken ct)
    {
        var list = new List<MacEndpoint>(await ScanAsync(ct).ConfigureAwait(false));

        if (MacEndpoint.TryParseHostPort(_store.Config.ManualHost, out var host, out var port))
            list.Add(new MacEndpoint(host, port, null, null, "manual"));

        foreach (var mac in _store.SnapshotPairedMacs())
        {
            if (!string.IsNullOrEmpty(mac.LastHost) && mac.LastPort > 0)
                list.Add(new MacEndpoint(mac.LastHost, mac.LastPort, mac.DeviceId, mac.DeviceName, "last"));
        }

        return list.GroupBy(e => e.Key).Select(g => g.First()).ToList();
    }

    private static string? PickAddress(IZeroconfHost host)
    {
        var all = (host.IPAddresses ?? Array.Empty<string>()).Append(host.IPAddress).Where(a => !string.IsNullOrEmpty(a)).ToList();
        // Prefer IPv4 (link-local IPv6 needs a scope id that WebSocket URLs can't carry).
        foreach (var a in all)
        {
            if (IPAddress.TryParse(a, out var ip) && ip.AddressFamily == AddressFamily.InterNetwork) return a;
        }
        foreach (var a in all)
        {
            if (IPAddress.TryParse(a, out var ip) && !ip.IsIPv6LinkLocal) return a;
        }
        return null;
    }

    private static Dictionary<string, string> MergeTxt(IReadOnlyList<IReadOnlyDictionary<string, string>>? sets)
    {
        var merged = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        if (sets is null) return merged;
        foreach (var set in sets)
        {
            foreach (var kv in set) merged[kv.Key] = kv.Value;
        }
        return merged;
    }
}
