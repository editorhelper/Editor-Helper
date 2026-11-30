//! Справочник известных продуктов: название, разработчик, тип, программа и описание в том
//! же виде, что у эталонной карточки After Effects (вступление, абзац, «Основные
//! возможности», версия, разработчик, платформа, для кого). Здесь только проверенные
//! сведения о продуктах; чего нет в справочнике, описывается по тексту поста и уходит на
//! проверку владельцу.

pub struct Profile {
    /// Ключи для сравнения: строчные буквы и цифры без пробелов («adobemediaencoder»).
    pub keys: &'static [&'static str],
    pub title: &'static str,
    pub developer: &'static str,
    pub kind: &'static str,
    pub application: &'static str,
    pub short: &'static str,
    /// Продолжение фразы «**Название** — …».
    pub intro: &'static str,
    pub details: &'static str,
    pub features: &'static [&'static str],
    pub audience: &'static str,
    pub tags: &'static [&'static str],
}

pub fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

/// Профиль по названию продукта (без версии).
pub fn find(product: &str) -> Option<&'static Profile> {
    let key = squash(product);
    if key.is_empty() {
        return None;
    }
    PROFILES.iter().find(|p| p.keys.contains(&key.as_str()) || squash(p.title) == key)
}

pub const PROFILES: &[Profile] = &[
    Profile {
        keys: &["adobeaftereffects", "aftereffects"],
        title: "Adobe After Effects",
        developer: "Adobe",
        kind: "Program",
        application: "After Effects",
        short: "Профессиональная программа для создания визуальных эффектов, анимации, моушн-дизайна и обработки видео.",
        intro: "профессиональное программное обеспечение для создания визуальных эффектов, анимации и моушн-дизайна.",
        details: "Программа предоставляет мощные инструменты для работы с видео, создания сложных композиций, анимирования текста, объектов и графических элементов.",
        features: &[
            "Создание 2D- и 3D-анимации.",
            "Профессиональная работа с визуальными эффектами (VFX).",
            "Анимация текста, логотипов и графики.",
            "Трекинг движения и стабилизация видео.",
            "Работа с масками, слоями и ключевыми кадрами.",
            "Цветокоррекция и композитинг.",
            "Поддержка сторонних плагинов и скриптов.",
            "Интеграция с Adobe Premiere Pro и Photoshop.",
        ],
        audience: "подойдёт для создания динамичных видеороликов, рекламных материалов, анимированной графики и профессиональных визуальных эффектов.",
        tags: &["After Effects", "Adobe", "VFX", "Анимация", "Моушн-дизайн", "Монтаж", "Видеоэффекты"],
    },
    Profile {
        keys: &["adobephotoshop", "photoshop"],
        title: "Adobe Photoshop",
        developer: "Adobe",
        kind: "Program",
        application: "Photoshop",
        short: "Профессиональный графический редактор Adobe для ретуши, обработки фотографий, коллажей и дизайна.",
        intro: "профессиональный растровый графический редактор для обработки фотографий, ретуши, создания коллажей и дизайна.",
        details: "Photoshop работает со слоями, масками и корректирующими слоями, поддерживает RAW через Camera Raw и подходит как для фото, так и для подготовки графики к видео и вебу.",
        features: &[
            "Работа со слоями, масками и режимами наложения.",
            "Ретушь: восстанавливающая кисть, штамп, заливка с учётом содержимого.",
            "Корректирующие слои и цветокоррекция.",
            "Обработка RAW-файлов в Camera Raw.",
            "Выделение объектов и неба, удаление фона.",
            "Работа с текстом, векторными фигурами и смарт-объектами.",
            "Экшены и пакетная обработка.",
            "Поддержка плагинов и скриптов.",
        ],
        audience: "подойдёт фотографам, дизайнерам и монтажёрам для обработки изображений и подготовки графики.",
        tags: &["Photoshop", "Adobe", "Фото", "Ретушь", "Дизайн", "Графика"],
    },
    Profile {
        keys: &["adobepremierepro", "premierepro", "adobepremiere", "premiere"],
        title: "Adobe Premiere Pro",
        developer: "Adobe",
        kind: "Program",
        application: "Premiere Pro",
        short: "Профессиональная программа Adobe для монтажа видео: от роликов для соцсетей до фильмов.",
        intro: "профессиональная программа для нелинейного монтажа видео.",
        details: "Premiere Pro объединяет монтаж, цветокоррекцию, работу со звуком и графикой в одной программе и связан с After Effects, Audition и Media Encoder.",
        features: &[
            "Многодорожечный монтаж видео и звука.",
            "Монтаж с нескольких камер.",
            "Цветокоррекция в панели Lumetri Color.",
            "Титры и графика в панели Essential Graphics.",
            "Звук: панель Essential Sound и шумоподавление.",
            "Субтитры из распознанной речи.",
            "Работа с прокси для тяжёлых исходников.",
            "Связь с After Effects через Dynamic Link и экспорт через Media Encoder.",
        ],
        audience: "подойдёт монтажёрам для любых проектов — от роликов для соцсетей до клипов, рекламы и фильмов.",
        tags: &["Premiere Pro", "Adobe", "Монтаж", "Видео"],
    },
    Profile {
        keys: &["adobemediaencoder", "mediaencoder", "ame"],
        title: "Adobe Media Encoder",
        developer: "Adobe",
        kind: "Program",
        application: "Premiere Pro",
        short: "Программа Adobe для кодирования и экспорта видео из Premiere Pro, After Effects и других приложений Adobe.",
        intro: "приложение для кодирования и конвертации видео и аудио, которое работает вместе с Premiere Pro, After Effects и Audition.",
        details: "Media Encoder берёт экспорт на себя: секвенции и композиции встают в очередь и кодируются в фоне, пока вы продолжаете работать в монтажной программе.",
        features: &[
            "Очередь кодирования и пакетная обработка файлов.",
            "Экспорт секвенций Premiere Pro и композиций After Effects без отрисовки в самих программах.",
            "Готовые пресеты для H.264, HEVC и других распространённых форматов.",
            "Собственные пресеты, их сохранение и перенос.",
            "Папки наблюдения (Watch Folders) для автоматического кодирования.",
            "Конвертация отдельных видео- и аудиофайлов.",
        ],
        audience: "подойдёт, когда нужно выгрузить много роликов в разных форматах и не занимать при этом монтажную программу.",
        tags: &["Adobe", "Media Encoder", "Кодирование", "Экспорт видео", "Конвертация"],
    },
    Profile {
        keys: &["adobeaudition", "audition"],
        title: "Adobe Audition",
        developer: "Adobe",
        kind: "Program",
        application: "Premiere Pro",
        short: "Звуковой редактор Adobe для записи, очистки, сведения и мастеринга аудио.",
        intro: "профессиональный редактор звука для записи, монтажа, очистки и сведения аудио.",
        details: "Audition сочетает редактирование отдельного файла по волновой форме и многодорожечное сведение, а инструменты восстановления помогают убрать шум и щелчки из записей.",
        features: &[
            "Редактирование по волновой форме и спектру частот.",
            "Многодорожечная запись и сведение.",
            "Шумоподавление и восстановление звука.",
            "Эффекты, эквалайзеры и динамическая обработка.",
            "Панель Essential Sound для быстрой обработки голоса и музыки.",
            "Обмен проектами с Premiere Pro.",
        ],
        audience: "подойдёт для подкастов, озвучки, музыки и звука к видео.",
        tags: &["Audition", "Adobe", "Звук", "Аудио", "Сведение"],
    },
    Profile {
        keys: &["adobeillustrator", "illustrator"],
        title: "Adobe Illustrator",
        developer: "Adobe",
        kind: "Program",
        application: "Photoshop",
        short: "Векторный графический редактор Adobe для логотипов, иллюстраций и полиграфии.",
        intro: "профессиональный редактор векторной графики.",
        details: "В Illustrator рисуют логотипы, иконки, иллюстрации и макеты: векторные изображения масштабируются без потери качества и подходят и для печати, и для экрана.",
        features: &[
            "Перо, фигуры и инструменты рисования кривых.",
            "Работа с текстом и типографикой.",
            "Несколько монтажных областей в одном документе.",
            "Градиенты, узоры и обводки.",
            "Трассировка растровых изображений в вектор.",
            "Экспорт в SVG, PDF, PNG и другие форматы.",
        ],
        audience: "подойдёт дизайнерам и иллюстраторам для логотипов, иконок и графики для видео.",
        tags: &["Illustrator", "Adobe", "Вектор", "Дизайн", "Графика"],
    },
    Profile {
        keys: &["adobelightroomclassic", "lightroomclassic"],
        title: "Adobe Lightroom Classic",
        developer: "Adobe",
        kind: "Program",
        application: "Photoshop",
        short: "Программа Adobe для каталогизации и обработки фотографий, в том числе RAW.",
        intro: "программа для упорядочивания фотоархива и проявки фотографий.",
        details: "Lightroom Classic хранит снимки в каталоге с метками и коллекциями, а правки делает без изменения исходников — их можно отменить или скопировать на другие фото.",
        features: &[
            "Каталог, коллекции, рейтинги и ключевые слова.",
            "Обработка RAW и JPEG без изменения исходных файлов.",
            "Маски: выделение объекта, неба и фона.",
            "Пресеты и синхронизация настроек между снимками.",
            "Пакетный экспорт.",
            "Передача снимков в Photoshop для доработки.",
        ],
        audience: "подойдёт фотографам для обработки и хранения больших серий снимков.",
        tags: &["Lightroom", "Adobe", "Фото", "RAW", "Обработка"],
    },
    Profile {
        keys: &["element3d", "videocopilotelement3d", "e3d"],
        title: "Element 3D",
        developer: "Video Copilot",
        kind: "Plugin",
        application: "After Effects",
        short: "Плагин Video Copilot для After Effects: импорт, рендер и анимация 3D-моделей прямо в композиции.",
        intro: "3D-плагин для After Effects, который рендерит трёхмерные объекты на видеокарте прямо внутри композиции.",
        details: "Element 3D позволяет без отдельной 3D-программы делать объёмный текст и логотипы, импортировать модели и собирать из них анимированные сцены с камерами и светом After Effects.",
        features: &[
            "Импорт 3D-моделей в форматах OBJ и C4D.",
            "Объёмный текст и логотипы из текстовых слоёв и масок, с фасками.",
            "Рендер на видеокарте с предпросмотром в реальном времени.",
            "Материалы, отражения, тени и ambient occlusion.",
            "Работа с камерами и источниками света After Effects.",
            "Группы и массивы объектов для анимации множества копий.",
        ],
        audience: "подойдёт для 3D-титров, анимации логотипов и быстрых объёмных сцен без выхода из After Effects.",
        tags: &["After Effects", "Video Copilot", "3D", "Плагин", "Моушн-дизайн"],
    },
    Profile {
        keys: &["opticalflares", "videocopilotopticalflares"],
        title: "Optical Flares",
        developer: "Video Copilot",
        kind: "Plugin",
        application: "After Effects",
        short: "Плагин Video Copilot для After Effects: реалистичные блики объектива и световые эффекты.",
        intro: "плагин для создания и анимации бликов объектива в After Effects.",
        details: "Optical Flares собирает блик из отдельных элементов в собственном редакторе и привязывает его к источникам света и трекингу сцены.",
        features: &[
            "Редактор бликов из отдельных элементов (Lens Designer).",
            "Библиотека готовых пресетов бликов.",
            "Привязка к 3D-источникам света After Effects.",
            "Анимация положения, яркости и масштаба блика.",
        ],
        audience: "подойдёт для эффектных переходов, титров и световых акцентов в кадре.",
        tags: &["After Effects", "Video Copilot", "Блики", "Свет", "Плагин"],
    },
    Profile {
        keys: &["saber", "videocopilotsaber"],
        title: "Saber",
        developer: "Video Copilot",
        kind: "Plugin",
        application: "After Effects",
        short: "Бесплатный плагин Video Copilot для After Effects: световые мечи, неон, энергия и свечение по маскам и тексту.",
        intro: "плагин для After Effects, который рисует светящиеся линии — от световых мечей до неона и энергетических разрядов.",
        details: "Saber строит свечение вдоль масок, текста и слоёв и даёт десятки готовых пресетов ядра и ореола.",
        features: &[
            "Свечение по маскам, тексту и контурам слоёв.",
            "Готовые пресеты: световой меч, неон, огонь, энергия.",
            "Искажения и мерцание для живого света.",
            "Анимация начала и конца линии.",
        ],
        audience: "подойдёт для неоновых титров, световых линий и энергетических эффектов.",
        tags: &["After Effects", "Video Copilot", "Свечение", "Неон", "Плагин"],
    },
    Profile {
        keys: &["fxconsole", "videocopilotfxconsole"],
        title: "FX Console",
        developer: "Video Copilot",
        kind: "Plugin",
        application: "After Effects",
        short: "Бесплатный плагин Video Copilot: быстрый поиск и применение эффектов в After Effects по сочетанию клавиш.",
        intro: "плагин Video Copilot для After Effects, который открывает строку поиска эффектов по сочетанию клавиш.",
        details: "Вместо поиска в меню и панели Effects & Presets достаточно нажать Ctrl + пробел, начать вводить название — и эффект применится к выделенному слою.",
        features: &[
            "Поиск эффектов по названию по сочетанию Ctrl + пробел.",
            "Применение эффекта к выделенному слою в одно действие.",
            "Избранные эффекты для быстрого доступа.",
            "Сохранение текущего кадра в файл или в буфер обмена.",
        ],
        audience: "подойдёт всем, кто много работает в After Effects и хочет тратить меньше времени на поиск эффектов.",
        tags: &["After Effects", "Video Copilot", "Плагин", "Ускорение работы"],
    },
    Profile {
        keys: &["rsmb", "reelsmartmotionblur", "revisionrsmb", "rsmbpro"],
        title: "RSMB (ReelSmart Motion Blur)",
        developer: "RE:Vision Effects",
        kind: "Plugin",
        application: "After Effects",
        short: "Плагин RE:Vision Effects: реалистичное размытие в движении по автоматически отслеженному движению.",
        intro: "плагин, который добавляет к видео и анимации естественное размытие в движении (motion blur).",
        details: "RSMB сам отслеживает движение каждого пикселя между кадрами и размывает изображение вдоль траектории, поэтому подходит и для отснятого видео, и для графики без встроенного размытия.",
        features: &[
            "Автоматическое отслеживание движения пикселей между кадрами.",
            "Настройка силы размытия.",
            "Работа с отснятым видео и отрендеренной графикой.",
            "Сглаживание рывков в быстрых движениях.",
        ],
        audience: "подойдёт, когда движению в кадре не хватает плавности или у рендера нет своего motion blur.",
        tags: &["After Effects", "Motion Blur", "Плагин", "RE:Vision Effects"],
    },
    Profile {
        keys: &["twixtor", "twixtorpro", "revisiontwixtor"],
        title: "Twixtor",
        developer: "RE:Vision Effects",
        kind: "Plugin",
        application: "After Effects",
        short: "Плагин RE:Vision Effects для плавного замедления видео за счёт дорисовки промежуточных кадров.",
        intro: "плагин для изменения скорости видео с синтезом промежуточных кадров.",
        details: "Twixtor отслеживает движение в кадре и рассчитывает недостающие кадры, поэтому замедление выглядит плавно даже у видео с обычной частотой кадров.",
        features: &[
            "Плавное замедление и ускорение видео.",
            "Синтез промежуточных кадров по движению.",
            "Изменение скорости по ключевым кадрам.",
            "Настройки для сложных сцен с перекрытием объектов.",
        ],
        audience: "подойдёт для эффектных замедлений в клипах, эдитах и спортивных роликах.",
        tags: &["After Effects", "Замедление", "Slow Motion", "Плагин", "RE:Vision Effects"],
    },
    Profile {
        keys: &["flow", "aescriptsflow"],
        title: "Flow",
        developer: "Zack Lovatt и Rendertom",
        kind: "Script",
        application: "After Effects",
        short: "Скрипт-панель для After Effects: собственные кривые ускорения анимации без захода в Graph Editor.",
        intro: "панель для After Effects, в которой кривые ускорения (easing) ключевых кадров настраиваются наглядно и применяются в один клик.",
        details: "Flow показывает кривую прямо в панели: её можно изменить, сохранить в библиотеку пресетов и применить к выделенным ключевым кадрам без работы с Graph Editor.",
        features: &[
            "Наглядный редактор кривых ускорения.",
            "Применение кривой к выделенным ключевым кадрам.",
            "Библиотека пресетов кривых и сохранение своих.",
            "Считывание кривой с уже существующих ключевых кадров.",
        ],
        audience: "подойдёт моушн-дизайнерам, которые часто настраивают плавность анимации.",
        tags: &["After Effects", "Скрипт", "Анимация", "Easing"],
    },
    Profile {
        keys: &["unmult", "knollunmult", "redgiantunmult"],
        title: "Unmult",
        developer: "Red Giant",
        kind: "Plugin",
        application: "After Effects",
        short: "Плагин, который делает чёрный фон прозрачным: для огня, вспышек, бликов и других элементов на чёрном.",
        intro: "плагин, который превращает тёмные участки изображения в прозрачные и сохраняет светлые.",
        details: "Unmult удобен для футажей огня, взрывов, бликов, частиц и световых элементов на чёрном фоне: после него их можно накладывать на любой кадр без режимов наложения.",
        features: &[
            "Удаление чёрного фона по яркости.",
            "Сохранение мягких переходов и свечения.",
            "Работа с футажами и отрендеренными элементами на чёрном.",
        ],
        audience: "подойдёт для композитинга световых, огненных и дымовых элементов.",
        tags: &["After Effects", "Плагин", "Композитинг", "Ключ"],
    },
    Profile {
        keys: &["redgiant", "maxonredgiant", "redgiantsuite", "redgiantcomplete"],
        title: "Red Giant",
        developer: "Maxon",
        kind: "Plugin",
        application: "After Effects",
        short: "Набор плагинов Maxon Red Giant для After Effects и Premiere Pro: Trapcode, Magic Bullet и VFX Suite.",
        intro: "пакет плагинов Maxon для монтажа, моушн-дизайна и визуальных эффектов в After Effects и Premiere Pro.",
        details: "Установщик Red Giant ставит семейства Trapcode Suite (частицы и 3D-графика), Magic Bullet Suite (цветокоррекция и «плёночный» вид) и VFX Suite (композитинг, трекинг и свет).",
        features: &[
            "Trapcode Particular, Form и Mir — частицы и трёхмерные формы.",
            "Trapcode Shine, Starglow и 3D Stroke — лучи, свечение и обводки.",
            "Magic Bullet Looks, Colorista и Denoiser — цветокоррекция и шумоподавление.",
            "Magic Bullet Film и Mojo — имитация плёнки и кинематографичный цвет.",
            "VFX Suite: Supercomp, King Pin Tracker, Spot Clone Tracker, Optical Glow.",
            "Работа в After Effects и Premiere Pro.",
        ],
        audience: "подойдёт для профессионального цвета, частиц и визуальных эффектов в монтаже и моушн-дизайне.",
        tags: &["Red Giant", "Maxon", "Trapcode", "Magic Bullet", "VFX", "Плагины"],
    },
    Profile {
        keys: &["universe", "redgiantuniverse", "maxonuniverse"],
        title: "Red Giant Universe",
        developer: "Maxon",
        kind: "Plugin",
        application: "After Effects",
        short: "Коллекция GPU-эффектов и переходов Maxon для After Effects, Premiere Pro и других видеоредакторов.",
        intro: "набор быстрых эффектов и переходов, которые считаются на видеокарте.",
        details: "Universe включает стилизации под глитч, VHS и ретро, текстовые анимации, переходы, свечения и утилиты, которые применяются прямо в монтаже.",
        features: &[
            "Стилизации: глитч, VHS, ретро и другие.",
            "Переходы для монтажа.",
            "Текстовые анимации и генераторы.",
            "Свечения, блики и искажения.",
            "Расчёт на видеокарте для быстрого предпросмотра.",
            "Работа в After Effects, Premiere Pro и других программах.",
        ],
        audience: "подойдёт для быстрых стилизаций, переходов и эффектов в роликах для соцсетей, клипах и рекламе.",
        tags: &["Red Giant", "Maxon", "Universe", "Переходы", "Эффекты", "Плагины"],
    },
    Profile {
        keys: &["trapcodesuite", "trapcode", "redgianttrapcode", "redgianttrapcodesuite"],
        title: "Trapcode Suite",
        developer: "Maxon (Red Giant)",
        kind: "Plugin",
        application: "After Effects",
        short: "Набор плагинов Red Giant для частиц, 3D-графики, света и симуляций в After Effects.",
        intro: "пакет плагинов Red Giant для моушн-графики и визуальных эффектов в After Effects.",
        details: "Trapcode Suite отвечает за частицы, трёхмерные формы, свет и анимацию по звуку — от дыма и огня до абстрактных 3D-сцен.",
        features: &[
            "Particular — системы частиц: дым, огонь, искры, снег, абстракции.",
            "Form — трёхмерные сетки и формы из частиц.",
            "Mir и Tao — 3D-поверхности и геометрия.",
            "Shine и Starglow — объёмные лучи и звёздное свечение.",
            "3D Stroke — анимированные линии и обводки.",
            "Sound Keys — анимация по звуку.",
        ],
        audience: "подойдёт моушн-дизайнерам для частиц, абстрактной графики и эффектных титров.",
        tags: &["Red Giant", "Trapcode", "Частицы", "After Effects", "Плагины"],
    },
    Profile {
        keys: &["maxonapp"],
        title: "Maxon App",
        developer: "Maxon",
        kind: "Program",
        application: "After Effects",
        short: "Приложение Maxon для установки и обновления Red Giant, Cinema 4D, Redshift и других продуктов Maxon.",
        intro: "служебное приложение Maxon, через которое устанавливаются и обновляются её продукты.",
        details: "Maxon App показывает установленные продукты Maxon и доступные обновления; его ставят вместе с Red Giant, Cinema 4D и Redshift.",
        features: &[
            "Установка и обновление продуктов Maxon.",
            "Список установленных продуктов и их версий.",
            "Учётная запись и подписки Maxon.",
        ],
        audience: "понадобится, если вы работаете с Red Giant, Cinema 4D или Redshift.",
        tags: &["Maxon", "Утилита", "Red Giant"],
    },
    Profile {
        keys: &["deepglow", "deepglow2"],
        title: "Deep Glow",
        developer: "Plugin Everything",
        kind: "Plugin",
        application: "After Effects",
        short: "Плагин для After Effects: реалистичное свечение с физически правдоподобным спадом яркости.",
        intro: "плагин свечения для After Effects, которое выглядит как настоящий свет, а не как размытая копия слоя.",
        details: "Deep Glow строит свечение с плавным, физически правдоподобным спадом яркости и считает его на видеокарте, поэтому даже большие радиусы остаются быстрыми.",
        features: &[
            "Реалистичное свечение с мягким спадом яркости.",
            "Большие радиусы без потери качества.",
            "Ускорение на видеокарте.",
            "Настройка цвета, экспозиции и порога свечения.",
        ],
        audience: "подойдёт для неона, световых линий, титров и любых элементов, которым нужен красивый свет.",
        tags: &["After Effects", "Свечение", "Glow", "Плагин"],
    },
    Profile {
        keys: &["borisfxsapphire", "sapphire"],
        title: "Boris FX Sapphire",
        developer: "Boris FX",
        kind: "Plugin",
        application: "After Effects",
        short: "Набор плагинов Boris FX: сотни эффектов и переходов — свечения, блики, размытия, искажения и стилизации.",
        intro: "пакет визуальных эффектов Boris FX для монтажа и композитинга.",
        details: "Sapphire выходит в версиях для разных программ: для After Effects и Premiere Pro, в формате OFX — для DaVinci Resolve, Nuke, Vegas и других хостов, а также для Photoshop.",
        features: &[
            "Более 270 эффектов и тысячи пресетов.",
            "Свечения, блики объектива и световые эффекты.",
            "Размытия, искажения и стилизации.",
            "Переходы для монтажа.",
            "Конструктор эффектов Sapphire Builder и редактор бликов Lens Flare Designer.",
            "Ускорение на видеокарте.",
        ],
        audience: "подойдёт для рекламы, клипов и монтажа, где нужны качественные световые эффекты и переходы.",
        tags: &["Boris FX", "Sapphire", "Эффекты", "Переходы", "Плагины"],
    },
    Profile {
        keys: &["x264vfw"],
        title: "x264vfw",
        developer: "",
        kind: "Program",
        application: "After Effects",
        short: "Кодек H.264 для Video for Windows: кодирование x264 в программах со старым интерфейсом VfW.",
        intro: "VfW-кодек, через который программы с интерфейсом Video for Windows сохраняют видео в H.264 кодировщиком x264.",
        details: "После установки x264vfw появляется в списке кодеков при сохранении AVI в программах, которые работают через Video for Windows.",
        features: &[
            "Кодирование видео в H.264 кодировщиком x264.",
            "Работа в приложениях с поддержкой VfW-кодеков.",
            "Настройки качества и скорости кодирования x264.",
        ],
        audience: "пригодится, если программа сохраняет видео только через VfW-кодеки, а нужен компактный H.264.",
        tags: &["Кодек", "H.264", "x264", "VfW"],
    },
    Profile {
        keys: &["davinciresolve", "davinciresolvestudio", "resolve"],
        title: "DaVinci Resolve",
        developer: "Blackmagic Design",
        kind: "Program",
        application: "Premiere Pro",
        short: "Программа Blackmagic Design для монтажа, цветокоррекции, визуальных эффектов и звука.",
        intro: "программа для монтажа, цветокоррекции, визуальных эффектов и работы со звуком.",
        details: "Resolve объединяет в одном проекте страницы монтажа, цвета (Color), композитинга (Fusion), звука (Fairlight) и вывода (Deliver).",
        features: &[
            "Монтаж на страницах Edit и Cut.",
            "Профессиональная цветокоррекция на нодах.",
            "Композитинг и визуальные эффекты в Fusion.",
            "Запись, сведение и обработка звука в Fairlight.",
            "Экспорт в популярные форматы на странице Deliver.",
        ],
        audience: "подойдёт монтажёрам и колористам для проектов любой сложности.",
        tags: &["DaVinci Resolve", "Blackmagic Design", "Монтаж", "Цветокоррекция"],
    },
    Profile {
        keys: &["cinema4d", "maxoncinema4d", "c4d"],
        title: "Cinema 4D",
        developer: "Maxon",
        kind: "Program",
        application: "After Effects",
        short: "3D-программа Maxon для моделирования, анимации и рендера, популярная в моушн-дизайне.",
        intro: "программа для 3D-моделирования, анимации и рендера.",
        details: "Cinema 4D ценят моушн-дизайнеры за модуль MoGraph и тесную связку с After Effects.",
        features: &[
            "Полигональное и параметрическое моделирование.",
            "Анимация и персонажная анимация.",
            "MoGraph для процедурной моушн-графики.",
            "Симуляции и динамика.",
            "Рендер, в том числе Redshift.",
            "Обмен сценами с After Effects.",
        ],
        audience: "подойдёт для 3D-графики в рекламе, титрах и моушн-дизайне.",
        tags: &["Cinema 4D", "Maxon", "3D", "Моушн-дизайн"],
    },
    Profile {
        keys: &["handbrake"],
        title: "HandBrake",
        developer: "The HandBrake Team",
        kind: "Program",
        application: "After Effects",
        short: "Бесплатный конвертер видео с открытым исходным кодом.",
        intro: "бесплатная программа с открытым исходным кодом для перекодирования видео.",
        details: "HandBrake сжимает и конвертирует ролики в MP4 и MKV с кодеками H.264, H.265 и AV1, работает с очередью заданий и готовыми пресетами.",
        features: &[
            "Перекодирование видео в MP4, MKV и WebM.",
            "Кодеки H.264, H.265 и AV1.",
            "Готовые пресеты для устройств и веба.",
            "Очередь заданий и пакетная обработка.",
            "Обрезка, масштабирование и фильтры.",
            "Субтитры и звуковые дорожки.",
        ],
        audience: "подойдёт, чтобы быстро сжать или сконвертировать видео для публикации или хранения.",
        tags: &["HandBrake", "Конвертер", "Видео", "Бесплатно"],
    },
];

/// Описание карточки в виде эталона: заголовок, абзацы, возможности, версия, разработчик.
pub fn long_description(p: &Profile, versions: &[String]) -> String {
    let mut s = format!("**{}** — {}\n\n{}\n\n**Основные возможности:**\n", p.title, p.intro, p.details);
    for f in p.features {
        s.push_str(&format!("- {f}\n"));
    }
    s.push('\n');
    s.push_str(&versions_line(p.title, versions));
    if !p.developer.is_empty() {
        s.push_str(&format!("\n\n**Разработчик:** {}", p.developer));
    }
    s.push_str("\n\n**Платформа:** Windows\n\n");
    s.push_str(&format!("{} {}", p.title, p.audience));
    s
}

/// «**Версия:** Adobe After Effects 2020» или «**Версии:** Topaz Video AI 3.5–6.2».
pub fn versions_line(title: &str, versions: &[String]) -> String {
    let mut list: Vec<&String> = versions.iter().filter(|v| !v.trim().is_empty()).collect();
    list.sort_by(|a, b| version_cmp(a, b));
    list.dedup();
    match list.as_slice() {
        // Версии нет ни в посте, ни в файлах: честно «не указана», а не название программы
        [] => "**Версия:** не указана".to_string(),
        [one] => format!("**Версия:** {title} {one}"),
        [first, .., last] => format!("**Версии:** {title} {first}–{last}"),
    }
}

/// Порядок версий: первое число с точками сравнивается по частям («2.4.2» < «4.0.4»,
/// «2020» < «2026»), при равенстве — как строки («2025 AE» < «2025 PS»).
pub fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    fn numbers(s: &str) -> Vec<u64> {
        let start = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
        s[start..].split(|c: char| !(c.is_ascii_digit() || c == '.')).next().unwrap_or("").split('.').filter_map(|p| p.parse().ok()).collect()
    }
    numbers(a).cmp(&numbers(b)).then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_and_description_shape() {
        assert_eq!(version_cmp("2.4.2", "4.0.4"), std::cmp::Ordering::Less);
        assert_eq!(version_cmp("2026.3.0", "2026.0.1"), std::cmp::Ordering::Greater);
        assert_eq!(version_cmp("2025 AE", "2025 PS"), std::cmp::Ordering::Less);
        assert_eq!(version_cmp("14.9.0.48", "2020"), std::cmp::Ordering::Less);
        assert_eq!(find("Adobe Media Encoder").unwrap().title, "Adobe Media Encoder");
        assert_eq!(find("RedGiant").unwrap().title, "Red Giant");
        assert_eq!(find("Universe").unwrap().title, "Red Giant Universe");
        assert_eq!(find("Boris FX Sapphire").unwrap().developer, "Boris FX");
        assert!(find("Some Unknown Tool").is_none());
        assert!(find("").is_none());
        let p = find("Adobe After Effects").unwrap();
        let d = long_description(p, &["2020".into()]);
        // Та же структура, что у карточки, созданной вручную
        assert!(d.starts_with("**Adobe After Effects** — профессиональное программное обеспечение"));
        assert!(d.contains("**Основные возможности:**\n- Создание 2D- и 3D-анимации."));
        assert!(d.contains("**Версия:** Adobe After Effects 2020\n\n**Разработчик:** Adobe\n\n**Платформа:** Windows"));
        assert_eq!(versions_line("Topaz Video AI", &["6.2.0".into(), "3.5.2".into(), "4.2.2".into()]), "**Версии:** Topaz Video AI 3.5.2–6.2.0");
        assert_eq!(versions_line("Unmult", &[]), "**Версия:** не указана");
        for p in PROFILES {
            assert!(!p.short.is_empty() && !p.features.is_empty() && !p.tags.is_empty(), "{}", p.title);
            assert!(["Program", "Plugin", "Script"].contains(&p.kind));
            assert!(["After Effects", "Premiere Pro", "Photoshop"].contains(&p.application));
        }
    }
}
