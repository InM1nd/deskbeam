using System.Text;
using System.Text.Json;
using DeskBeam.Core;

namespace DeskBeam.Tests;

public class HmacAuthTests
{
    [Fact]
    public void Rfc_style_vector()
    {
        Assert.Equal(
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8",
            HmacAuth.ComputeHex("key", "The quick brown fox jumps over the lazy dog"));
    }

    [Fact]
    public void Key_is_utf8_of_hex_secret_not_decoded_bytes()
    {
        // Vector from: printf %s "$nonce" | openssl dgst -sha256 -hmac "$secret"
        const string secret = "3f1c5e7a9b2d4f6081a3c5e7092b4d6f8a1c3e5079b2d4f6a8c1e3507b9d2f46";
        const string nonce = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        string hmac = HmacAuth.ComputeHex(secret, nonce);
        Assert.Equal("e3a0275ca5cd5bd86bcac4041c3585c29aefe8dfd46b03cd0331c46fb7fcfa21", hmac);
        Assert.True(HmacAuth.IsHex64(hmac));
    }

    [Theory]
    [InlineData(null, false)]
    [InlineData("abc", false)]
    [InlineData("E3A0275CA5CD5BD86BCAC4041C3585C29AEFE8DFD46B03CD0331C46FB7FCFA21", false)]
    [InlineData("e3a0275ca5cd5bd86bcac4041c3585c29aefe8dfd46b03cd0331c46fb7fcfa21", true)]
    public void IsHex64(string? value, bool expected) => Assert.Equal(expected, HmacAuth.IsHex64(value));
}

public class VideoFrameHeaderTests
{
    [Fact]
    public void Parses_big_endian_header_and_payload()
    {
        byte[] msg =
        {
            0x01,                                           // flags: keyframe
            0x00, 0x00, 0x01, 0x8B, 0xCF, 0xE5, 0x68, 0x00, // timestamp 1_700_000_000_000 µs
            0x00, 0x00, 0x01, 0x02,                         // seq 258
            0x00, 0x00, 0x00, 0x01, 0x67,                   // Annex B payload
        };

        Assert.True(VideoFrameHeader.TryParse(msg, out var h));
        Assert.True(h.IsKeyframe);
        Assert.Equal(1_700_000_000_000UL, h.TimestampUs);
        Assert.Equal(258u, h.Sequence);
        Assert.Equal(new byte[] { 0, 0, 0, 1, 0x67 }, VideoFrameHeader.Payload(msg).ToArray());
    }

    [Fact]
    public void Delta_frame_and_max_values()
    {
        byte[] msg = new byte[13];
        msg[0] = 0x02; // bit 0 clear → delta
        for (int i = 1; i < 13; i++) msg[i] = 0xFF;
        Assert.True(VideoFrameHeader.TryParse(msg, out var h));
        Assert.False(h.IsKeyframe);
        Assert.Equal(ulong.MaxValue, h.TimestampUs);
        Assert.Equal(uint.MaxValue, h.Sequence);
        Assert.True(VideoFrameHeader.Payload(msg).IsEmpty);
    }

    [Fact]
    public void Rejects_short_message() => Assert.False(VideoFrameHeader.TryParse(new byte[12], out _));

    [Fact]
    public void Rejects_audio_packet()
    {
        byte[] msg = new byte[20];
        msg[0] = 0x80;
        Assert.False(VideoFrameHeader.IsVideo(msg));
        Assert.False(VideoFrameHeader.TryParse(msg, out _));
    }
}

public class AudioFrameHeaderTests
{
    [Fact]
    public void Parses_big_endian_header_and_pcm_payload()
    {
        byte[] msg =
        {
            0x80,                                           // audio marker
            0x00, 0x00, 0x01, 0x8B, 0xCF, 0xE5, 0x68, 0x00, // timestamp 1_700_000_000_000 µs
            0xBB, 0x80,                                     // 48000 Hz
            0x02,                                           // stereo
            0x01,                                           // Int16LE
            0x01, 0x00, 0xFF, 0xFF,                         // L0 = 1, R0 = -1
        };

        Assert.True(AudioFrameHeader.IsAudio(msg));
        Assert.False(VideoFrameHeader.IsVideo(msg));
        Assert.True(AudioFrameHeader.TryParse(msg, out var h));
        Assert.Equal(1_700_000_000_000UL, h.TimestampUs);
        Assert.Equal((ushort)48000, h.SampleRate);
        Assert.Equal((byte)2, h.Channels);
        Assert.Equal(AudioFrameHeader.FormatInt16Le, h.Format);
        Assert.True(h.IsInt16Le);

        byte[] pcm = AudioFrameHeader.Payload(msg).ToArray();
        Assert.Equal(new byte[] { 0x01, 0x00, 0xFF, 0xFF }, pcm);
        Assert.Equal((short)1, System.Buffers.Binary.BinaryPrimitives.ReadInt16LittleEndian(pcm.AsSpan(0, 2)));
        Assert.Equal((short)-1, System.Buffers.Binary.BinaryPrimitives.ReadInt16LittleEndian(pcm.AsSpan(2, 2)));
    }

    [Fact]
    public void Header_only_has_empty_payload()
    {
        byte[] msg = new byte[13];
        msg[0] = 0x80;
        msg[9] = 0xAC; msg[10] = 0x44; // 44100 Hz
        msg[11] = 1;
        msg[12] = 1;
        Assert.True(AudioFrameHeader.TryParse(msg, out var h));
        Assert.Equal((ushort)44100, h.SampleRate);
        Assert.Equal((byte)1, h.Channels);
        Assert.True(AudioFrameHeader.Payload(msg).IsEmpty);
    }

    [Theory]
    [InlineData(0x00)] // video delta
    [InlineData(0x01)] // video keyframe
    [InlineData(0x81)] // unknown packet kind: not audio either
    public void Rejects_non_audio(int first)
    {
        byte[] msg = new byte[16];
        msg[0] = (byte)first;
        Assert.False(AudioFrameHeader.TryParse(msg, out _));
    }

    [Fact]
    public void Rejects_short_message()
    {
        byte[] msg = new byte[12];
        msg[0] = 0x80;
        Assert.False(AudioFrameHeader.TryParse(msg, out _));
    }
}

public class AppVersionTests
{
    [Theory]
    [InlineData("0.1.0", 0, 1, 0, null)]
    [InlineData("v1.2.3", 1, 2, 3, null)]
    [InlineData("1.2.3+abcdef0", 1, 2, 3, null)]
    [InlineData("V2.0.0-beta.1+sha", 2, 0, 0, "beta.1")]
    [InlineData("0.1.0.0", 0, 1, 0, null)]
    [InlineData("3", 3, 0, 0, null)]
    public void Parses(string input, int major, int minor, int patch, string? pre)
    {
        var v = AppVersion.Parse(input);
        Assert.Equal((major, minor, patch, pre), (v.Major, v.Minor, v.Patch, v.PreRelease));
    }

    [Theory]
    [InlineData("")]
    [InlineData("latest")]
    [InlineData("1.x.0")]
    [InlineData("1.2.3-")]
    public void Rejects(string input) => Assert.False(AppVersion.TryParse(input, out _));

    [Theory]
    [InlineData("0.1.0", "0.1.1")]
    [InlineData("0.1.9", "0.2.0")]
    [InlineData("0.9.0", "1.0.0")]
    [InlineData("1.0.0-alpha", "1.0.0")]
    [InlineData("1.0.0-alpha", "1.0.0-alpha.1")]
    [InlineData("1.0.0-alpha.1", "1.0.0-beta")]
    [InlineData("1.0.0-beta.2", "1.0.0-beta.11")]
    [InlineData("1.0.0-rc.1", "1.0.0")]
    [InlineData("0.1.0+aaa", "v0.1.1+bbb")]
    public void Orders(string lower, string higher)
    {
        Assert.True(AppVersion.Parse(lower) < AppVersion.Parse(higher));
        Assert.True(AppVersion.Parse(higher) > AppVersion.Parse(lower));
    }

    [Fact]
    public void Build_metadata_is_ignored_for_equality() =>
        Assert.Equal(AppVersion.Parse("v0.1.0"), AppVersion.Parse("0.1.0+deadbeef"));
}

public class Sha256SumsTests
{
    private const string Hello = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    [Fact]
    public void Parses_gnu_binary_and_crlf_formats()
    {
        string text =
            "﻿" + Hello.ToUpperInvariant() + "  DeskBeam-win-x64.exe\r\n" +
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa *dist/Other.zip\r\n" +
            "# comment\r\n" +
            "garbage line\r\n";

        var sums = Sha256Sums.Parse(text);
        Assert.Equal(2, sums.Count);
        Assert.Equal(Hello, sums["deskbeam-win-x64.exe"]);
        Assert.Equal(new string('a', 64), Sha256Sums.Find(text, "Other.zip"));
        Assert.Null(Sha256Sums.Find(text, "missing.exe"));
    }

    [Fact]
    public void Computes_lowercase_hex()
    {
        using var ms = new MemoryStream(Encoding.ASCII.GetBytes("hello"));
        Assert.Equal(Hello, Sha256Sums.ComputeHex(ms));
    }
}

public class MacEndpointTests
{
    [Theory]
    [InlineData("192.168.1.42:57820", "192.168.1.42", 57820)]
    [InlineData("192.168.1.42", "192.168.1.42", 57820)]
    [InlineData("  my-mac.tailnet.ts.net:6000 ", "my-mac.tailnet.ts.net", 6000)]
    [InlineData("ws://10.0.0.5:1234/", "10.0.0.5", 1234)]
    [InlineData("[fe80::1]:4000", "fe80::1", 4000)]
    [InlineData("[fe80::1]", "fe80::1", 57820)]
    [InlineData("fe80::1", "fe80::1", 57820)]
    public void Parses(string input, string host, int port)
    {
        Assert.True(MacEndpoint.TryParseHostPort(input, out var h, out var p));
        Assert.Equal(host, h);
        Assert.Equal(port, p);
    }

    [Theory]
    [InlineData((string)null)]
    [InlineData("")]
    [InlineData(":5000")]
    [InlineData("host:0")]
    [InlineData("host:70000")]
    [InlineData("host:abc")]
    [InlineData("http://host/path")]
    [InlineData("my mac")]
    public void Rejects(string? input) => Assert.False(MacEndpoint.TryParseHostPort(input, out _, out _));

    [Fact]
    public void Builds_websocket_uri()
    {
        Assert.Equal("ws://192.168.1.42:57820/", new MacEndpoint("192.168.1.42", 57820, null, null, "t").WebSocketUri.ToString());
        Assert.Equal("ws://[fe80::1]:4000/", new MacEndpoint("fe80::1", 4000, null, null, "t").WebSocketUri.ToString());
    }
}

public class ProtocolTests
{
    private static JsonElement Json(string s) => JsonDocument.Parse(s).RootElement;

    [Fact]
    public void Hello_control_has_exact_wire_fields()
    {
        var e = Json(Protocol.HelloControl("cid", "DESKTOP-1", "0.1.0", 2560, 1440, 1.25));
        Assert.Equal("hello", e.GetProperty("type").GetString());
        Assert.Equal("control", e.GetProperty("role").GetString());
        Assert.Equal("cid", e.GetProperty("clientId").GetString());
        Assert.Equal("DESKTOP-1", e.GetProperty("clientName").GetString());
        Assert.Equal("0.1.0", e.GetProperty("version").GetString());
        Assert.Equal(2560, e.GetProperty("screenWidth").GetInt32());
        Assert.Equal(1440, e.GetProperty("screenHeight").GetInt32());
        Assert.Equal(1.25, e.GetProperty("devicePixelRatio").GetDouble());
        Assert.Equal(8, e.EnumerateObject().Count());
    }

    [Fact]
    public void Auth_pair_ping_display_info_viewer_closed()
    {
        var auth = Json(Protocol.Auth("h", "cid", "PC"));
        Assert.Equal(("auth", "h", "cid", "PC"),
            (auth.GetProperty("type").GetString(), auth.GetProperty("hmac").GetString(),
             auth.GetProperty("clientId").GetString(), auth.GetProperty("clientName").GetString()));

        var pair = Json(Protocol.Pair("482913", "cid", "PC"));
        Assert.Equal("pair", pair.GetProperty("type").GetString());
        Assert.Equal("482913", pair.GetProperty("code").GetString());

        var ping = Json(Protocol.Ping(1700000000000));
        Assert.Equal("ping", ping.GetProperty("type").GetString());
        Assert.Equal(1700000000000, ping.GetProperty("ts").GetInt64());

        var di = Json(Protocol.DisplayInfo(1920, 1080, 1.0));
        Assert.Equal("display_info", di.GetProperty("type").GetString());
        Assert.Equal(1920, di.GetProperty("width").GetInt32());
        Assert.Equal(1080, di.GetProperty("height").GetInt32());
        Assert.Equal(1.0, di.GetProperty("devicePixelRatio").GetDouble());

        Assert.Equal("viewer_closed", Json(Protocol.ViewerClosed()).GetProperty("type").GetString());
    }

    [Fact]
    public void Parses_challenge()
    {
        var m = Protocol.ParseInbound(
            "{\"type\":\"challenge\",\"nonce\":\"ab\",\"deviceId\":\"0123456789ab\",\"deviceName\":\"MacBook\",\"pairingActive\":true}");
        Assert.NotNull(m);
        Assert.Equal(MessageTypes.Challenge, m!.Type);
        Assert.Equal("ab", m.Nonce);
        Assert.Equal("0123456789ab", m.DeviceId);
        Assert.Equal("MacBook", m.DeviceName);
        Assert.True(m.PairingActive);
    }

    [Fact]
    public void Parses_stream_start_and_pair_messages()
    {
        var s = Protocol.ParseInbound(
            "{\"type\":\"stream_start\",\"sessionToken\":\"0123456789abcdef0123456789abcdef\",\"wsPort\":57820," +
            "\"mode\":\"mirror\",\"codec\":\"h264\",\"fps\":60,\"width\":1920,\"height\":1080}")!;
        Assert.Equal(MessageTypes.StreamStart, s.Type);
        Assert.Equal("0123456789abcdef0123456789abcdef", s.SessionToken);
        Assert.Equal(57820, s.WsPort);
        Assert.Equal("mirror", s.Mode);
        Assert.Equal("h264", s.Codec);
        Assert.Equal(60.0, s.Fps);
        Assert.Equal(1920, s.Width);
        Assert.Equal(1080, s.Height);

        var ok = Protocol.ParseInbound("{\"type\":\"pair_ok\",\"sharedSecret\":\"ff\",\"deviceId\":\"d\",\"deviceName\":\"n\"}")!;
        Assert.Equal(("ff", "d", "n"), (ok.SharedSecret, ok.DeviceId, ok.DeviceName));

        var err = Protocol.ParseInbound("{\"type\":\"pair_error\",\"reason\":\"Invalid or expired pairing code\"}")!;
        Assert.Equal("Invalid or expired pairing code", err.Reason);

        var req = Protocol.ParseInbound("{\"type\":\"auth_required\",\"pairingActive\":false}")!;
        Assert.False(req.PairingActive);

        // v1 sender: no audio / control fields
        Assert.Null(s.Audio);
        Assert.Null(s.Control);
    }

    [Fact]
    public void Parses_v2_stream_start_with_audio_control_and_extend()
    {
        var s = Protocol.ParseInbound(
            "{\"type\":\"stream_start\",\"sessionToken\":\"0123456789abcdef0123456789abcdef\",\"wsPort\":57820," +
            "\"mode\":\"extend\",\"codec\":\"h264\",\"fps\":60,\"width\":2560,\"height\":1440," +
            "\"audio\":true,\"control\":false}")!;
        Assert.Equal(MessageTypes.StreamStart, s.Type);
        Assert.Equal("extend", s.Mode);
        Assert.Equal(2560, s.Width);
        Assert.Equal(1440, s.Height);
        Assert.True(s.Audio);
        Assert.False(s.Control);
    }

    [Fact]
    public void Parses_stream_options()
    {
        var o = Protocol.ParseInbound("{\"type\":\"stream_options\",\"audio\":false,\"control\":true}")!;
        Assert.Equal(MessageTypes.StreamOptions, o.Type);
        Assert.False(o.Audio);
        Assert.True(o.Control);

        var partial = Protocol.ParseInbound("{\"type\":\"stream_options\",\"control\":false}")!;
        Assert.Null(partial.Audio);
        Assert.False(partial.Control);
    }

    [Theory]
    [InlineData("")]
    [InlineData("not json")]
    [InlineData("[1,2]")]
    [InlineData("{\"nonce\":\"x\"}")]
    public void Ignores_invalid(string json) => Assert.Null(Protocol.ParseInbound(json));

    [Theory]
    [InlineData("482913", true)]
    [InlineData("000000", true)]
    [InlineData("48291", false)]
    [InlineData("4829134", false)]
    [InlineData("48a913", false)]
    [InlineData(null, false)]
    public void Pairing_code(string? code, bool ok) => Assert.Equal(ok, Protocol.IsValidPairingCode(code));
}

public class AppConfigTests
{
    [Fact]
    public void Round_trips_and_defaults()
    {
        var c = new AppConfig { ManualHost = "10.0.0.2:57820", StartFullscreen = false };
        c.PairedMacs.Add(new PairedMac { DeviceId = "0123456789ab", DeviceName = "Mac", EncryptedSecret = "AAA=", LastHost = "10.0.0.2", LastPort = 57820 });

        string json = c.ToJson();
        Assert.Contains("\"clientId\"", json);
        Assert.Contains("\"encryptedSecret\"", json);

        var back = AppConfig.FromJson(json);
        Assert.Equal(c.ClientId, back.ClientId);
        Assert.False(back.StartFullscreen);
        Assert.False(back.SwapCtrlCmd);
        Assert.True(back.AutoUpdateCheck);
        Assert.Equal("10.0.0.2:57820", back.ManualHost);
        Assert.Equal("Mac", back.FindPaired("0123456789AB")!.DeviceName);
        Assert.Null(back.FindPaired("ffffffffffff"));
    }

    [Theory]
    [InlineData((string)null)]
    [InlineData("")]
    [InlineData("{corrupt")]
    [InlineData("{\"clientId\":\"not-a-guid\",\"pairedMacs\":null}")]
    public void Recovers_from_bad_json(string? json)
    {
        var c = AppConfig.FromJson(json);
        Assert.True(Guid.TryParse(c.ClientId, out _));
        Assert.NotNull(c.PairedMacs);
        Assert.True(c.StartFullscreen);
        Assert.False(c.SwapCtrlCmd);
    }

    [Fact]
    public void Swap_ctrl_cmd_round_trips()
    {
        var back = AppConfig.FromJson(new AppConfig { SwapCtrlCmd = true }.ToJson());
        Assert.True(back.SwapCtrlCmd);
    }
}
