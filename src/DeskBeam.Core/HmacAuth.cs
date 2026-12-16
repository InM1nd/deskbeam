using System.Security.Cryptography;
using System.Text;

namespace DeskBeam.Core;

/// <summary>Protocol v1 §2.3: hmac = HMAC-SHA256(key = UTF8(sharedSecret), message = UTF8(nonce)), lowercase hex.</summary>
public static class HmacAuth
{
    public static string ComputeHex(string sharedSecret, string nonce)
    {
        // The key is the UTF-8 bytes of the 64-char hex string itself, NOT the hex-decoded bytes.
        byte[] hash = HMACSHA256.HashData(Encoding.UTF8.GetBytes(sharedSecret), Encoding.UTF8.GetBytes(nonce));
        return Convert.ToHexString(hash).ToLowerInvariant();
    }

    /// <summary>True for a 64-char lowercase hex string (sharedSecret / nonce / hmac format).</summary>
    public static bool IsHex64(string? value)
    {
        if (value is null || value.Length != 64) return false;
        foreach (char c in value)
        {
            if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'))) return false;
        }
        return true;
    }
}
