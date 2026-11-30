using System.IO;

namespace EditorHelper.Setup.Logic;

/// <summary>
/// Payload, вшитый в конец самого установщика.
///
/// Дистрибутив — один exe: установщик (self-contained single file), сразу за ним
/// payload.lzma и хвост-указатель:
///   [EditorHelperSetup.exe][payload.lzma][int64 смещение][int64 длина][SHA-256 payload]["EHPAYLD1"]
///
/// Раньше перед установщиком стояла отдельная заглушка, которая при каждом
/// запуске распаковывала во %TEMP% ~240 файлов рантайма и только потом
/// показывала окно. На обычном ПК антивирус проверяет каждую свежую DLL, и
/// человек десятки секунд не видел ничего — «установщик не открывается».
/// Теперь окно появляется сразу, а payload читается прямо из exe.
/// </summary>
internal static class EmbeddedPayload
{
    private const string Magic = "EHPAYLD1";
    public const int TailSize = 8 + 8 + 32 + 8;

    public sealed record Location(string File, long Offset, long Length, byte[] Sha256);

    /// <summary>
    /// Ищет вшитый payload в exe. null — payload в этот exe не вшит (запуск из
    /// папки сборки). Хвост на месте, но размеры не сходятся — файл повреждён
    /// или скачан не полностью: <see cref="InvalidDataException"/>.
    /// </summary>
    public static Location? Find(string? exePath)
    {
        if (string.IsNullOrEmpty(exePath) || !File.Exists(exePath)) return null;

        using var stream = OpenShared(exePath);
        if (stream.Length < TailSize) return null;

        stream.Seek(-TailSize, SeekOrigin.End);
        Span<byte> tail = stackalloc byte[TailSize];
        stream.ReadExactly(tail);
        if (!tail[48..].SequenceEqual(System.Text.Encoding.ASCII.GetBytes(Magic))) return null;

        var offset = BitConverter.ToInt64(tail[..8]);
        var length = BitConverter.ToInt64(tail[8..16]);
        if (offset <= 0 || length <= 0 || offset + length != stream.Length - TailSize)
            throw new InvalidDataException(DamagedMessage);

        return new Location(exePath, offset, length, tail[16..48].ToArray());
    }

    public const string DamagedMessage =
        "Файл установщика повреждён или скачан не полностью. Скачайте его заново.";

    /// <summary>Поток только с байтами payload.</summary>
    public static Stream Open(Location location)
    {
        var file = OpenShared(location.File);
        file.Seek(location.Offset, SeekOrigin.Begin);
        return new SliceStream(file, location.Offset, location.Length);
    }

    /// <summary>
    /// Сверка payload с контрольной суммой из хвоста: ловит любую порчу файла
    /// (битый диск, недокачка в середине, вмешательство антивируса).
    /// </summary>
    public static void VerifyHash(Location location)
    {
        using var stream = Open(location);
        var actual = System.Security.Cryptography.SHA256.HashData(stream);
        if (!actual.AsSpan().SequenceEqual(location.Sha256))
            throw new InvalidDataException(DamagedMessage);
    }

    /// <summary>
    /// Копия установщика без payload: деинсталлятору 60 МБ данных приложения
    /// не нужны.
    /// </summary>
    public static void CopyBareInstaller(Location location, string destination)
    {
        using var source = OpenShared(location.File);
        using var target = File.Create(destination);
        CopyBytes(source, target, location.Offset);
    }

    /// <summary>Сборка дистрибутива: установщик + payload + хвост (вызывает PackTool).</summary>
    public static void Attach(string setupExe, string payloadArchive, string output)
    {
        using var target = File.Create(output);
        using (var exe = File.OpenRead(setupExe)) exe.CopyTo(target);
        var offset = target.Position;
        using (var payload = File.OpenRead(payloadArchive)) payload.CopyTo(target);
        var length = target.Position - offset;

        byte[] hash;
        using (var payload = File.OpenRead(payloadArchive)) hash = System.Security.Cryptography.SHA256.HashData(payload);

        target.Write(BitConverter.GetBytes(offset));
        target.Write(BitConverter.GetBytes(length));
        target.Write(hash);
        target.Write(System.Text.Encoding.ASCII.GetBytes(Magic));
    }

    // Работающий exe открыт загрузчиком Windows: читать его можно только с общим доступом
    private static FileStream OpenShared(string path) =>
        new(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 81920);

    private static void CopyBytes(Stream source, Stream target, long bytes)
    {
        var buffer = new byte[81920];
        while (bytes > 0)
        {
            var read = source.Read(buffer, 0, (int)Math.Min(buffer.Length, bytes));
            if (read == 0) throw new EndOfStreamException(DamagedMessage);
            target.Write(buffer, 0, read);
            bytes -= read;
        }
    }

    /// <summary>Окно в файле: отдаёт только байты [offset, offset + length).</summary>
    private sealed class SliceStream(FileStream file, long offset, long length) : Stream
    {
        private long _position;

        public override bool CanRead => true;
        public override bool CanSeek => true;
        public override bool CanWrite => false;
        public override long Length => length;

        public override long Position
        {
            get => _position;
            set => Seek(value, SeekOrigin.Begin);
        }

        public override int Read(byte[] buffer, int index, int count)
        {
            if (_position >= length) return 0;
            var read = file.Read(buffer, index, (int)Math.Min(count, length - _position));
            _position += read;
            return read;
        }

        public override long Seek(long target, SeekOrigin origin)
        {
            var position = origin switch
            {
                SeekOrigin.Current => _position + target,
                SeekOrigin.End => length + target,
                _ => target
            };
            if (position < 0) throw new IOException("Отрицательное смещение.");
            _position = position;
            file.Seek(offset + position, SeekOrigin.Begin);
            return position;
        }

        public override void Flush() { }
        public override void SetLength(long value) => throw new NotSupportedException();
        public override void Write(byte[] buffer, int index, int count) => throw new NotSupportedException();

        protected override void Dispose(bool disposing)
        {
            if (disposing) file.Dispose();
            base.Dispose(disposing);
        }
    }
}
