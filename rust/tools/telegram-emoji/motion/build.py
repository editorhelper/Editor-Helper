"""Сборка анимированного набора: TGS + исходные JSON + проверки + превью.

  python -X utf8 -I build.py <lucide-static/icons> <выходная папка> [имя ...]

Проверки по https://core.telegram.org/stickers: холст 512×512, 60 FPS, не длиннее 3 с,
TGS не больше 64 КБ, без выражений, масок, эффектов, изображений, текста, 3D, слияния
контуров, повторителей и звёзд-примитивов. Рендер — rlottie (тот же движок, что в Telegram):
объекты не выходят за холст ни в одном кадре, цикл стыкуется без скачка.
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import designs  # noqa: E402
from PIL import Image, ImageDraw, ImageFont  # noqa: E402
from rlottie_python import LottieAnimation  # noqa: E402

FORBIDDEN_SHAPES = {'mm': 'merge paths', 'rp': 'repeater', 'sr': 'star shape', 'gs': 'gradient stroke'}


def forbidden(node, where=''):
    bad = []
    if isinstance(node, dict):
        if 'x' in node and isinstance(node.get('x'), str):
            bad.append(f'{where}: expression')
        if node.get('masksProperties'):
            bad.append(f'{where}: mask')
        if node.get('ef'):
            bad.append(f'{where}: effect')
        if node.get('ty') in FORBIDDEN_SHAPES and 'it' not in node and where.endswith('shapes'):
            bad.append(f'{where}: {FORBIDDEN_SHAPES[node["ty"]]}')
        if node.get('ddd') == 1:
            bad.append(f'{where}: 3D')
        if node.get('ao') == 1:
            bad.append(f'{where}: auto-orient')
        if 'tm' in node and node.get('ty') in (0, 1, 2, 3, 4, 5) and isinstance(node['tm'], dict):
            bad.append(f'{where}: time remap')
        if node.get('ty') in (1, 2, 5) and 'shapes' not in node and 'ks' in node:
            bad.append(f'{where}: solid/image/text layer')
        for k, v in node.items():
            bad += forbidden(v, f'{where}.{k}' if k in ('shapes', 'it') else where)
    elif isinstance(node, list):
        for v in node:
            bad += forbidden(v, where)
    return bad


def animated_parts(data):
    """Слои, у которых что-то меняется во времени (трансформ, контур, обрезка, толщина)."""
    def has_anim(n):
        if isinstance(n, dict):
            if n.get('a') == 1:
                return True
            return any(has_anim(v) for v in n.values())
        if isinstance(n, list):
            return any(has_anim(v) for v in n)
        return False
    return [l['nm'] for l in data['layers'] if has_anim(l.get('ks')) or has_anim(l.get('shapes'))]


def render(path, frame, size):
    a = LottieAnimation.from_tgs(path)
    return a.render_pillow_frame(frame_num=frame, width=size, height=size)


def on_bg(img, bg, fg):
    """Адаптивный значок: Telegram красит его в цвет текста — имитируем по альфе."""
    base = Image.new('RGBA', img.size, bg + (255,))
    color = Image.new('RGBA', img.size, fg + (255,))
    base.paste(color, (0, 0), img.split()[3])
    return base


def main():
    icons_dir, out = sys.argv[1], sys.argv[2]
    only = set(sys.argv[3:])
    designs.ICONS = icons_dir
    tgs_dir, src_dir, prev_dir = (os.path.join(out, d) for d in ('tgs', 'source', 'preview'))
    for d in (tgs_dir, src_dir, prev_dir):
        os.makedirs(d, exist_ok=True)
    report, problems = [], []
    comps = []
    for fn in designs.ALL:
        comp = fn()
        if only and comp.name not in only:
            continue
        size = comp.save(src_dir)
        os.replace(os.path.join(src_dir, f'{comp.name}.tgs'), os.path.join(tgs_dir, f'{comp.name}.tgs'))
        data = json.load(open(os.path.join(src_dir, f'{comp.name}.json'), encoding='utf-8'))
        tgs = os.path.join(tgs_dir, f'{comp.name}.tgs')
        bad = forbidden(data)
        if size > 64 * 1024:
            bad.append(f'размер {size} > 64 КБ')
        if data['fr'] != 60 or data['w'] != 512 or data['h'] != 512 or data['op'] > 180:
            bad.append('холст/частота/длительность')
        parts = animated_parts(data)
        # Рендер всех кадров rlottie: края холста пусты, цикл без скачка
        a = LottieAnimation.from_tgs(tgs)
        total = a.lottie_animation_get_totalframe()
        frames = [a.render_pillow_frame(frame_num=i, width=128, height=128) for i in range(total)]
        edge = 0
        for f in frames:
            al = f.split()[3]
            w, h = al.size
            for box in ((0, 0, w, 1), (0, h - 1, w, h), (0, 0, 1, h), (w - 1, 0, w, h)):
                edge = max(edge, max(al.crop(box).get_flattened_data()))
        if edge > 24:
            bad.append(f'выходит за холст (альфа на краю {edge})')

        def diff(x, y):
            ax, ay = x.split()[3].get_flattened_data(), y.split()[3].get_flattened_data()
            return sum(abs(p - q) for p, q in zip(ax, ay)) / len(ax)
        steps = [diff(frames[i], frames[i + 1]) for i in range(total - 1)]
        seam = diff(frames[-1], frames[0])
        if seam > max(steps) * 1.6 + 0.5:
            bad.append(f'скачок на стыке цикла ({seam:.2f} при шаге до {max(steps):.2f})')
        moving = sum(1 for s in steps if s > 0.05)
        # Первый кадр Telegram показывает, когда анимации выключены: там должен быть весь значок
        cover = [sum(f.split()[3].get_flattened_data()) for f in frames]
        typical = sorted(cover)[len(cover) // 2]
        # У спиннера дуга по замыслу меняет длину: в первом кадре — 55% круга
        if cover[0] < typical * (0.7 if comp.name == 'loading' else 0.85):
            bad.append(f'первый кадр неполный ({cover[0] / typical:.0%} от обычного)')
        # Каждый слой должен быть виден хотя бы в одном кадре (ловит ошибки рендера rlottie)
        for lay in data['layers']:
            keep, cur = {lay['ind']}, lay
            while 'parent' in cur:
                cur = next(l for l in data['layers'] if l['ind'] == cur['parent'])
                keep.add(cur['ind'])
            solo = dict(data, layers=[dict(l, ks=dict(l['ks'], o={'a': 0, 'k': 0})) if l['ind'] != lay['ind'] else l
                                      for l in data['layers'] if l['ind'] in keep])
            sa = LottieAnimation.from_data(json.dumps(solo))
            seen = any(max(sa.render_pillow_frame(frame_num=t, width=64, height=64).split()[3].get_flattened_data()) > 0
                       for t in range(0, total, max(1, total // 12)))
            if not seen:
                bad.append(f'слой {lay["nm"]} не виден ни в одном кадре')
        report.append({'name': comp.name, 'bytes': size, 'frames': total, 'layers': len(data['layers']),
                       'animated_layers': len(parts), 'parts': parts, 'moving_frames': moving, 'problems': bad})
        if bad:
            problems.append((comp.name, bad))
        comps.append((comp.name, frames, total))
        # Покадровая лента: 12 моментов цикла на тёмном и светлом
        strip = Image.new('RGBA', (12 * 96, 2 * 96), (0, 0, 0, 0))
        for j in range(12):
            f = frames[int(j * total / 12)].resize((96, 96), Image.LANCZOS)
            strip.paste(on_bg(f, (23, 24, 28), (255, 255, 255)), (j * 96, 0))
            strip.paste(on_bg(f, (255, 255, 255), (20, 20, 20)), (j * 96, 96))
        strip.save(os.path.join(prev_dir, f'{comp.name}-strip.png'))
        # Анимированное превью (GIF 30 к/с) на тёмном фоне
        gif = [on_bg(frames[i].resize((128, 128), Image.LANCZOS), (23, 24, 28), (255, 255, 255)).convert('P', palette=Image.ADAPTIVE)
               for i in range(0, total, 2)]
        gif[0].save(os.path.join(prev_dir, f'{comp.name}.gif'), save_all=True, append_images=gif[1:], duration=33, loop=0, disposal=2)
        print(f'{comp.name:10s} {size:6d} B  слоёв {len(data["layers"]):2d}, движутся {len(parts):2d}  {"OK" if not bad else bad}')

    # Общий лист: значок в покое (кадр 40% цикла) на тёмной и светлой теме + малые размеры
    if comps and not only:
        cols = 11
        rows = (len(comps) + cols - 1) // cols
        cell = 120
        try:
            font = ImageFont.truetype('segoeui.ttf', 13)
        except OSError:
            font = ImageFont.load_default()
        for theme, bg, fg, tc in (('dark', (23, 24, 28), (255, 255, 255), (150, 150, 150)), ('light', (255, 255, 255), (20, 20, 20), (110, 110, 110))):
            sheet = Image.new('RGBA', (cols * cell, rows * (cell + 34)), bg + (255,))
            d = ImageDraw.Draw(sheet)
            for i, (name, frames, total) in enumerate(comps):
                f = frames[int(total * 0.4)]
                x, y = (i % cols) * cell, (i // cols) * (cell + 34)
                sheet.paste(on_bg(f.resize((84, 84), Image.LANCZOS), bg, fg), (x + 18, y + 10))
                # Как в строке текста: 20 и 28 px
                for k, s in enumerate((20, 28)):
                    sheet.paste(on_bg(f.resize((s, s), Image.LANCZOS), bg, fg), (x + 30 + k * 34, y + 98))
                d.text((x + 10, y + cell + 12), name, fill=tc, font=font)
            sheet.save(os.path.join(out, f'sheet-{theme}.png'))
        # Анимированный лист всего набора
        frames_out = []
        for t in range(0, 180, 2):
            sheet = Image.new('RGBA', (cols * 96, rows * 96), (23, 24, 28, 255))
            for i, (name, frames, total) in enumerate(comps):
                f = frames[t % total].resize((80, 80), Image.LANCZOS)
                sheet.paste(on_bg(f, (23, 24, 28), (255, 255, 255)), ((i % cols) * 96 + 8, (i // cols) * 96 + 8))
            frames_out.append(sheet.convert('P', palette=Image.ADAPTIVE))
        frames_out[0].save(os.path.join(out, 'sheet-animated.gif'), save_all=True, append_images=frames_out[1:], duration=33, loop=0)
    json.dump(report, open(os.path.join(out, 'report.json'), 'w', encoding='utf-8'), ensure_ascii=False, indent=1)
    print(f'\nвсего {len(report)}, с проблемами {len(problems)}')
    for n, b in problems:
        print(' ', n, b)


if __name__ == '__main__':
    main()
