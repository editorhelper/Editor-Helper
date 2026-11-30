using System.Windows;
using System.Windows.Controls;
using EditorHelper.Services;
using EditorHelper.Ui;

namespace EditorHelper.Views;

/// <summary>
/// Версии программы в одной карточке. У каждой версии своё: номер (2024, 2020), способ
/// установки (EXE или архив RAR), пост Telegram, имя установщика и признаки установки.
/// Одна и та же версия может быть добавлена дважды разными способами (2020 EXE и 2020 RAR).
/// Первая версия — основная: её видят и старые версии приложения.
/// </summary>
public partial class AdminEditorView
{
    private const int MaxPackages = 20;

    private readonly List<PackageBlock> _packageBlocks = new();
    private readonly StackPanel _packagesHost = new();
    private Button? _addPackageButton;

    /// <summary>Раздел «Установка через Telegram»: список версий и кнопка «Добавить версию».</summary>
    private FrameworkElement InstallEditor()
    {
        var panel = new StackPanel();
        panel.Children.Add(new TextBlock
        {
            Text = "Одна карточка может содержать несколько версий программы и способов установки: " +
                   "пользователь выберет нужную на странице программы. Первая версия — основная.",
            FontSize = 11.5,
            Foreground = Palette.TextMuted,
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(2, 0, 0, 12)
        });
        panel.Children.Add(_packagesHost);

        _addPackageButton = new Button
        {
            Content = "Добавить версию",
            Style = (Style)FindResource("GlassButtonSmall"),
            Padding = new Thickness(14, 7, 14, 7),
            HorizontalAlignment = HorizontalAlignment.Left,
            Margin = new Thickness(0, 2, 0, 8)
        };
        System.Windows.Automation.AutomationProperties.SetName(_addPackageButton, "Добавить версию");
        _addPackageButton.Click += (_, _) =>
        {
            var block = AddPackageBlock(null, basedOn: _packageBlocks.LastOrDefault());
            block.FocusVersion();
        };
        panel.Children.Add(_addPackageButton);

        _legacySource.Visibility = Visibility.Collapsed;
        panel.Children.Add(_legacySource);
        return panel;
    }

    /// <param name="package">Сохранённая версия; null — новая.</param>
    /// <param name="basedOn">
    /// Для новой версии: из какой взять способ установки, имя установщика и признаки
    /// установки (номер версии в признаках заменится на новый, как только его введут).
    /// </param>
    private PackageBlock AddPackageBlock(AdminPackage? package, PackageBlock? basedOn = null)
    {
        var block = new PackageBlock(this, package, basedOn?.Snapshot());
        block.RemoveRequested += () =>
        {
            _packageBlocks.Remove(block);
            _packagesHost.Children.Remove(block.Root);
            RenumberPackageBlocks();
            UpdatePreview();
        };
        _packageBlocks.Add(block);
        _packagesHost.Children.Add(block.Root);
        RenumberPackageBlocks();
        return block;
    }

    private void RenumberPackageBlocks()
    {
        for (var i = 0; i < _packageBlocks.Count; i++)
            _packageBlocks[i].SetNumber(i + 1, canRemove: _packageBlocks.Count > 1);
        if (_addPackageButton != null) _addPackageButton.IsEnabled = _packageBlocks.Count < MaxPackages;
    }

    /// <summary>Версии с указанным постом, в порядке формы (пустые блоки не отправляются).</summary>
    private List<AdminPackage> CollectPackages() =>
        _packageBlocks.Where(b => b.HasPost).Select(b => b.Build()).ToList();

    private (string Message, FrameworkElement Field)? ValidatePackages()
    {
        var several = _packageBlocks.Count > 1;
        foreach (var block in _packageBlocks)
        {
            if (block.Validate(several) is { } problem) return problem;
        }

        // Одна и та же версия одним способом дважды — почти наверняка ошибка копирования
        var filled = _packageBlocks.Where(b => b.HasPost).ToList();
        for (var i = 0; i < filled.Count; i++)
        {
            for (var j = 0; j < i; j++)
            {
                if (string.Equals(filled[i].VersionText, filled[j].VersionText, StringComparison.OrdinalIgnoreCase) && filled[i].Mode == filled[j].Mode)
                    return ($"Версия {filled[i].Title} повторяет версию {filled[j].Title}: тот же номер и способ установки.", filled[i].VersionField);
            }
        }
        return null;
    }

    /// <summary>Есть ли у формы хоть одна версия с постом.</summary>
    private bool HasAnyPost => _packageBlocks.Any(b => b.HasPost);

    // ---------------------------------------------------------------- Блок одной версии

    private sealed class PackageBlock
    {
        private static readonly string[] Modes = { "exe", "rar" };

        private readonly AdminEditorView _owner;
        private readonly string? _id;
        private readonly Source? _source;
        private readonly TextBlock _title = new() { FontSize = 12.5, FontWeight = FontWeights.SemiBold, Foreground = Palette.TextPrimary, VerticalAlignment = VerticalAlignment.Center };
        private readonly Button _remove;
        private readonly TextBox _version = CreateBox();
        private readonly ComboBox _mode = CreateCombo(new[] { "EXE-файл", "Архив RAR с EXE-файлом" });
        private readonly TextBox _url = CreateBox();
        private readonly TextBox _installer = CreateBox();
        private readonly TextBox _detectExe = CreateBox();
        private readonly TextBox _detectUninstall = CreateBox();
        private readonly TextBox _detectRegistryKey = CreateBox();
        private readonly TextBox _detectRegistryValue = CreateBox();
        private readonly TextBox _detectMinVersion = CreateBox();
        private readonly StackPanel _detectionPanel = new() { Visibility = Visibility.Collapsed };
        private readonly TextBlock _state = CreateStateText();
        private bool _detectionTouched;
        private bool _filling;

        /// <summary>Что новая версия берёт у предыдущей.</summary>
        public sealed record Source(string Mode, string? Installer, string? VersionToken,
            string? ExePath, string? UninstallName, string? RegistryKey, string? RegistryValue);

        public event Action? RemoveRequested;

        public Border Root { get; }
        public string Title => _title.Text;
        public TextBox VersionField => _version;
        public string VersionText => _version.Text.Trim();
        public string Mode => Modes[Math.Max(0, _mode.SelectedIndex)];
        public bool HasPost => _url.Text.Trim().Length > 0;

        public PackageBlock(AdminEditorView owner, AdminPackage? package, Source? source)
        {
            _owner = owner;
            _id = package?.Id;
            _source = package == null ? source : null;

            _remove = new Button
            {
                Content = "Убрать версию",
                Style = (Style)owner.FindResource("GlassButtonSmall"),
                Padding = new Thickness(12, 5, 12, 5),
                FontSize = 11.5
            };
            _remove.Click += (_, _) => RemoveRequested?.Invoke();

            var header = new Grid { Margin = new Thickness(0, 0, 0, 12) };
            header.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            header.Children.Add(_title);
            Grid.SetColumn(_remove, 1);
            header.Children.Add(_remove);

            var body = new StackPanel();
            body.Children.Add(header);
            body.Children.Add(owner.TwoColumns(("Версия программы, например 2020", _version), ("Способ установки *", _mode)));
            body.Children.Add(Labeled("Ссылка на Telegram-пост", _url,
                "https://t.me/c/<канал>/<пост>. Файлы поста берутся автоматически: EXE, RAR или все части многотомного RAR."));

            var check = new Button
            {
                Content = "Проверить пост",
                Style = (Style)owner.FindResource("GlassButtonSmall"),
                Padding = new Thickness(14, 7, 14, 7),
                HorizontalAlignment = HorizontalAlignment.Left,
                Margin = new Thickness(0, -4, 0, 8)
            };
            check.Click += async (_, _) => await CheckPostAsync();
            body.Children.Add(check);
            _state.Margin = new Thickness(2, 0, 0, 14);
            body.Children.Add(_state);

            body.Children.Add(Labeled("Имя установщика / путь к EXE", _installer,
                "Например Setup.exe или Setup/setup.exe. Пусто — установщик найдётся сам."));

            var toggle = new Button
            {
                Content = "Проверка установки (необязательно) ▾",
                Style = (Style)owner.FindResource("GlassButtonSmall"),
                Padding = new Thickness(14, 7, 14, 7),
                HorizontalAlignment = HorizontalAlignment.Left,
                Margin = new Thickness(0, 0, 0, 10)
            };
            toggle.Click += (_, _) => _detectionPanel.Visibility =
                _detectionPanel.Visibility == Visibility.Visible ? Visibility.Collapsed : Visibility.Visible;
            body.Children.Add(toggle);

            _detectionPanel.Children.Add(new TextBlock
            {
                Text = "По этим признакам приложение показывает «Установлено» у этой версии. Достаточно одного. " +
                       "Указывайте признаки именно этой версии (путь с её годом), иначе установленной покажется и другая.",
                FontSize = 11,
                Foreground = Palette.TextMuted,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(2, 0, 0, 10)
            });
            _detectionPanel.Children.Add(Labeled("Имя в «Установленных приложениях»", _detectUninstall, "Часть названия, как в Параметры → Приложения"));
            _detectionPanel.Children.Add(Labeled("Главный EXE программы", _detectExe, @"Например %ProgramFiles%\Adobe\App\app.exe"));
            _detectionPanel.Children.Add(owner.TwoColumns(("Ключ реестра", _detectRegistryKey), ("Значение в ключе", _detectRegistryValue)));
            _detectionPanel.Children.Add(Labeled("Минимальная версия", _detectMinVersion, "Например 26.0 — старая версия не считается установленной"));
            body.Children.Add(_detectionPanel);

            Root = new Border
            {
                Background = Palette.Glass,
                BorderBrush = Palette.GlassBorder,
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(12),
                Padding = new Thickness(16, 14, 16, 4),
                Margin = new Thickness(0, 0, 0, 12),
                Child = body
            };

            Fill(package, source);

            foreach (var box in new[] { _detectExe, _detectUninstall, _detectRegistryKey, _detectRegistryValue, _detectMinVersion })
                box.TextChanged += (_, _) => { if (!_filling) _detectionTouched = true; };
            _version.TextChanged += (_, _) => { ApplySourceDetection(); RefreshTitle(); _owner.UpdatePreview(); };
            _url.TextChanged += (_, _) => _owner.UpdatePreview();
        }

        private void Fill(AdminPackage? package, Source? source)
        {
            _filling = true;
            if (package != null)
            {
                _version.Text = package.Version ?? "";
                _url.Text = package.PostUrl;
                _installer.Text = package.InstallerPath ?? "";
                _detectExe.Text = package.Detection.ExePath ?? "";
                _detectUninstall.Text = package.Detection.UninstallName ?? "";
                _detectRegistryKey.Text = package.Detection.RegistryKey ?? "";
                _detectRegistryValue.Text = package.Detection.RegistryValue ?? "";
                _detectMinVersion.Text = package.Detection.MinVersion ?? "";
                if (package.Detection.HasRules) _detectionPanel.Visibility = Visibility.Visible;

                var plan = EditorHelper.Shared.PackagePlanner.Plan(package.Files.Select(f => f.Name), package.Mode, package.InstallerPath);
                // Старый режим «авто»: показываем то, что получилось из файлов поста
                _mode.SelectedIndex = package.Mode switch
                {
                    "rar" => 1,
                    "exe" => 0,
                    _ => plan.Scenario == EditorHelper.Shared.PackageScenario.SingleInstaller ? 0 : 1
                };
                _state.Text = package.Files.Count > 0
                    ? DescribePost(package.Files, plan.Scenario.ToString(), plan.Problem)
                    : package.LastError != null ? "Пост не прочитан: " + package.LastError : "Файлы поста ещё не получены.";
            }
            else
            {
                if (source != null)
                {
                    _mode.SelectedIndex = source.Mode == "rar" ? 1 : 0;
                    _installer.Text = source.Installer ?? "";
                }
                _state.Text = "Вставьте ссылку на пост с этой версией и нажмите «Проверить пост».";
            }
            _filling = false;
        }

        /// <summary>
        /// Новая версия: признаки установки предыдущей с заменённым номером версии.
        /// Признак без номера версии подошёл бы к обеим — такой не переносится.
        /// Пока признаки не правили руками.
        /// </summary>
        private void ApplySourceDetection()
        {
            if (_source == null || _detectionTouched) return;
            var version = _version.Text;
            _filling = true;
            _detectExe.Text = CardVersions.DetectionFor(_source.ExePath, _source.VersionToken, version) ?? "";
            _detectUninstall.Text = CardVersions.DetectionFor(_source.UninstallName, _source.VersionToken, version) ?? "";
            _detectRegistryKey.Text = CardVersions.DetectionFor(_source.RegistryKey, _source.VersionToken, version) ?? "";
            _detectRegistryValue.Text = _detectRegistryKey.Text.Length > 0 ? _source.RegistryValue ?? "" : "";
            _filling = false;
            if (_detectExe.Text.Length + _detectUninstall.Text.Length + _detectRegistryKey.Text.Length > 0)
                _detectionPanel.Visibility = Visibility.Visible;
        }

        public Source Snapshot() => new(Mode, EmptyToNull(_installer.Text),
            VersionText.Length > 0 ? VersionText : null,
            EmptyToNull(_detectExe.Text), EmptyToNull(_detectUninstall.Text),
            EmptyToNull(_detectRegistryKey.Text), EmptyToNull(_detectRegistryValue.Text));

        private int _number;

        public void SetNumber(int number, bool canRemove)
        {
            _number = number;
            _remove.Visibility = canRemove ? Visibility.Visible : Visibility.Collapsed;
            RefreshTitle();
        }

        private void RefreshTitle()
        {
            var version = VersionText.Length > 0 ? VersionText : $"№{_number}";
            _title.Text = _number == 1 ? $"{version} · основная" : version;
        }

        public void FocusVersion()
        {
            Root.BringIntoView();
            _version.Focus();
        }

        public AdminPackage Build() => new()
        {
            Id = _id,
            Version = EmptyToNull(_version.Text),
            PostUrl = _url.Text.Trim(),
            Mode = Mode,
            InstallerPath = EmptyToNull(_installer.Text),
            Detection = new EditorHelper.Models.InstallDetection
            {
                ExePath = EmptyToNull(_detectExe.Text),
                UninstallName = EmptyToNull(_detectUninstall.Text),
                RegistryKey = EmptyToNull(_detectRegistryKey.Text),
                RegistryValue = EmptyToNull(_detectRegistryValue.Text),
                MinVersion = EmptyToNull(_detectMinVersion.Text)
            }
        };

        public (string Message, FrameworkElement Field)? Validate(bool several)
        {
            var prefix = several ? $"Версия {_title.Text.Replace(" · основная", "")}: " : "";
            var url = _url.Text.Trim();
            if (url.Length == 0)
            {
                // Пустой блок без единого поля просто не сохраняется
                var started = VersionText.Length > 0 || _installer.Text.Trim().Length > 0;
                return several && started ? (prefix + "вставьте ссылку на Telegram-пост или уберите версию.", _url) : null;
            }
            if (!System.Text.RegularExpressions.Regex.IsMatch(url, @"^https?://(www\.)?(t|telegram)\.me/", System.Text.RegularExpressions.RegexOptions.IgnoreCase))
                return (prefix + "ссылка должна вести на пост Telegram: https://t.me/c/<канал>/<пост>.", _url);

            var installer = _installer.Text.Trim();
            if (installer.Length > 0 && !installer.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) && !installer.EndsWith(".msi", StringComparison.OrdinalIgnoreCase))
                return (prefix + "имя установщика должно заканчиваться на .exe или .msi, например Setup.exe.", _installer);
            if (VersionText.Length > 40)
                return (prefix + "версия слишком длинная.", _version);
            return null;
        }

        private async Task CheckPostAsync()
        {
            var url = _url.Text.Trim();
            if (url.Length == 0) { _state.Text = "Вставьте ссылку на пост."; return; }
            _state.Text = "Читаю пост…";
            try
            {
                var result = await _owner._admin.ResolvePostAsync(url, Mode, EmptyToNull(_installer.Text));
                _state.Text = DescribePost(result.Files, result.Scenario, result.Problem);
            }
            catch (Exception ex)
            {
                _state.Text = "Пост не прочитан: " + ex.Message;
            }
        }
    }
}
