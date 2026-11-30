using EditorHelper.Setup.Logic;

// PackTool <папка payload> <итоговый payload.lzma>        — упаковать файлы приложения
// PackTool attach <setup.exe> <payload.lzma> <итоговый.exe> — вшить payload в установщик
if (args.Length == 4 && args[0] == "attach")
{
    var setup = Path.GetFullPath(args[1]);
    var payload = Path.GetFullPath(args[2]);
    var output = Path.GetFullPath(args[3]);
    foreach (var input in new[] { setup, payload })
    {
        if (File.Exists(input)) continue;
        Console.Error.WriteLine($"Not found: {input}");
        return 1;
    }

    EmbeddedPayload.Attach(setup, payload, output);
    var bundle = EmbeddedPayload.Find(output);
    if (bundle == null || bundle.Length != new FileInfo(payload).Length)
    {
        Console.Error.WriteLine("Attached payload does not read back");
        return 1;
    }
    Console.WriteLine($"installer: {new FileInfo(output).Length / 1024.0 / 1024:0.0} MB (setup {bundle.Offset / 1024.0 / 1024:0.0} MB + payload {bundle.Length / 1024.0 / 1024:0.0} MB)");
    return 0;
}

if (args.Length != 2)
{
    Console.Error.WriteLine("Usage: PackTool <payload-folder> <output-payload.lzma>");
    Console.Error.WriteLine("       PackTool attach <setup.exe> <payload.lzma> <output.exe>");
    return 1;
}

var payloadDir = Path.GetFullPath(args[0]);
var target = Path.GetFullPath(args[1]);

if (!Directory.Exists(payloadDir))
{
    Console.Error.WriteLine($"Payload folder not found: {payloadDir}");
    return 1;
}

var outDir = Path.GetDirectoryName(target);
if (!string.IsNullOrEmpty(outDir)) Directory.CreateDirectory(outDir);

LzmaPayload.Pack(payloadDir, target);

var files = Directory.EnumerateFiles(payloadDir, "*", SearchOption.AllDirectories).Count();
var raw = Directory.EnumerateFiles(payloadDir, "*", SearchOption.AllDirectories).Sum(f => new FileInfo(f).Length);
var packed = new FileInfo(target).Length;
Console.WriteLine($"payload: {files} files, {raw / 1024.0 / 1024:0.0} MB -> {packed / 1024.0 / 1024:0.0} MB compressed");
return 0;
