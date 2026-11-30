namespace EditorHelper.Setup.Logic;

/// <summary>
/// Аргументы командной строки установщика.
///
///   (нет)               обычный мастер установки
///   --uninstall         деинсталлятор
///   --update            автообновление: без мастера, поверх текущей установки,
///                       после установки запускает приложение
///   --wait-pid N        перед началом дождаться выхода процесса N (приложение, запустившее обновление)
///   --install-dir PATH  установить в эту папку (по умолчанию: где стоит сейчас)
///   --no-register       не писать в реестр и не создавать ярлыки
///   --no-launch         не запускать приложение по окончании
/// </summary>
public sealed class SetupArguments
{
    public bool Uninstall { get; private set; }
    public bool Update { get; private set; }
    public int? WaitPid { get; private set; }
    public string? InstallDir { get; private set; }
    public bool NoRegister { get; private set; }
    public bool NoLaunch { get; private set; }

    public static SetupArguments Parse(IEnumerable<string> args)
    {
        var result = new SetupArguments();
        var list = args.ToList();

        for (var i = 0; i < list.Count; i++)
        {
            switch (list[i].ToLowerInvariant())
            {
                case "--uninstall": result.Uninstall = true; break;
                case "--update": result.Update = true; break;
                case "--no-register": result.NoRegister = true; break;
                case "--no-launch": result.NoLaunch = true; break;
                case "--wait-pid" when i + 1 < list.Count && int.TryParse(list[i + 1], out var pid):
                    result.WaitPid = pid;
                    i++;
                    break;
                case "--install-dir" when i + 1 < list.Count:
                    result.InstallDir = list[i + 1];
                    i++;
                    break;
            }
        }

        return result;
    }
}
