using System.Diagnostics;
using System.Windows;
using System.Windows.Media;

namespace EditorHelper.Ui;

/// <summary>
/// Живой космический фон приложения. Три слоя частиц с разной скоростью
/// (дальний, средний, ближний), тонкая сеть связей между близкими частицами,
/// медленно дрейфующие туманности и мягкий параллакс за курсором.
///
/// Всё рисуется одним вызовом OnRender — отдельного элемента на частицу нет,
/// поэтому нагрузка на дерево визуальных элементов нулевая. Кисти и перья
/// создаются один раз и переиспользуются, в кадровом цикле аллокаций нет.
/// Анимация останавливается, когда окно свёрнуто или элемент невидим.
/// </summary>
public sealed class SpaceBackground : FrameworkElement
{
    // ------------------------------------------------------------ Слои частиц

    private struct Particle
    {
        public double X, Y;
        public double Vx, Vy;
        public double Radius;
        public double BaseOpacity;
        public double TwinklePhase;
        public double TwinkleSpeed;
        public double Parallax;   // насколько слой смещается за курсором
        public bool Network;      // участвует ли в линиях связи
    }

    private Particle[] _particles = Array.Empty<Particle>();
    private const int NetworkLimit = 64;   // сколько частиц соединяем линиями

    private const double LinkDistance = 118;
    private const int MaxLinksPerFrame = 150;

    // ------------------------------------------------------------ Туманности

    private struct Nebula
    {
        public double CxRatio, CyRatio;
        public double RadiusRatio;
        public double DriftX, DriftY;      // амплитуда дрейфа в долях размера
        public double Period;              // секунд на полный цикл
        public double Phase;
        public Brush[] Brushes;            // яркость «дыхания» квантована: кисти готовы заранее
    }

    private Nebula[] _nebulas = Array.Empty<Nebula>();

    // ------------------------------------------------------------ Мерцающие звёзды

    private struct Sparkle
    {
        public double X, Y;
        public double Size;
        public double Phase;
        public double Speed;
        public double Parallax;
    }

    private Sparkle[] _sparkles = Array.Empty<Sparkle>();

    // ------------------------------------------------------------ Кэш кистей

    // Прозрачность частиц и линий квантуем, чтобы не создавать кисть в каждом кадре
    private const int OpacitySteps = 14;

    // Светлые частицы на тёмном фоне. Кисти неизменяемы и общие для всех
    // экземпляров — создаются один раз
    private static readonly Brush[] ParticleBrushes = BuildOpacityBrushes(Colors.White);
    private static readonly Pen[] LinkPens = BuildLinkPens(Colors.White);
    private static readonly Pen[] SparklePens = BuildSparklePens(Colors.White);

    // ------------------------------------------------------------ Кадровый цикл

    private readonly Stopwatch _clock = new();
    private TimeSpan _lastFrame;
    private bool _running;

    // Фон перерисовывается целиком, а это единственный элемент размером с окно: каждый его кадр
    // заставляет видеокарту пересобрать всё окно. Поэтому частота подбирается по ситуации:
    //  • окно в фокусе, нормальная графика: частота монитора пользователя (60/144/240 Гц);
    //  • слабая графика (программный или частичный рендер, Tier < 2): ~15 кадров/с;
    //  • окно не в фокусе (человек работает в другой программе, например в монтажке): ~8 кадров/с.
    //  • сверху всё это подстраивается под реальную нагрузку (см. Govern): если кадры стабильно
    //    приходят с опозданием, фон замедляется сам, а при разгрузке возвращается.
    // Частицы фона идут с частотой монитора; если кадры не успевают, регулятор ниже сам
    // замедляет фон, а слабая видеокарта и неактивное окно получают реже
    private static readonly TimeSpan FrameIntervalNormal = TimeSpan.FromSeconds(1.0 / DisplayRefresh.Hz);
    private static readonly TimeSpan FrameIntervalWeakGpu = TimeSpan.FromMilliseconds(83);
    private static readonly TimeSpan FrameIntervalInactive = TimeSpan.FromMilliseconds(166);
    private static readonly bool WeakGpu = RenderCapability.Tier >> 16 < 2;
    private TimeSpan _lastRender;
    private bool _windowActive = true;
    private Window? _window;

    // Самонастройка: множитель интервала 1, 1.6, 2.5, 4 (до ~5 кадров/с на очень слабой машине)
    private static readonly double[] GovernorSteps = { 1.0, 1.6, 2.5, 4.0 };
    private const int GovernorWindow = 24;      // сколько кадров усредняем
    private const double LateRatio = 1.6;       // кадры приходят втрое позже, чем нужно: тормозим
    private const double HealthyRatio = 1.25;   // с запасом укладываемся: можно ускориться
    private int _governorLevel;
    private int _governorFrames;
    private double _governorLateness;
    private int _healthyWindows;

    private TimeSpan CurrentInterval
    {
        get
        {
            var baseInterval = !_windowActive ? FrameIntervalInactive : WeakGpu ? FrameIntervalWeakGpu : FrameIntervalNormal;
            return _windowActive ? TimeSpan.FromTicks((long)(baseInterval.Ticks * GovernorSteps[_governorLevel])) : baseInterval;
        }
    }

    /// <summary>
    /// Сравнивает, как часто кадры приходят на деле, с тем, как часто мы их просили. Если интерфейсный
    /// поток или видеокарта не успевают (встроенная графика, занятый загрузкой интерфейс), опоздание
    /// растёт, и фон уходит на ступень вниз. Ступень вверх только после нескольких спокойных окон подряд,
    /// чтобы фон не дёргался между режимами.
    /// </summary>
    private void Govern(TimeSpan actual, TimeSpan wanted)
    {
        if (!_windowActive || wanted <= TimeSpan.Zero) return;

        _governorLateness += actual.TotalMilliseconds / wanted.TotalMilliseconds;
        if (++_governorFrames < GovernorWindow) return;

        double mean = _governorLateness / _governorFrames;
        _governorFrames = 0;
        _governorLateness = 0;

        if (mean > LateRatio && _governorLevel < GovernorSteps.Length - 1)
        {
            _governorLevel++;
            _healthyWindows = 0;
        }
        else if (mean < HealthyRatio && _governorLevel > 0)
        {
            if (++_healthyWindows >= 4) { _governorLevel--; _healthyWindows = 0; }
        }
        else _healthyWindows = 0;
    }

    private double _parallaxX, _parallaxY;         // текущее смещение (сглаженное)
    private double _parallaxTargetX, _parallaxTargetY;

    public SpaceBackground()
    {
        IsHitTestVisible = false;
        SnapsToDevicePixels = true;

        Loaded += (_, _) => { WatchWindow(); Start(); };
        Unloaded += (_, _) => { UnwatchWindow(); Stop(); };
        IsVisibleChanged += (_, _) =>
        {
            if (IsVisible) Start();
            else Stop();
        };
        SizeChanged += (_, _) => Build();
    }

    private void WatchWindow()
    {
        _window = Window.GetWindow(this);
        if (_window == null) return;
        _windowActive = _window.IsActive;
        _window.Activated += OnWindowActivated;
        _window.Deactivated += OnWindowDeactivated;
    }

    private void UnwatchWindow()
    {
        if (_window == null) return;
        _window.Activated -= OnWindowActivated;
        _window.Deactivated -= OnWindowDeactivated;
        _window = null;
    }

    private void OnWindowActivated(object? sender, EventArgs e) => _windowActive = true;
    private void OnWindowDeactivated(object? sender, EventArgs e) => _windowActive = false;

    /// <summary>Точка, за которой следует параллакс: координаты курсора в окне.</summary>
    public void UpdateParallax(double mouseX, double mouseY, double width, double height)
    {
        if (width <= 0 || height <= 0) return;
        _parallaxTargetX = (mouseX / width - 0.5) * 2;   // -1..1
        _parallaxTargetY = (mouseY / height - 0.5) * 2;
    }

    public void Start()
    {
        if (_running || !Motion.Enabled) return;

        if (_particles.Length == 0) Build();
        if (!_clock.IsRunning) _clock.Start();

        _lastFrame = _clock.Elapsed;
        // Троттлинг отсчитывается от старта: пауза (свернутое окно) не должна
        // съедать первые кадры после возврата
        _lastRender = _clock.Elapsed;
        _governorFrames = 0;
        _governorLateness = 0;
        _running = true;
        CompositionTarget.Rendering += OnFrame;
    }

    public void Stop()
    {
        if (!_running) return;
        _running = false;
        CompositionTarget.Rendering -= OnFrame;
    }

    /// <summary>Фон перестроен под новые размеры; при выключенных эффектах рисуем один статичный кадр.</summary>
    private void Build()
    {
        double w = ActualWidth;
        double h = ActualHeight;
        if (w < 40 || h < 40) return;

        BuildParticles(w, h);
        BuildNebulas();
        BuildSparkles(w, h);

        if (!Motion.Enabled)
        {
            // Без анимации показываем фон один раз — интерфейс не остаётся «мёртвым»
            InvalidateVisual();
            return;
        }

        if (!_clock.IsRunning) _clock.Start();
        InvalidateVisual();
    }

    private void BuildParticles(double w, double h)
    {
        double area = w * h;
        var random = new Random(20260109);

        // Дальний слой: много мелких тусклых звёзд, почти неподвижны
        int far = Clamp((int)(area / 12000), 90, 200);
        // Средний слой: светящиеся частицы, медленный дрейф
        int mid = Clamp((int)(area / 32000), 30, 90);
        // Ближний слой: редкие крупные частицы с мягким свечением
        int near = Clamp((int)(area / 95000), 9, 30);

        _particles = new Particle[far + mid + near];
        int i = 0;

        for (int k = 0; k < far; k++)
            _particles[i++] = NewParticle(random, w, h, 0.5, 1.1, 0.06, 0.22, 2, 5, 0.25, false);

        for (int k = 0; k < mid; k++)
            _particles[i++] = NewParticle(random, w, h, 0.9, 1.9, 0.14, 0.42, 7, 15, 0.6, true);

        for (int k = 0; k < near; k++)
            _particles[i++] = NewParticle(random, w, h, 1.8, 3.4, 0.24, 0.60, 16, 30, 1.0, false);

        // Линии связи строим среди первых NetworkLimit частиц среднего слоя,
        // поэтому переставляем их в начало массива.
        MoveNetworkToFront();
    }

    private static Particle NewParticle(Random random, double w, double h,
        double minR, double maxR, double minO, double maxO,
        double minSpeed, double maxSpeed, double parallax, bool network)
    {
        double speed = minSpeed + random.NextDouble() * (maxSpeed - minSpeed);
        double angle = random.NextDouble() * Math.PI * 2;

        return new Particle
        {
            X = random.NextDouble() * w,
            Y = random.NextDouble() * h,
            Vx = Math.Cos(angle) * speed,
            Vy = Math.Sin(angle) * speed,
            Radius = minR + random.NextDouble() * (maxR - minR),
            BaseOpacity = minO + random.NextDouble() * (maxO - minO),
            TwinklePhase = random.NextDouble() * Math.PI * 2,
            TwinkleSpeed = 0.25 + random.NextDouble() * 0.85,
            Parallax = parallax,
            Network = network
        };
    }

    private void MoveNetworkToFront()
    {
        int write = 0;
        for (int read = 0; read < _particles.Length && write < NetworkLimit; read++)
        {
            if (!_particles[read].Network) continue;
            if (read != write)
            {
                var tmp = _particles[write];
                _particles[write] = _particles[read];
                _particles[read] = tmp;
            }
            write++;
        }
    }

    private void BuildNebulas()
    {
        // Мягкий белый «свет» разной яркости на чёрном космосе
        var palettes = new[] { ("#FFFFFF", 0.055), ("#D8D8D8", 0.045), ("#9A9A9A", 0.03) };

        _nebulas = new[]
        {
            new Nebula
            {
                CxRatio = 0.80, CyRatio = 0.14, RadiusRatio = 0.72,
                DriftX = 0.05, DriftY = 0.04, Period = 58, Phase = 0.0,
                Brushes = NebulaBrushes(palettes[0].Item1, palettes[0].Item2)
            },
            new Nebula
            {
                CxRatio = 0.16, CyRatio = 0.88, RadiusRatio = 0.68,
                DriftX = 0.045, DriftY = 0.05, Period = 71, Phase = 1.9,
                Brushes = NebulaBrushes(palettes[1].Item1, palettes[1].Item2)
            },
            new Nebula
            {
                CxRatio = 0.50, CyRatio = 0.50, RadiusRatio = 0.95,
                DriftX = 0.03, DriftY = 0.03, Period = 94, Phase = 3.4,
                Brushes = NebulaBrushes(palettes[2].Item1, palettes[2].Item2)
            }
        };
    }

    private void BuildSparkles(double w, double h)
    {
        var random = new Random(777);
        _sparkles = new Sparkle[9];
        for (int i = 0; i < _sparkles.Length; i++)
        {
            _sparkles[i] = new Sparkle
            {
                X = random.NextDouble() * w,
                Y = random.NextDouble() * h,
                Size = 3.0 + random.NextDouble() * 4.0,
                Phase = random.NextDouble() * Math.PI * 2,
                Speed = 0.30 + random.NextDouble() * 0.5,
                Parallax = 0.6 + random.NextDouble() * 0.5
            };
        }
    }

    // ------------------------------------------------------------ Кадр

    private void OnFrame(object? sender, EventArgs e)
    {
        // Троттлинг по времени: не чаще ~30 FPS. Rendering приходит только
        // при инвалидациях, поэтому пропускать вызовы нельзя (цикл умрёт) —
        // вместо этого не двигаем и не инвалидируем, пока не прошло 33 мс
        TimeSpan check = _clock.Elapsed;
        var interval = CurrentInterval;
        // Допуск 15%: кадры WPF приходят с дрожанием, без него при частоте монитора
        // пропускался бы каждый второй кадр
        if ((check - _lastRender).Ticks < interval.Ticks * 0.85) return;
        Govern(check - _lastRender, interval);
        _lastRender = check;

        TimeSpan now = _clock.Elapsed;
        // dt ограничиваем, чтобы после паузы частицы не «телепортировались»
        // Кадры реже, но шаг движения считаем по реальному времени: скорость частиц не меняется
        double dt = Math.Min((now - _lastFrame).TotalSeconds, 0.2);
        _lastFrame = now;

        if (dt <= 0) return;

        double w = ActualWidth;
        double h = ActualHeight;
        if (w <= 0 || h <= 0) return;

        // Параллакс: плавно догоняем курсор, без резких прыжков
        double smooth = 1 - Math.Exp(-dt * 2.2);
        _parallaxX += (_parallaxTargetX - _parallaxX) * smooth;
        _parallaxY += (_parallaxTargetY - _parallaxY) * smooth;

        for (int i = 0; i < _particles.Length; i++)
        {
            ref Particle p = ref _particles[i];
            p.X += p.Vx * dt;
            p.Y += p.Vy * dt;
            p.TwinklePhase += p.TwinkleSpeed * dt;

            // Мягкий выход за край — частица появляется с противоположной стороны
            double margin = p.Radius * 3 + 4;
            if (p.X < -margin) p.X = w + margin;
            else if (p.X > w + margin) p.X = -margin;
            if (p.Y < -margin) p.Y = h + margin;
            else if (p.Y > h + margin) p.Y = -margin;
        }

        InvalidateVisual();
    }

    // ------------------------------------------------------------ Отрисовка

    protected override void OnRender(DrawingContext dc)
    {
        double w = ActualWidth;
        double h = ActualHeight;
        if (w <= 0 || h <= 0) return;

        double time = _clock.Elapsed.TotalSeconds;

        DrawNebulas(dc, w, h, time);
        DrawParticles(dc);
        DrawLinks(dc);
        DrawSparkles(dc, time);
    }

    private void DrawNebulas(DrawingContext dc, double w, double h, double time)
    {
        foreach (var nebula in _nebulas)
        {
            double t = time / nebula.Period * Math.PI * 2 + nebula.Phase;

            double cx = w * nebula.CxRatio + Math.Cos(t) * w * nebula.DriftX;
            double cy = h * nebula.CyRatio + Math.Sin(t * 0.8) * h * nebula.DriftY;
            double radius = Math.Min(w, h) * nebula.RadiusRatio * (1 + Math.Sin(t * 0.6) * 0.08);

            // Едва заметное дыхание яркости
            double opacity = 0.82 + Math.Sin(t * 1.3) * 0.18;

            // Туманности живут на самом дальнем плане и почти не реагируют на курсор
            cx += _parallaxX * 10;
            cy += _parallaxY * 8;

            // opacity 0.64..1.0 -> индекс кисти. Раньше здесь был PushOpacity: на каждый кадр
            // видеокарте приходилось заводить отдельный слой под каждую из трёх туманностей
            int step = (int)((opacity - NebulaMinOpacity) / (1 - NebulaMinOpacity) * (NebulaSteps - 1) + 0.5);
            dc.DrawEllipse(nebula.Brushes[Clamp(step, 0, NebulaSteps - 1)], null, new Point(cx, cy), radius, radius * 0.86);
        }
    }

    private void DrawParticles(DrawingContext dc)
    {
        for (int i = 0; i < _particles.Length; i++)
        {
            ref Particle p = ref _particles[i];

            double twinkle = 0.72 + Math.Sin(p.TwinklePhase) * 0.28;
            double opacity = Clamp01(p.BaseOpacity * twinkle);

            double x = p.X + _parallaxX * 16 * p.Parallax;
            double y = p.Y + _parallaxY * 12 * p.Parallax;

            dc.DrawEllipse(PickBrush(ParticleBrushes, opacity), null, new Point(x, y), p.Radius, p.Radius);
        }
    }

    private void DrawLinks(DrawingContext dc)
    {
        int count = Math.Min(_particles.Length, NetworkLimit);
        int drawn = 0;

        for (int i = 0; i < count && drawn < MaxLinksPerFrame; i++)
        {
            ref Particle a = ref _particles[i];
            double ax = a.X + _parallaxX * 16 * a.Parallax;
            double ay = a.Y + _parallaxY * 12 * a.Parallax;

            for (int j = i + 1; j < count && drawn < MaxLinksPerFrame; j++)
            {
                ref Particle b = ref _particles[j];
                double bx = b.X + _parallaxX * 16 * b.Parallax;
                double by = b.Y + _parallaxY * 12 * b.Parallax;

                double dx = ax - bx;
                double dy = ay - by;
                double distSq = dx * dx + dy * dy;
                if (distSq > LinkDistance * LinkDistance) continue;

                // Линия тем прозрачнее, чем дальше частицы друг от друга
                double strength = 1 - Math.Sqrt(distSq) / LinkDistance;
                double opacity = strength * strength * 0.34;

                dc.DrawLine(PickPen(LinkPens, opacity), new Point(ax, ay), new Point(bx, by));
                drawn++;
            }
        }
    }

    private void DrawSparkles(DrawingContext dc, double time)
    {
        foreach (var s in _sparkles)
        {
            double pulse = Math.Sin(time * s.Speed + s.Phase);
            double opacity = 0.10 + Math.Max(0, pulse) * 0.34;
            double len = s.Size * (0.7 + Math.Max(0, pulse) * 0.5);

            double x = s.X + _parallaxX * 20 * s.Parallax;
            double y = s.Y + _parallaxY * 15 * s.Parallax;

            var pen = PickPen(SparklePens, opacity);
            dc.DrawLine(pen, new Point(x - len, y), new Point(x + len, y));
            dc.DrawLine(pen, new Point(x, y - len), new Point(x, y + len));
        }
    }

    // ------------------------------------------------------------ Вспомогательное

    private static Brush PickBrush(Brush[] ramp, double opacity)
    {
        int index = (int)(Clamp01(opacity) * (ramp.Length - 1) + 0.5);
        return ramp[index];
    }

    private static Pen PickPen(Pen[] ramp, double opacity)
    {
        int index = (int)(Clamp01(opacity) * (ramp.Length - 1) + 0.5);
        return ramp[index];
    }

    private static Brush[] BuildOpacityBrushes(Color color)
    {
        var ramp = new Brush[OpacitySteps];
        for (int i = 0; i < OpacitySteps; i++)
        {
            double opacity = (double)i / (OpacitySteps - 1);
            var brush = new SolidColorBrush(Color.FromArgb(
                (byte)(opacity * 255), color.R, color.G, color.B));
            brush.Freeze();
            ramp[i] = brush;
        }
        return ramp;
    }

    private static Pen[] BuildLinkPens(Color linkColor)
    {
        var ramp = new Pen[OpacitySteps];
        for (int i = 0; i < OpacitySteps; i++)
        {
            double opacity = (double)i / (OpacitySteps - 1);
            var pen = new Pen(new SolidColorBrush(WithAlpha(linkColor, opacity)), 0.6);
            pen.Freeze();
            ramp[i] = pen;
        }
        return ramp;
    }

    private static Pen[] BuildSparklePens(Color color)
    {
        var ramp = new Pen[OpacitySteps];
        for (int i = 0; i < OpacitySteps; i++)
        {
            var pen = new Pen(new SolidColorBrush(WithAlpha(color, (double)i / (OpacitySteps - 1))), 0.8);
            pen.Freeze();
            ramp[i] = pen;
        }
        return ramp;
    }

    private const int NebulaSteps = 12;
    private const double NebulaMinOpacity = 0.60;

    private static Brush[] NebulaBrushes(string hex, double peakOpacity)
    {
        var ramp = new Brush[NebulaSteps];
        for (int i = 0; i < NebulaSteps; i++)
            ramp[i] = NebulaBrush(hex, peakOpacity * (NebulaMinOpacity + (1 - NebulaMinOpacity) * i / (NebulaSteps - 1)));
        return ramp;
    }

    private static Brush NebulaBrush(string hex, double peakOpacity)
    {
        var color = (Color)ColorConverter.ConvertFromString(hex);
        var brush = new RadialGradientBrush
        {
            GradientOrigin = new Point(0.5, 0.5),
            Center = new Point(0.5, 0.5),
            RadiusX = 0.5,
            RadiusY = 0.5
        };
        brush.GradientStops.Add(new GradientStop(WithAlpha(color, peakOpacity), 0.0));
        brush.GradientStops.Add(new GradientStop(WithAlpha(color, peakOpacity * 0.45), 0.42));
        brush.GradientStops.Add(new GradientStop(WithAlpha(color, 0), 1.0));
        brush.Freeze();
        return brush;
    }

    private static Color WithAlpha(Color c, double a) =>
        Color.FromArgb((byte)(Clamp01(a) * 255), c.R, c.G, c.B);

    private static int Clamp(int value, int min, int max) => value < min ? min : value > max ? max : value;

    private static double Clamp01(double v) => v < 0 ? 0 : v > 1 ? 1 : v;
}
