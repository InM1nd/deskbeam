using System.Buffers.Binary;

namespace DeskBeam.Core;

/// <summary>
/// Protocol v2 §3.3: 13-byte big-endian header in front of every binary video message.
/// Bit 7 of byte 0 is clear for video; set means an audio packet (see <see cref="AudioFrameHeader"/>).
/// </summary>
public readonly record struct VideoFrameHeader(byte Flags, ulong TimestampUs, uint Sequence)
{
    public const int Size = 13;
    public const byte KeyframeFlag = 0x01;
    public const byte AudioBit = 0x80;

    /// <summary>True when the binary message is a video frame ((byte[0] &amp; 0x80) == 0).</summary>
    public static bool IsVideo(ReadOnlySpan<byte> message) => message.Length > 0 && (message[0] & AudioBit) == 0;

    public bool IsKeyframe => (Flags & KeyframeFlag) != 0;

    public static bool TryParse(ReadOnlySpan<byte> message, out VideoFrameHeader header)
    {
        if (message.Length < Size || !IsVideo(message))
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
