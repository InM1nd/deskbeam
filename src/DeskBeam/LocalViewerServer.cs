using System.Net;
using System.Net.Sockets;
using System.Text;

namespace DeskBeam;

/// <summary>
/// Serves the embedded viewer page on http://127.0.0.1:&lt;random port&gt;/.
/// Why not a WebView2 virtual host (https://…)? http://127.0.0.1 is a *secure context* (WebCodecs VideoDecoder
/// works) and, being plain http, its ws://&lt;mac-ip&gt; connection is never blocked as mixed content.
/// </summary>
internal sealed class LocalViewerServer : IDisposable
{
    private readonly TcpListener _listener = new(IPAddress.Loopback, 0);
    private readonly CancellationTokenSource _cts = new();
    private readonly byte[] _page;

    public LocalViewerServer()
    {
        using var stream = typeof(LocalViewerServer).Assembly.GetManifestResourceStream("DeskBeam.index.html")
            ?? throw new InvalidOperationException("Embedded resource DeskBeam.index.html is missing.");
        using var ms = new MemoryStream();
        stream.CopyTo(ms);
        _page = ms.ToArray();

        _listener.Start();
        Port = ((IPEndPoint)_listener.LocalEndpoint).Port;
        _ = AcceptLoopAsync(_cts.Token);
    }

    public int Port { get; }

    public string Origin => $"http://127.0.0.1:{Port}";

    /// <summary>Viewer URL; parameters are URL-encoded query values. screen = physical pixels of the viewer monitor.</summary>
    public string BuildViewerUrl(StreamStartInfo info, bool fullscreen, bool swapCtrl, Size screen) =>
        $"{Origin}/?ws={Uri.EscapeDataString(info.VideoUri.ToString())}" +
        $"&token={Uri.EscapeDataString(info.SessionToken)}" +
        $"&name={Uri.EscapeDataString(info.MacName)}" +
        $"&mode={Uri.EscapeDataString(info.Mode)}" +
        $"&audio={(info.Audio ? "1" : "0")}" +
        $"&control={(info.Control ? "1" : "0")}" +
        $"&swapCtrl={(swapCtrl ? "1" : "0")}" +
        $"&sw={screen.Width}&sh={screen.Height}" +
        $"&fs={(fullscreen ? "1" : "0")}";

    private async Task AcceptLoopAsync(CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            TcpClient client;
            try
            {
                client = await _listener.AcceptTcpClientAsync(ct).ConfigureAwait(false);
            }
            catch (Exception)
            {
                return; // listener stopped
            }
            _ = HandleAsync(client, ct);
        }
    }

    private async Task HandleAsync(TcpClient client, CancellationToken ct)
    {
        using (client)
        {
            try
            {
                using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
                timeout.CancelAfter(TimeSpan.FromSeconds(10));
                NetworkStream stream = client.GetStream();

                string? path = await ReadRequestPathAsync(stream, timeout.Token).ConfigureAwait(false);
                if (path is null) return;

                int q = path.IndexOf('?');
                if (q >= 0) path = path.Substring(0, q);

                if (path is "/" or "/index.html")
                    await WriteAsync(stream, "200 OK", "text/html; charset=utf-8", _page, timeout.Token).ConfigureAwait(false);
                else if (path == "/favicon.ico")
                    await WriteAsync(stream, "204 No Content", "image/x-icon", Array.Empty<byte>(), timeout.Token).ConfigureAwait(false);
                else
                    await WriteAsync(stream, "404 Not Found", "text/plain; charset=utf-8", Encoding.UTF8.GetBytes("Not found"), timeout.Token).ConfigureAwait(false);
            }
            catch (Exception)
            {
                // Client went away / timeout: nothing to do.
            }
        }
    }

    /// <summary>Reads the request head (max 16 KB) and returns the path of a GET request.</summary>
    private static async Task<string?> ReadRequestPathAsync(NetworkStream stream, CancellationToken ct)
    {
        var buffer = new byte[16 * 1024];
        int total = 0;
        while (total < buffer.Length)
        {
            int n = await stream.ReadAsync(buffer.AsMemory(total), ct).ConfigureAwait(false);
            if (n == 0) return null;
            total += n;
            string head = Encoding.ASCII.GetString(buffer, 0, total);
            if (!head.Contains("\r\n\r\n")) continue;

            string[] requestLine = head.Substring(0, head.IndexOf("\r\n", StringComparison.Ordinal)).Split(' ');
            if (requestLine.Length < 2 || (requestLine[0] != "GET" && requestLine[0] != "HEAD")) return null;
            return requestLine[1];
        }
        return null;
    }

    private static async Task WriteAsync(NetworkStream stream, string status, string contentType, byte[] body, CancellationToken ct)
    {
        string header =
            $"HTTP/1.1 {status}\r\n" +
            $"Content-Type: {contentType}\r\n" +
            $"Content-Length: {body.Length}\r\n" +
            "Cache-Control: no-store\r\n" +
            "X-Content-Type-Options: nosniff\r\n" +
            "Connection: close\r\n\r\n";
        await stream.WriteAsync(Encoding.ASCII.GetBytes(header), ct).ConfigureAwait(false);
        if (body.Length > 0) await stream.WriteAsync(body, ct).ConfigureAwait(false);
        await stream.FlushAsync(ct).ConfigureAwait(false);
    }

    public void Dispose()
    {
        _cts.Cancel();
        try { _listener.Stop(); }
        catch (Exception) { }
    }
}
