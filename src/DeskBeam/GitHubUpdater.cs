using System.Diagnostics;
using System.Net;
using System.Net.Http.Headers;
using System.Text;
using System.Text.Json;
using DeskBeam.Core;

namespace DeskBeam;

/// <summary>
/// Self-update from GitHub Releases: finds DeskBeam-win-x64.exe + SHA256SUMS.txt in the latest release,
/// downloads to %TEMP%, verifies the SHA-256, then swaps the running exe via a detached cmd script.
/// </summary>
internal sealed class GitHubUpdater : IDisposable
{
    private const string LatestReleaseUrl = "https://api.github.com/repos/InM1nd/deskbeam/releases/latest";
    private const string ExeAssetName = "DeskBeam-win-x64.exe";
    private const string SumsAssetName = "SHA256SUMS.txt";

    private readonly HttpClient _http;

    public sealed record UpdateInfo(AppVersion Version, string Tag, string ExeUrl, string SumsUrl, string PageUrl);

    public GitHubUpdater()
    {
        _http = new HttpClient { Timeout = TimeSpan.FromMinutes(5) };
        _http.DefaultRequestHeaders.UserAgent.Add(new ProductInfoHeaderValue("DeskBeam", AppVersion.Current.ToString()));
    }

    /// <summary>Returns the newer release, or null if up to date / no release published yet.</summary>
    public async Task<UpdateInfo?> CheckAsync(CancellationToken ct)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, LatestReleaseUrl);
        request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/vnd.github+json"));
        request.Headers.Add("X-GitHub-Api-Version", "2022-11-28");

        using var response = await _http.SendAsync(request, ct).ConfigureAwait(false);
        if (response.StatusCode == HttpStatusCode.NotFound) return null; // no releases yet
        if (response.StatusCode == HttpStatusCode.Forbidden || (int)response.StatusCode == 429)
            throw new InvalidOperationException("GitHub API rate limit reached. Please try again later.");
        response.EnsureSuccessStatusCode();

        string json = await response.Content.ReadAsStringAsync(ct).ConfigureAwait(false);
        using var doc = JsonDocument.Parse(json);
        var root = doc.RootElement;

        string tag = root.TryGetProperty("tag_name", out var t) ? t.GetString() ?? "" : "";
        if (!AppVersion.TryParse(tag, out var latest) || latest <= AppVersion.Current) return null;

        string? exeUrl = null, sumsUrl = null;
        if (root.TryGetProperty("assets", out var assets) && assets.ValueKind == JsonValueKind.Array)
        {
            foreach (var asset in assets.EnumerateArray())
            {
                string? name = asset.TryGetProperty("name", out var n) ? n.GetString() : null;
                string? url = asset.TryGetProperty("browser_download_url", out var u) ? u.GetString() : null;
                if (url is null) continue;
                if (string.Equals(name, ExeAssetName, StringComparison.OrdinalIgnoreCase)) exeUrl = url;
                else if (string.Equals(name, SumsAssetName, StringComparison.OrdinalIgnoreCase)) sumsUrl = url;
            }
        }

        if (exeUrl is null || sumsUrl is null) return null; // release without the Windows build (yet)

        string page = root.TryGetProperty("html_url", out var h) ? h.GetString() ?? "" : "";
        return new UpdateInfo(latest, tag, exeUrl, sumsUrl, page);
    }

    /// <summary>Downloads the new exe to %TEMP%\DeskBeam-update-&lt;ver&gt;.exe and verifies it against SHA256SUMS.txt.</summary>
    public async Task<string> DownloadAndVerifyAsync(UpdateInfo update, CancellationToken ct)
    {
        string sums = await _http.GetStringAsync(update.SumsUrl, ct).ConfigureAwait(false);
        string expected = Sha256Sums.Find(sums, ExeAssetName)
            ?? throw new InvalidDataException($"{SumsAssetName} does not list {ExeAssetName}.");

        string target = Path.Combine(Path.GetTempPath(), $"DeskBeam-update-{update.Version}.exe");
        string partial = target + ".part";

        using (var response = await _http.GetAsync(update.ExeUrl, HttpCompletionOption.ResponseHeadersRead, ct).ConfigureAwait(false))
        {
            response.EnsureSuccessStatusCode();
            await using var source = await response.Content.ReadAsStreamAsync(ct).ConfigureAwait(false);
            await using var file = new FileStream(partial, FileMode.Create, FileAccess.Write, FileShare.None);
            await source.CopyToAsync(file, ct).ConfigureAwait(false);
        }

        string actual = Sha256Sums.ComputeFileHex(partial);
        if (!string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase))
        {
            TryDelete(partial);
            throw new InvalidDataException($"Checksum mismatch for the downloaded update (expected {expected}, got {actual}). The update was discarded.");
        }

        File.Move(partial, target, overwrite: true);
        return target;
    }

    /// <summary>
    /// Starts a detached cmd script that waits for this process to exit, moves the current exe to .old,
    /// moves the new exe into place (rolling back on failure), deletes .old and relaunches.
    /// The caller must exit the application right after this returns.
    /// </summary>
    public static void LaunchSwap(string newExePath)
    {
        string current = Environment.ProcessPath ?? throw new InvalidOperationException("Cannot determine the running executable.");
        if (string.Equals(Path.GetFileNameWithoutExtension(current), "dotnet", StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("Self-update only works for the published DeskBeam executable.");

        int pid = Environment.ProcessId;
        string script = Path.Combine(Path.GetTempPath(), $"DeskBeam-update-{pid}.cmd");

        // UTF-8 + chcp 65001 so paths with non-ASCII user names (e.g. Cyrillic) survive.
        var sb = new StringBuilder();
        sb.AppendLine("@echo off");
        sb.AppendLine("chcp 65001 >NUL");
        sb.AppendLine("setlocal");
        sb.AppendLine($"set \"PID={pid}\"");
        sb.AppendLine($"set \"TARGET={current}\"");
        sb.AppendLine($"set \"NEW={newExePath}\"");
        sb.AppendLine("set /a TRIES=0");
        sb.AppendLine(":wait");
        sb.AppendLine("tasklist /FI \"PID eq %PID%\" /NH 2>NUL | find \"%PID%\" >NUL");
        sb.AppendLine("if errorlevel 1 goto swap");
        sb.AppendLine("set /a TRIES+=1");
        sb.AppendLine("if %TRIES% GEQ 60 goto fail");
        sb.AppendLine("ping -n 2 127.0.0.1 >NUL");
        sb.AppendLine("goto wait");
        sb.AppendLine(":swap");
        sb.AppendLine("ping -n 2 127.0.0.1 >NUL");
        sb.AppendLine("move /Y \"%TARGET%\" \"%TARGET%.old\" >NUL || goto fail");
        sb.AppendLine("move /Y \"%NEW%\" \"%TARGET%\" >NUL || goto rollback");
        sb.AppendLine("del /F /Q \"%TARGET%.old\" >NUL 2>&1");
        sb.AppendLine("start \"\" \"%TARGET%\"");
        sb.AppendLine("goto cleanup");
        sb.AppendLine(":rollback");
        sb.AppendLine("move /Y \"%TARGET%.old\" \"%TARGET%\" >NUL");
        sb.AppendLine(":fail");
        sb.AppendLine("start \"\" \"%TARGET%\"");
        sb.AppendLine(":cleanup");
        sb.AppendLine("(goto) 2>NUL & del \"%~f0\"");

        File.WriteAllText(script, sb.ToString().Replace("\r\n", "\n").Replace("\n", "\r\n"), new UTF8Encoding(false));

        var psi = new ProcessStartInfo
        {
            FileName = Path.Combine(Environment.SystemDirectory, "cmd.exe"),
            Arguments = $"/c \"\"{script}\"\"",
            UseShellExecute = false,
            CreateNoWindow = true,
            WindowStyle = ProcessWindowStyle.Hidden,
            WorkingDirectory = Path.GetTempPath(),
        };
        Process.Start(psi);
    }

    private static void TryDelete(string path)
    {
        try { File.Delete(path); }
        catch (Exception) { }
    }

    public void Dispose() => _http.Dispose();
}
