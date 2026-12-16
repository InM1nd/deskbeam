using System.Security.Cryptography;

namespace DeskBeam.Core;

/// <summary>Parses SHA256SUMS.txt (`&lt;hex&gt;  &lt;file&gt;` or `&lt;hex&gt; *&lt;file&gt;`, LF or CRLF).</summary>
public static class Sha256Sums
{
    public static Dictionary<string, string> Parse(string text)
    {
        var result = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (string rawLine in text.Split('\n'))
        {
            string line = rawLine.Trim().TrimStart('﻿');
            if (line.Length == 0 || line.StartsWith('#')) continue;

            int space = line.IndexOfAny(new[] { ' ', '\t' });
            if (space != 64) continue;

            string hash = line.Substring(0, 64).ToLowerInvariant();
            if (!HmacAuth.IsHex64(hash)) continue;

            string file = line.Substring(space).Trim();
            if (file.StartsWith('*')) file = file.Substring(1);
            file = file.Replace('\\', '/');
            int slash = file.LastIndexOf('/');
            if (slash >= 0) file = file.Substring(slash + 1);
            if (file.Length > 0) result[file] = hash;
        }
        return result;
    }

    public static string? Find(string sumsText, string fileName) =>
        Parse(sumsText).TryGetValue(fileName, out var hash) ? hash : null;

    public static string ComputeHex(Stream stream) =>
        Convert.ToHexString(SHA256.HashData(stream)).ToLowerInvariant();

    public static string ComputeFileHex(string path)
    {
        using var fs = File.OpenRead(path);
        return ComputeHex(fs);
    }
}
