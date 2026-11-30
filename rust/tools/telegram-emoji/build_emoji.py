"""Набор кастомных эмодзи Editor Helper для Telegram-бота.

  python -I build_emoji.py <папка lucide-static/icons> <выходная папка>

Значки — из Lucide (лицензия ISC, https://lucide.dev): тонкая линия одного цвета. Набор
создаётся адаптивным (needs_repainting): в сообщениях Telegram перекрашивает значки в цвет
текста — чёрные на светлой теме, белые на тёмной. Поэтому рисуем белым на прозрачном.

Требования Telegram к статичному кастомному эмодзи: PNG/WEBP ровно 100×100.
На выходе: <имя>.png для каждого значка и manifest.json (порядок = порядок в наборе).
"""
import json
import os
import re
import shutil
import subprocess
import sys

# Смысловое имя → (иконка Lucide, эмодзи-подмена). Подмена видна там, где кастомный эмодзи
# не показывается (уведомления, клиенты без поддержки), и задаёт поиск по набору.
ICONS = [
    ('logo', 'puzzle', '🧩'),
    ('sparkles', 'sparkles', '✨'),
    ('support', 'headset', '🎧'),
    ('ticket', 'ticket', '🎫'),
    ('new_ticket', 'message-square-plus', '📝'),
    ('my_tickets', 'inbox', '📥'),
    ('faq', 'circle-help', '❓'),
    ('download', 'download', '⬇️'),
    ('update', 'circle-arrow-up', '🆙'),
    ('success', 'circle-check', '✅'),
    ('error', 'circle-x', '❌'),
    ('warning', 'triangle-alert', '⚠️'),
    ('info', 'info', 'ℹ️'),
    ('back', 'arrow-left', '⬅️'),
    ('settings', 'settings', '⚙️'),
    ('auth', 'key-round', '🔑'),
    ('lock', 'lock-keyhole', '🔒'),
    ('subscription', 'badge-check', '☑️'),
    ('user', 'user-round', '👤'),
    ('users', 'users-round', '👥'),
    ('devices', 'monitor-smartphone', '📱'),
    ('close', 'check-check', '✔️'),
    ('reopen', 'rotate-ccw', '🔄'),
    ('reply', 'reply', '↩️'),
    ('staff', 'messages-square', '💬'),
    ('note', 'notebook-pen', '🗒'),
    ('take', 'user-check', '🙋'),
    ('transfer', 'arrow-right-left', '🔁'),
    ('status', 'list-checks', '📋'),
    ('clock', 'clock', '🕒'),
    ('attachment', 'paperclip', '📎'),
    ('audit', 'scroll-text', '📜'),
    ('search', 'search', '🔍'),
    ('ban', 'ban', '🚫'),
    ('menu', 'layout-grid', '🔲'),
    ('refresh', 'refresh-cw', '🔃'),
    ('install', 'package', '📦'),
    ('plugin', 'blocks', '🧱'),
    ('bug', 'bug', '🐞'),
    ('other', 'ellipsis', '💭'),
    ('cancel', 'x', '✖️'),
    ('mail', 'send', '📨'),
]
SIZE = 100
STROKE = 2.0       # в единицах Lucide (холст 24): на 100 px это ~8 px — читается и в строке


def main():
    icons_dir, out = sys.argv[1], sys.argv[2]
    resvg = shutil.which('resvg') or os.path.expanduser(r'~/.claude-tools/resvg/resvg.exe')
    os.makedirs(out, exist_ok=True)
    manifest = []
    for name, icon, emoji in ICONS:
        src = os.path.join(icons_dir, f'{icon}.svg')
        svg = open(src, encoding='utf-8').read()
        # Белая линия; поле 2 из 24 вокруг, чтобы значок не упирался в край строки
        svg = svg.replace('stroke="currentColor"', 'stroke="#FFFFFF"')
        svg = re.sub(r'stroke-width="[^"]+"', f'stroke-width="{STROKE}"', svg)
        svg = re.sub(r'viewBox="[^"]+"', 'viewBox="-1.5 -1.5 27 27"', svg)
        svg = re.sub(r'(<svg[^>]*?)\s(width|height)="[^"]+"', r'\1', svg)
        svg = re.sub(r'(<svg[^>]*?)\s(width|height)="[^"]+"', r'\1', svg)
        tmp = os.path.join(out, f'{name}.svg')
        open(tmp, 'w', encoding='utf-8').write(svg)
        png = os.path.join(out, f'{name}.png')
        subprocess.run([resvg, '-w', str(SIZE), '-h', str(SIZE), tmp, png], check=True)
        os.remove(tmp)
        manifest.append({'name': name, 'lucide': icon, 'emoji': emoji, 'file': f'{name}.png'})
    with open(os.path.join(out, 'manifest.json'), 'w', encoding='utf-8') as f:
        json.dump(manifest, f, ensure_ascii=False, indent=2)
    print(f'{len(manifest)} значков в {out}')


if __name__ == '__main__':
    main()
