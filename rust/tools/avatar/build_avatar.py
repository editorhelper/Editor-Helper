"""Слои фирменной аватарки Editor Helper из исходника ava.jpg.

  python -I build_avatar.py [--debug <папка>]

Исходник — круглая эмблема на чёрном: светящееся кольцо, внутри кот в коробке, звёздочки
и штрихи. Слои вырезаются из самого изображения, поэтому в покое они складываются ровно
в исходную картинку (кольцо поверх диска даёт те же пиксели при любой прозрачности):

  ava-disc.png      тёмный диск внутри кольца без кота и звёздочек (непрозрачный)
  ava-ring.png      кольцо со свечением, прозрачность по яркости (снаружи — прозрачно)
  ava-sheen.png     блик для прохода света по кольцу (дуга, вращается в интерфейсе)
  ava-subject.png   кот с коробкой
  ava-spark-N.png   звёздочки и штрихи по отдельности (+ координаты в ava-layers.slint)
  ava-flat.png      всё вместе на холсте слоёв (облегчённый режим)
  avatar.png        плоская аватарка 160×160 (вход, установщик, значок окна)
  avatar-sm.png     72×72 для шапки (34 px)
  ../../res/app.ico иконка exe (16…256)
  Editor Helper Client/Resources/avatar.png, app.ico — то же для прежней C#-версии

Все слои — на общем холсте CANVAS×CANVAS с центром кольца в центре холста.
"""
import argparse
import os
import shutil

import numpy as np
from PIL import Image, ImageDraw, ImageFilter
from scipy import ndimage
from scipy.spatial import ConvexHull

HERE = os.path.dirname(os.path.abspath(__file__))
SRC = os.path.join(HERE, 'ava.jpg')
OUT = os.path.normpath(os.path.join(HERE, '..', '..', 'crates', 'eh-app', 'ui', 'img'))
ICO = os.path.normpath(os.path.join(HERE, '..', '..', 'crates', 'eh-app', 'res', 'app.ico'))
CANVAS = 448          # размер слоёв: ~2× от показа на главной (≈210 px логических)
DISC_R = 278.0        # диск до середины линии кольца
GLOW_R = 318.0        # дальше свечения нет
TIGHT_R = 300.0       # обрезка для маленьких картинок: кольцо с узким ореолом


def load():
    im = Image.open(SRC).convert('RGB')
    a = np.asarray(im).astype(np.float32)
    lum = a.mean(axis=2)
    h, w = lum.shape
    ys, xs = np.mgrid[0:h, 0:w]
    # Центр и радиус кольца — по ярким точкам далеко от центра (подгонка окружности)
    m = (lum > 150) & (((xs - w / 2) ** 2 + (ys - h / 2) ** 2) > 250 ** 2)
    X, Y = xs[m].astype(np.float64), ys[m].astype(np.float64)
    A = np.c_[2 * X, 2 * Y, np.ones(len(X))]
    cx, cy, c = np.linalg.lstsq(A, X ** 2 + Y ** 2, rcond=None)[0]
    r = float(np.sqrt(c + cx ** 2 + cy ** 2))
    return a, lum, float(cx), float(cy), r


def recenter(arr, cx, cy, size):
    """Квадрат size×size с центром кольца в середине (недостающее — чёрное)."""
    h, w = arr.shape[:2]
    out = np.zeros((size, size) + arr.shape[2:], dtype=arr.dtype)
    ox, oy = int(round(size / 2 - cx)), int(round(size / 2 - cy))
    x0, y0 = max(0, -ox), max(0, -oy)
    x1, y1 = min(w, size - ox), min(h, size - oy)
    out[y0 + oy:y1 + oy, x0 + ox:x1 + ox] = arr[y0:y1, x0:x1]
    return out


def smooth(edge0, edge1, x):
    t = np.clip((x - edge0) / (edge1 - edge0), 0, 1)
    return t * t * (3 - 2 * t)


def disk(radius):
    y, x = np.ogrid[-radius:radius + 1, -radius:radius + 1]
    return x * x + y * y <= radius * radius


def segment(lum, d):
    """Силуэт кота с коробкой и отдельные звёздочки.

    Тело кота чёрное, как фон, поэтому силуэт строится из ярких линий (контур, лапы,
    стенки коробки): замыкание с радиусом больше зазоров контура и заливка дыр дают
    фигуру вместе с чёрным телом. Звёздочки — яркие пятна вне силуэта и не у кольца."""
    inside = d < 262
    bright = (lum > 70) & inside
    closed = ndimage.binary_closing(bright, structure=disk(14))
    filled = ndimage.binary_fill_holes(closed)
    lab, n = ndimage.label(filled)
    sizes = ndimage.sum(np.ones_like(lum), lab, range(1, n + 1))
    subject = lab == (int(np.argmax(sizes)) + 1)
    # Передняя стенка коробки тёмная (яркость 20–45), но светлее фона (4–14); снизу её
    # отделяет почти чёрная кромка. Область растёт от точки на стенке под пазлом.
    h, w = lum.shape
    seed = (int(h * 0.76), int(w * 0.5))
    face_lab, _ = ndimage.label((lum >= 18) & inside)
    face = face_lab == face_lab[seed]
    # Защита от протечки на подсвеченный «пол» под коробкой: область не ниже кромки
    if face[seed] and np.nonzero(face)[0].max() < h * 0.875:
        subject |= face
    # Выпуклая оболочка: в силуэт попадают кончики клапанов и тёмная боковая стенка
    # (между клапанами и головой оболочка захватывает чёрный фон — на чёрном диске его
    # движение не видно)
    yy, xx = np.nonzero(subject)
    hull = ConvexHull(np.c_[xx, yy])
    poly = Image.new('L', (w, h), 0)
    ImageDraw.Draw(poly).polygon([(float(xx[i]), float(yy[i])) for i in hull.vertices], fill=255)
    # Кончик левого клапана заходит под линию кольца: граница силуэта — до неё
    subject = ndimage.binary_dilation(np.asarray(poly) > 0, iterations=5) & (d < 285)
    blobs, m = ndimage.label(bright & ~subject)
    sparks = []
    for i in range(1, m + 1):
        part = blobs == i
        size = int(part.sum())
        cy, cx = ndimage.center_of_mass(part)
        dist = float(np.hypot(cx - lum.shape[1] / 2, cy - lum.shape[0] / 2))
        if size >= 30 and dist < 235:
            # Вместе с ореолом свечения: иначе на диске остался бы его «призрак»
            sparks.append(ndimage.binary_dilation(part, structure=disk(9)) & ~subject & inside)
    return subject, sparks


def rgba(rgb, alpha):
    return np.dstack([np.clip(rgb, 0, 255), np.clip(alpha * 255, 0, 255)]).astype(np.uint8)


def save(arr, name, size=CANVAS):
    img = Image.fromarray(arr, 'RGBA')
    if img.size[0] != size:
        img = img.resize((size, size), Image.LANCZOS)
    path = os.path.join(OUT, name)
    img.save(path, optimize=True)
    return path


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--debug', default='')
    args = ap.parse_args()
    a, lum, cx, cy, r = load()
    full = int(round(GLOW_R * 2 + 4))
    a = recenter(a, cx, cy, full)
    lum = a.mean(axis=2)
    ys, xs = np.mgrid[0:full, 0:full]
    c = full / 2
    d = np.sqrt((xs - c) ** 2 + (ys - c) ** 2)
    print(f'кольцо: центр ({cx:.1f}, {cy:.1f}), радиус {r:.1f}; холст {full}')

    subject, spark_masks = segment(lum, d)
    comps = subject.astype(np.int32)
    for i, m in enumerate(spark_masks):
        comps[m] = i + 2
    sparks = [i + 2 for i in range(len(spark_masks))]
    print(f'кот: {int(subject.sum())} px, звёздочек и штрихов: {len(sparks)}')

    feather = lambda m, px=1.2: np.clip(ndimage.gaussian_filter(ndimage.binary_dilation(m, iterations=1).astype(np.float32), px), 0, 1)

    # Диск: исходник внутри, кот и звёздочки закрашены уровнем фона вокруг них
    filled = a.copy()
    holes = ndimage.binary_dilation(comps == 1, iterations=3) | (comps > 1)
    # фон у кота почти чёрный: заполняем размытой окрестностью без кота
    weight = ndimage.gaussian_filter((~holes).astype(np.float32), 6)
    for ch in range(3):
        blur = ndimage.gaussian_filter(np.where(holes, 0, a[..., ch]), 6)
        fill = np.where(weight > 1e-3, blur / np.maximum(weight, 1e-3), 0)
        filled[..., ch] = np.where(holes, fill, a[..., ch])
    disc_alpha = 1 - smooth(DISC_R - 2, DISC_R + 2, d)
    disc = rgba(filled, disc_alpha)

    # Кольцо: исходник, прозрачность по яркости (снаружи чёрное → прозрачное)
    ring_alpha = np.clip(lum / 255 * 1.6, 0, 1) * smooth(258, 266, d) * (1 - smooth(GLOW_R - 6, GLOW_R, d))
    # Цвет без затемнения: делим на прозрачность, чтобы поверх тёмного дать тот же свет
    # Кот (кончик клапана) в кольцо не попадает — он двигается своим слоем
    ring_alpha = ring_alpha * (1 - feather(subject))
    ring = rgba(np.where(ring_alpha[..., None] > 0, a / np.maximum(ring_alpha[..., None], 1e-3), 0), ring_alpha)

    # Блик: яркая часть линии кольца, ослабевающая по углу от «полудня» (вращается в UI)
    ang = np.degrees(np.arctan2(xs - c, -(ys - c)))  # 0° — вверх, по часовой
    arc = np.exp(-(ang / 38.0) ** 2)
    line = smooth(r - 9, r - 3, d) * (1 - smooth(r + 3, r + 10, d))
    sheen_a = np.clip(arc * line * 0.95 + arc * np.exp(-((d - r) / 16.0) ** 2) * 0.35, 0, 1)
    sheen = rgba(np.full(a.shape, 255.0), sheen_a)

    # Кот: исходник по маске с мягким краем
    subj = rgba(a, feather(subject))

    layers = {'ava-disc.png': disc, 'ava-ring.png': ring, 'ava-sheen.png': sheen, 'ava-subject.png': subj}
    os.makedirs(OUT, exist_ok=True)
    for name, arr in layers.items():
        save(arr, name)

    # Звёздочки: отдельные картинки + центр и размер в долях холста
    spark_defs = []
    for n, sid in enumerate(sparks):
        m = comps == sid
        yy, xx = np.nonzero(m)
        pad = 6
        y0, y1, x0, x1 = yy.min() - pad, yy.max() + pad + 1, xx.min() - pad, xx.max() + pad + 1
        side = max(y1 - y0, x1 - x0)
        cyy, cxx = (y0 + y1) / 2, (x0 + x1) / 2
        y0, x0 = int(round(cyy - side / 2)), int(round(cxx - side / 2))
        base = filled.mean(axis=2)
        spark_alpha = np.clip((lum - base) / np.maximum(255 - base, 1), 0, 1) * m
        crop_a = np.full((side, side, 3), 255.0)
        crop_m = spark_alpha[y0:y0 + side, x0:x0 + side]
        img = Image.fromarray(rgba(crop_a, crop_m), 'RGBA')
        out_side = max(8, int(round(side * CANVAS / full)))
        img.resize((out_side, out_side), Image.LANCZOS).save(os.path.join(OUT, f'ava-spark-{n}.png'), optimize=True)
        spark_defs.append((n, cxx / full, cyy / full, side / full))
    print('звёздочки:', ', '.join(f'#{n} ({x:.2f}, {y:.2f}) {s:.3f}' for n, x, y, s in spark_defs))
    write_slint(spark_defs)

    # Плоская аватарка: всё вместе, как в покое
    flat_alpha = np.maximum(disc_alpha, ring_alpha)
    flat = Image.fromarray(rgba(a, flat_alpha), 'RGBA')
    # Плоская картинка на холсте слоёв: облегчённый режим рисует её одну вместо слоёв
    flat.resize((CANVAS, CANVAS), Image.LANCZOS).save(os.path.join(OUT, 'ava-flat.png'), optimize=True)
    # Маленькие места: плотная обрезка по кольцу (без внешнего ореола) и готовый размер.
    # Интерфейс уменьшает картинку простым фильтром, при 7-кратном сжатии детали рябят.
    tight = int(round(c - TIGHT_R)), int(round(c + TIGHT_R))
    small_src = flat.crop((tight[0], tight[0], tight[1], tight[1]))
    def small(side, sharpen):
        img = small_src.resize((side, side), Image.LANCZOS)
        if sharpen:
            rgb = img.convert('RGB').filter(ImageFilter.UnsharpMask(radius=0.8, percent=60, threshold=1))
            img = Image.merge('RGBA', (*rgb.split(), img.getchannel('A')))
        return img
    small(160, False).save(os.path.join(OUT, 'avatar.png'), optimize=True)   # вход, установщик, окно
    small(72, True).save(os.path.join(OUT, 'avatar-sm.png'), optimize=True)  # шапка (34 px, до 2×)
    # Прежняя версия на C# (стабильный канал): то же изображение в родном разрешении
    legacy = os.path.normpath(os.path.join(HERE, '..', '..', '..', 'Editor Helper Client', 'Resources'))
    if os.path.isdir(legacy):
        small(int(TIGHT_R * 2), False).save(os.path.join(legacy, 'avatar.png'), optimize=True)
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    frames = [small(n, n <= 48) for n in sizes]
    frames[-1].save(ICO, format='ICO', sizes=[(n, n) for n in sizes], append_images=frames[:-1])
    if os.path.isdir(legacy):
        shutil.copyfile(ICO, os.path.join(legacy, 'app.ico'))
    print('avatar.png, avatar-sm.png, app.ico готовы')

    if args.debug:
        os.makedirs(args.debug, exist_ok=True)
        vis = np.zeros(a.shape, np.uint8)
        vis[..., 0] = (subject * 255).astype(np.uint8)
        vis[..., 1] = ((comps > 0) & ~subject).astype(np.uint8) * 255
        vis[..., 2] = (lum).astype(np.uint8)
        Image.fromarray(vis).save(os.path.join(args.debug, 'mask.png'))
        Image.fromarray(disc[..., :3]).save(os.path.join(args.debug, 'disc.png'))
        # Сборка в покое поверх тёмного фона — должна совпасть с исходником
        bg = np.full(a.shape, 6.0)
        def over(base, layer):
            al = layer[..., 3:4] / 255.0
            return base * (1 - al) + layer[..., :3] * al
        comp = over(over(over(bg, disc), ring), subj)
        base = filled.mean(axis=2)
        for sid in sparks:
            m = comps == sid
            al = (np.clip((lum - base) / np.maximum(255 - base, 1), 0, 1) * m)[..., None]
            comp = comp * (1 - al) + 255 * al
        Image.fromarray(comp.clip(0, 255).astype(np.uint8)).save(os.path.join(args.debug, 'rest.png'))
        diff = np.abs(comp - np.maximum(a, 6)).mean()
        print(f'отличие сборки в покое от исходника: {diff:.2f} (из 255)')


def write_slint(defs):
    lines = ['// Создано tools/avatar/build_avatar.py — не править руками.',
             '// Звёздочки и штрихи аватарки: центр и размер в долях холста слоёв.',
             'export global AvaLayers {',
             '    out property <[{ img: image, x: float, y: float, s: float, phase: float }]> sparks: [']
    for n, x, y, s in defs:
        lines.append(f'        {{ img: @image-url("img/ava-spark-{n}.png"), x: {x:.4f}, y: {y:.4f}, s: {s:.4f}, phase: {n * 1.37 % 6.28:.2f} }},')
    lines += ['    ];', '}', '']
    with open(os.path.normpath(os.path.join(OUT, '..', 'ava-layers.slint')), 'w', encoding='utf-8') as f:
        f.write('\n'.join(lines))


if __name__ == '__main__':
    main()
