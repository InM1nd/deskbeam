using System.Globalization;
using System.Reflection;

namespace DeskBeam.Core;

/// <summary>Minimal SemVer 2.0 value: MAJOR.MINOR.PATCH[-prerelease][+build]. Leading "v" is accepted.</summary>
public sealed class AppVersion : IComparable<AppVersion>, IEquatable<AppVersion>
{
    public int Major { get; }
    public int Minor { get; }
    public int Patch { get; }
    public string? PreRelease { get; }

    public AppVersion(int major, int minor, int patch, string? preRelease = null)
    {
        Major = major;
        Minor = minor;
        Patch = patch;
        PreRelease = string.IsNullOrEmpty(preRelease) ? null : preRelease;
    }

    private static AppVersion? _current;

    /// <summary>Version of the running app, from the entry assembly's informational version ("0.1.0+sha" → 0.1.0).</summary>
    public static AppVersion Current => _current ??= FromAssembly(Assembly.GetEntryAssembly() ?? typeof(AppVersion).Assembly);

    public static AppVersion FromAssembly(Assembly assembly)
    {
        string? info = assembly.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion;
        if (TryParse(info, out var v)) return v;
        if (TryParse(assembly.GetName().Version?.ToString(), out v)) return v;
        return new AppVersion(0, 0, 0);
    }

    public static AppVersion Parse(string value) =>
        TryParse(value, out var v) ? v : throw new FormatException($"Invalid version: '{value}'");

    public static bool TryParse(string? value, out AppVersion version)
    {
        version = new AppVersion(0, 0, 0);
        if (string.IsNullOrWhiteSpace(value)) return false;

        string s = value.Trim();
        if (s.StartsWith('v') || s.StartsWith('V')) s = s.Substring(1);

        int plus = s.IndexOf('+');
        if (plus >= 0) s = s.Substring(0, plus);

        string? pre = null;
        int dash = s.IndexOf('-');
        if (dash >= 0)
        {
            pre = s.Substring(dash + 1);
            s = s.Substring(0, dash);
            if (pre.Length == 0) return false;
        }

        string[] parts = s.Split('.');
        // Accept 1-4 numeric parts (4th part of System.Version style "0.1.0.0" is ignored).
        if (parts.Length is < 1 or > 4) return false;

        var numbers = new int[3];
        for (int i = 0; i < parts.Length; i++)
        {
            if (!int.TryParse(parts[i], NumberStyles.None, CultureInfo.InvariantCulture, out int n)) return false;
            if (i < 3) numbers[i] = n;
        }

        version = new AppVersion(numbers[0], numbers[1], numbers[2], pre);
        return true;
    }

    public int CompareTo(AppVersion? other)
    {
        if (other is null) return 1;
        int c = Major.CompareTo(other.Major);
        if (c != 0) return c;
        c = Minor.CompareTo(other.Minor);
        if (c != 0) return c;
        c = Patch.CompareTo(other.Patch);
        if (c != 0) return c;
        return ComparePreRelease(PreRelease, other.PreRelease);
    }

    // SemVer §11: a release ranks above any pre-release; identifiers compare numerically or ordinally.
    private static int ComparePreRelease(string? a, string? b)
    {
        if (a is null && b is null) return 0;
        if (a is null) return 1;
        if (b is null) return -1;

        string[] x = a.Split('.');
        string[] y = b.Split('.');
        for (int i = 0; i < Math.Min(x.Length, y.Length); i++)
        {
            bool xNum = long.TryParse(x[i], NumberStyles.None, CultureInfo.InvariantCulture, out long xn);
            bool yNum = long.TryParse(y[i], NumberStyles.None, CultureInfo.InvariantCulture, out long yn);
            int c = (xNum, yNum) switch
            {
                (true, true) => xn.CompareTo(yn),
                (true, false) => -1,
                (false, true) => 1,
                _ => string.CompareOrdinal(x[i], y[i]),
            };
            if (c != 0) return Math.Sign(c);
        }
        return x.Length.CompareTo(y.Length);
    }

    public bool Equals(AppVersion? other) => CompareTo(other) == 0;
    public override bool Equals(object? obj) => obj is AppVersion v && Equals(v);
    public override int GetHashCode() => HashCode.Combine(Major, Minor, Patch, PreRelease);

    public static bool operator >(AppVersion a, AppVersion b) => a.CompareTo(b) > 0;
    public static bool operator <(AppVersion a, AppVersion b) => a.CompareTo(b) < 0;
    public static bool operator >=(AppVersion a, AppVersion b) => a.CompareTo(b) >= 0;
    public static bool operator <=(AppVersion a, AppVersion b) => a.CompareTo(b) <= 0;

    public override string ToString() =>
        PreRelease is null ? $"{Major}.{Minor}.{Patch}" : $"{Major}.{Minor}.{Patch}-{PreRelease}";
}
