using System.Buffers.Binary;

namespace DeskBeam.Core;

/// <summary>
/// Protocol v2 §3.3: 13-byte big-endian header of a binary audio message (byte 0 == 0x80):
/// marker(u8) | timestampUs(u64) | sampleRate(u16) | channels(u8) | format(u8), then interleaved PCM.
/// </summary>
public readonly record struct AudioFrameHeader(ulong TimestampUs, ushort SampleRate, byte Channels, byte Format)
{
    public const int Size = 13;
    public const byte Marker = 0x80;

    /// <summary>Signed 16-bit little-endian interleaved PCM.</summary>
    public const byte FormatInt16Le = 1;

    public bool IsInt16Le => Format == FormatInt16Le;

    public static bool IsAudio(ReadOnlySpan<byte> message) => message.Length > 0 && message[0] == Marker;

    public static bool TryParse(ReadOnlySpan<byte> message, out AudioFrameHeader header)
    {
        if (message.Length < Size || !IsAudio(message))
        {
            header = default;
            return false;
        }

        header = new AudioFrameHeader(
            BinaryPrimitives.ReadUInt64BigEndian(message.Slice(1, 8)),
            BinaryPrimitives.ReadUInt16BigEndian(message.Slice(9, 2)),
            message[11],
            message[12]);
        return true;
    }

    /// <summary>The PCM samples that follow the header.</summary>
    public static ReadOnlySpan<byte> Payload(ReadOnlySpan<byte> message) =>
        message.Length <= Size ? ReadOnlySpan<byte>.Empty : message.Slice(Size);
}
