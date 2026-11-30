"""Мини-библиотека для анимаций Lottie/TGS под Telegram: слои, ключевые кадры, формы.

Координаты задаются в сетке значка 24×24 (как у Lucide) и переводятся в холст 512×512.
Только то, что разрешает Telegram: фигуры, обводки, заливки, Trim Paths, трансформации
слоёв и групп, морфинг контура. Без выражений, масок, эффектов, текста и изображений.
"""
import gzip
import json
import math
import os

from svgelements import SVG, Circle, Rect, Path, Move, Close, Line, CubicBezier, QuadraticBezier, Arc

SIZE = 512
K = 17.5                    # 1 единица сетки 24 → 17.5 px
OFF = (SIZE - 24 * K) / 2   # поле 46 px со всех сторон
SW = 2.1 * K                # толщина линии ~37 px: при 20 px на экране это ~1.5 px
WHITE = [1, 1, 1, 1]        # адаптивный набор: Telegram перекрашивает в цвет текста
FPS = 60


def px(x, y):
    return [OFF + x * K, OFF + y * K]


# ---------------------------------------------------------------- ключевые кадры

# Кривые: (выход из ключа, вход в следующий), как cubic-bezier(o.x, o.y, i.x, i.y)
EASE = {
    'lin': ((0, 0), (1, 1)),
    'io': ((0.45, 0), (0.25, 1)),        # плавно разогнаться и мягко встать
    'soft': ((0.33, 0), (0.67, 1)),      # симметричная, для дыхания
    'out': ((0.12, 0.7), (0.25, 1)),     # резкий старт, долгое торможение
    'in': ((0.55, 0), (0.9, 0.45)),      # разгон перед ударом
    'back': ((0.34, 1.56), (0.64, 1)),   # перелёт и возврат
    'snap': ((0.2, 0.9), (0.1, 1)),      # щелчок
    'anti': ((0.36, 0), (0.66, -0.56)),  # замах назад перед движением
}


def _vec(v):
    return v if isinstance(v, list) else [v]


def anim(keys):
    """keys: [(кадр, значение, кривая до следующего ключа)]; 'hold' — скачок без перехода."""
    if len(keys) == 1:
        return {'a': 0, 'k': keys[0][1]}
    out = []
    for i, key in enumerate(keys):
        t, v = key[0], key[1]
        ease = key[2] if len(key) > 2 else 'io'
        kf = {'t': t, 's': _vec(v) if not isinstance(v, dict) else [v]}
        if i < len(keys) - 1:
            if ease == 'hold':
                kf['h'] = 1
            else:
                (ox, oy), (ix, iy) = EASE[ease]
                n = 1 if isinstance(v, dict) else len(_vec(v))
                kf['o'] = {'x': [ox] * n, 'y': [oy] * n}
                kf['i'] = {'x': [ix] * n, 'y': [iy] * n}
        out.append(kf)
    return {'a': 1, 'k': out}


def prop(v):
    if isinstance(v, dict) and 'a' in v:
        return v
    return {'a': 0, 'k': v}


# ---------------------------------------------------------------- формы (в сетке 24)

def path_shape(verts, ins=None, outs=None, closed=False):
    n = len(verts)
    return {'c': closed, 'v': [list(v) for v in verts], 'i': ins or [[0, 0]] * n, 'o': outs or [[0, 0]] * n}


def sh(shape):
    """Контур; shape — словарь формы или анимация anim([...]) из таких словарей."""
    return {'ty': 'sh', 'ks': shape if 'a' in shape else {'a': 0, 'k': shape}}


def poly(*pts, closed=False):
    return path_shape([px(*p) for p in pts], closed=closed)


def line(x1, y1, x2, y2):
    return sh(poly((x1, y1), (x2, y2)))


def arc_shape(cx, cy, r, a0, a1):
    """Дуга окружности (градусы, 0 — вправо, по часовой — вниз) кривыми Безье."""
    segs = max(1, math.ceil(abs(a1 - a0) / 90))
    step = (a1 - a0) / segs
    verts, ins, outs = [], [], []
    k = 4 / 3 * math.tan(math.radians(step) / 4) * r * K
    for i in range(segs + 1):
        a = math.radians(a0 + step * i)
        x, y = px(cx + r * math.cos(a), cy + r * math.sin(a))
        tx, ty = -math.sin(a), math.cos(a)
        verts.append([x, y])
        ins.append([-tx * k, -ty * k] if i > 0 else [0, 0])
        outs.append([tx * k, ty * k] if i < segs else [0, 0])
    return path_shape(verts, ins, outs)


def arc(cx, cy, r, a0, a1):
    return sh(arc_shape(cx, cy, r, a0, a1))


def ellipse(cx, cy, r):
    return {'ty': 'el', 'p': prop(px(cx, cy)), 's': prop([2 * r * K, 2 * r * K])}


def rect(x, y, w, h, rx=0):
    return {'ty': 'rc', 'p': prop(px(x + w / 2, y + h / 2)), 's': prop([w * K, h * K]), 'r': prop(rx * K)}


def star4_shape(cx, cy, R, pinch=0.18):
    """Четырёхлучевая искра с вогнутыми гранями."""
    verts, ins, outs = [], [], []
    for i in range(4):
        a = math.radians(-90 + 90 * i)
        x, y = px(cx + R * math.cos(a), cy + R * math.sin(a))
        c = px(cx, cy)
        dx, dy = (c[0] - x) * (1 - pinch), (c[1] - y) * (1 - pinch)
        verts.append([x, y])
        ins.append([dx, dy])
        outs.append([dx, dy])
    return path_shape(verts, ins, outs, closed=True)


# ---------------------------------------------------------------- элементы Lucide

class Elem:
    """Один элемент SVG Lucide: его формы (в px), вид (линия/точка) и центр (в сетке)."""

    def __init__(self, items, kind, box):
        self.items, self.kind, self.box = items, kind, box

    @property
    def center(self):
        x0, y0, x1, y1 = self.box
        return ((x0 + x1) / 2, (y0 + y1) / 2)


def _bbox(points):
    xs, ys = [p[0] for p in points], [p[1] for p in points]
    return (min(xs), min(ys), max(xs), max(ys))


def icon(icons_dir, name):
    svg = SVG.parse(os.path.join(icons_dir, f'{name}.svg'))
    out = []
    for e in svg.elements():
        if isinstance(e, Circle):
            cx, cy, r = float(e.cx), float(e.cy), float(e.rx)
            if r < 0.8:   # «точка» Lucide — круг с заливкой
                out.append(Elem([ellipse(cx, cy, 1.05)], 'dot', (cx - 1, cy - 1, cx + 1, cy + 1)))
            else:
                out.append(Elem([ellipse(cx, cy, r)], 'stroke', (cx - r, cy - r, cx + r, cy + r)))
            continue
        if isinstance(e, Rect):
            x, y, w, h = float(e.x), float(e.y), float(e.width), float(e.height)
            out.append(Elem([rect(x, y, w, h, float(e.rx or 0))], 'stroke', (x, y, x + w, y + h)))
            continue
        if not hasattr(e, 'segments') or e.__class__.__name__ in ('SVG', 'Group'):
            continue
        try:
            p = Path(e)
        except Exception:
            continue
        shapes, pts_all = [], []
        verts, ins, outs, closed = [], [], [], False

        def flush():
            nonlocal verts, ins, outs, closed
            if len(verts) >= 2:
                # Замкнутый контур: последняя точка совпадает с первой — сливаем
                if closed and abs(verts[-1][0] - verts[0][0]) < 0.01 and abs(verts[-1][1] - verts[0][1]) < 0.01:
                    ins[0] = ins[-1]
                    verts, ins, outs = verts[:-1], ins[:-1], outs[:-1]
                shapes.append(path_shape([px(*v) for v in verts], [[a * K, b * K] for a, b in ins], [[a * K, b * K] for a, b in outs], closed))
            verts, ins, outs, closed = [], [], [], False

        for seg in p:
            if isinstance(seg, Move):
                flush()
                verts, ins, outs = [[seg.end.x, seg.end.y]], [[0, 0]], [[0, 0]]
                continue
            if isinstance(seg, Close):
                if verts and (abs(verts[-1][0] - verts[0][0]) > 0.01 or abs(verts[-1][1] - verts[0][1]) > 0.01):
                    verts.append([verts[0][0], verts[0][1]])
                    ins.append([0, 0])
                    outs.append([0, 0])
                closed = True
                flush()
                continue
            curves = []
            if isinstance(seg, Line):
                curves = [(seg.start, seg.start, seg.end, seg.end)]
            elif isinstance(seg, CubicBezier):
                curves = [(seg.start, seg.control1, seg.control2, seg.end)]
            elif isinstance(seg, QuadraticBezier):
                s, c, e2 = seg.start, seg.control, seg.end
                curves = [(s, s + (c - s) * (2 / 3), e2 + (c - e2) * (2 / 3), e2)]
            elif isinstance(seg, Arc):
                curves = [(c.start, c.control1, c.control2, c.end) for c in seg.as_cubic_curves()]
            for s, c1, c2, e2 in curves:
                if not verts:
                    verts, ins, outs = [[s.x, s.y]], [[0, 0]], [[0, 0]]
                outs[-1] = [c1.x - s.x, c1.y - s.y]
                verts.append([e2.x, e2.y])
                ins.append([c2.x - e2.x, c2.y - e2.y])
                outs.append([0, 0])
                pts_all += [[s.x, s.y], [e2.x, e2.y]]
        flush()
        if not shapes:
            continue
        # rlottie (движок Telegram) не рисует группу, где замкнутый контур идёт перед открытым,
        # начинающимся в той же точке (гарнитура Lucide): открытые контуры — первыми
        shapes.sort(key=lambda s: s['c'])
        box = _bbox(pts_all)
        # «M12 17h.01» — точка круглым концом линии: делаем настоящим кругом
        if box[2] - box[0] < 0.1 and box[3] - box[1] < 0.1:
            cx, cy = (box[0] + box[2]) / 2, (box[1] + box[3]) / 2
            out.append(Elem([ellipse(cx, cy, 1.05)], 'dot', (cx - 1, cy - 1, cx + 1, cy + 1)))
        else:
            out.append(Elem([{'ty': 'sh', 'ks': {'a': 0, 'k': s}} for s in shapes], 'stroke', box))
    return out


# ---------------------------------------------------------------- группы и слои

def group(items, *, fill=False, width=1.0, trim=None, opacity=100, scale=100, pivot=(12, 12)):
    """Группа фигур с обводкой (или заливкой). trim — dict(s=, e=, o=) значений или анимаций."""
    if isinstance(items, Elem):
        fill = fill or items.kind == 'dot'
        items = items.items
    it = list(items)
    if trim:
        it.append({'ty': 'tm', 's': prop(trim.get('s', 0)), 'e': prop(trim.get('e', 100)), 'o': prop(trim.get('o', 0)), 'm': 1})
    if fill:
        it.append({'ty': 'fl', 'c': prop(WHITE), 'o': prop(100), 'r': 1})
    else:
        w = width if isinstance(width, dict) else SW * width
        it.append({'ty': 'st', 'c': prop(WHITE), 'o': prop(100), 'w': prop(w), 'lc': 2, 'lj': 2, 'ml': 4})
    pv = px(*pivot)
    sc = scale if isinstance(scale, dict) else [scale, scale]
    it.append({'ty': 'tr', 'p': prop(pv), 'a': prop(pv), 's': prop(sc), 'r': prop(0), 'o': prop(opacity), 'sk': prop(0), 'sa': prop(0)})
    return {'ty': 'gr', 'it': it}


class Comp:
    def __init__(self, name, frames):
        self.name, self.T, self.layers = name, frames, []

    def layer(self, name, groups, pivot=(12, 12), p=None, r=None, s=None, o=None, parent=None):
        """Слой с собственным движением. p — смещения в сетке [(кадр, [dx, dy], кривая)],
        r — градусы, s — проценты (число или [x, y]), o — непрозрачность."""
        ind = len(self.layers) + 1
        pv = px(*pivot)
        if p:
            pos = anim([(k[0], [pv[0] + k[1][0] * K, pv[1] + k[1][1] * K], *k[2:]) for k in p])
        else:
            pos = prop(pv)
        # Дочерний слой живёт в локальных координатах родителя; у родителя опорная точка и
        # положение в покое совпадают, поэтому локальные координаты = координаты холста
        scale = None
        if s is not None:
            scale = anim([(k[0], k[1] if isinstance(k[1], list) else [k[1], k[1]], *k[2:]) for k in s]) if isinstance(s, list) else prop([s, s])
        lay = {
            'ddd': 0, 'ind': ind, 'ty': 4, 'nm': name, 'sr': 1,
            'ks': {
                'o': anim(o) if isinstance(o, list) else prop(o if o is not None else 100),
                'r': anim(r) if isinstance(r, list) else prop(r or 0),
                'p': pos,
                'a': prop(pv),
                's': scale or prop([100, 100]),
            },
            'ao': 0, 'shapes': groups if isinstance(groups, list) else [groups],
            'ip': 0, 'op': self.T, 'st': 0, 'bm': 0,
        }
        if parent is not None:
            lay['parent'] = parent.ind
        self.layers.append(lay)
        return _Ref(ind, pivot, pv)

    def json(self):
        # Первый слой в списке рисуется сверху: верхними объявляем детали
        return {'v': '5.7.4', 'fr': FPS, 'ip': 0, 'op': self.T, 'w': SIZE, 'h': SIZE, 'nm': self.name, 'ddd': 0,
                'assets': [], 'layers': list(reversed(self.layers)), 'tgs': 1}

    def save(self, folder):
        data = _round(self.json())
        raw = json.dumps(data, separators=(',', ':')).encode()
        os.makedirs(folder, exist_ok=True)
        with open(os.path.join(folder, f'{self.name}.json'), 'wb') as f:
            f.write(json.dumps(data, ensure_ascii=False, indent=1).encode())
        tgs = gzip.compress(raw, 9)
        with open(os.path.join(folder, f'{self.name}.tgs'), 'wb') as f:
            f.write(tgs)
        return len(tgs)


class _Ref:
    def __init__(self, ind, pivot, pv):
        self.ind, self.pivot, self.anchor_px = ind, pivot, pv


def _round(v):
    if isinstance(v, float):
        r = round(v, 2)
        return int(r) if r == int(r) else r
    if isinstance(v, list):
        return [_round(x) for x in v]
    if isinstance(v, dict):
        return {k: _round(x) for k, x in v.items()}
    return v
