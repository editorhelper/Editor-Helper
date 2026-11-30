using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Animation;

namespace EditorHelper.Ui;

/// <summary>
/// Тонкий индикатор прогресса в стиле приложения (как в окне обновления): полоска 4 px со
/// скруглением. Процент меняется плавно; неопределённый режим — бегущий отрезок.
/// Анимации работают только пока индикатор виден: скрытый не тратит кадры.
/// </summary>
public sealed class SlimProgress : Grid
{
    private const double BarHeight = 4;

    private readonly Border _track;
    private readonly Border _fill;
    private readonly Border _runner;
    private readonly TranslateTransform _runnerShift = new();
    private double _value;
    private bool _indeterminate;

    public SlimProgress()
    {
        Height = BarHeight;
        SnapsToDevicePixels = true;

        _track = new Border { CornerRadius = new CornerRadius(BarHeight / 2), ClipToBounds = true };
        _track.SetResourceReference(Border.BackgroundProperty, "GlassBorder");

        _fill = new Border { CornerRadius = new CornerRadius(BarHeight / 2), HorizontalAlignment = HorizontalAlignment.Left, Width = 0 };
        _fill.SetResourceReference(Border.BackgroundProperty, "AccentGradient");

        _runner = new Border
        {
            CornerRadius = new CornerRadius(BarHeight / 2),
            HorizontalAlignment = HorizontalAlignment.Left,
            RenderTransform = _runnerShift,
            Visibility = Visibility.Collapsed
        };
        _runner.SetResourceReference(Border.BackgroundProperty, "AccentGradient");

        var layers = new Grid();
        layers.Children.Add(_fill);
        layers.Children.Add(_runner);
        _track.Child = layers;
        Children.Add(_track);

        SizeChanged += (_, _) => { ApplyValue(animate: false); RestartRunner(); };
        IsVisibleChanged += (_, _) => RestartRunner();
        Unloaded += (_, _) => StopRunner();
    }

    /// <summary>Процент 0–100. Плавно анимируется к новому значению.</summary>
    public double Value
    {
        get => _value;
        set
        {
            var clamped = double.IsNaN(value) ? 0 : Math.Clamp(value, 0, 100);
            if (Math.Abs(clamped - _value) < 0.01 && _fill.Width > 0) return;
            var growing = clamped >= _value;
            _value = clamped;
            ApplyValue(animate: growing);
        }
    }

    /// <summary>Процент неизвестен: вместо заполнения бежит отрезок.</summary>
    public bool IsIndeterminate
    {
        get => _indeterminate;
        set
        {
            if (_indeterminate == value) return;
            _indeterminate = value;
            _fill.Visibility = value ? Visibility.Collapsed : Visibility.Visible;
            _runner.Visibility = value ? Visibility.Visible : Visibility.Collapsed;
            RestartRunner();
        }
    }

    /// <summary>Сбрасывает заполнение без анимации (новая задача).</summary>
    public void Reset()
    {
        _value = 0;
        _fill.BeginAnimation(WidthProperty, null);
        _fill.Width = 0;
    }

    private void ApplyValue(bool animate)
    {
        var target = ActualWidth * _value / 100;
        if (!animate || !Motion.Enabled || !IsVisible)
        {
            _fill.BeginAnimation(WidthProperty, null);
            _fill.Width = target;
            return;
        }
        // Отчёты приходят раз в 200 мс: анимация чуть длиннее, и полоса движется без ступенек
        _fill.BeginAnimation(WidthProperty, new DoubleAnimation(target, TimeSpan.FromMilliseconds(260))
        {
            EasingFunction = Motion.EaseOut
        });
    }

    private void RestartRunner()
    {
        StopRunner();
        if (!_indeterminate || !IsVisible || ActualWidth <= 0) return;

        var segment = Math.Max(48, ActualWidth * 0.28);
        _runner.Width = segment;
        if (!Motion.Enabled)
        {
            // Без анимаций — неподвижный отрезок посередине: видно, что работа идёт
            _runnerShift.X = (ActualWidth - segment) / 2;
            return;
        }
        _runnerShift.BeginAnimation(TranslateTransform.XProperty, new DoubleAnimation(-segment, ActualWidth, TimeSpan.FromMilliseconds(1300))
        {
            RepeatBehavior = RepeatBehavior.Forever,
            EasingFunction = Motion.EaseInOut
        });
    }

    private void StopRunner() => _runnerShift.BeginAnimation(TranslateTransform.XProperty, null);
}
