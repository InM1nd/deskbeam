using System.Buffers.Binary;

namespace DeskBeam.Core;

/// <summary>Protocol v1 §3.3: 13-byte big-endian header in front of every binary video message.</summary>
public readonly record struct VideoFrameHeader(byte Flags, ulong TimestampUs, uint Sequence)
{
    public const int Size = 13;
    public const byte KeyframeFlag = 0x01;

    public bool IsKeyframe => (Flags & KeyframeFlag) != 0;

    public static bool TryParse(ReadOnlySpan<byte> message, out VideoFrameHeader header)
    {
        if (message.Length < Size)
        {
            header = default;
            return false;
        }

        header = new VideoFrameHeader(
            message[0],
            BinaryPrimitives.ReadUInt64BigEndian(message.Slice(1, 8)),
            BinaryPrimitives.ReadUInt32BigEndian(message.Slice(9, 4)));
        return true;
    }

    /// <summary>The H.264 Annex B access unit that follows the header.</summary>
    public static ReadOnlySpan<byte> Payload(ReadOnlySpan<byte> message) =>
        message.Length <= Size ? ReadOnlySpan<byte>.Empty : message.Slice(Size);
}
