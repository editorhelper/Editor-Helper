"""Публикует анимированный набор Editor Helper через Bot API и сохраняет настоящие ID.

  TELEGRAM_BOT_TOKEN=... EDITORHELPER_OWNER_TELEGRAM_ID=... python3 publish.py <папка tgs> <emoji.json>

Набор `editorhelper_icons_by_<бот>` (custom_emoji, адаптивный: Telegram красит значки в цвет
текста) уже создан владельцем бота. Анимированные TGS добавляются в него по одному
(addStickerToSet, с паузами и повтором при ограничении частоты); прерванный запуск
продолжается с того места. Изменившиеся файлы заменяются (replaceStickerInSet). Когда все
анимированные значки на месте, прежние статичные значки удаляются из набора.
Токен берётся из окружения и никуда не выводится. На выходе — emoji.json: имя → настоящий
custom_emoji_id, проверенный через getCustomEmojiStickers, плюс псевдонимы для бота.
"""
import hashlib
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import socket

# На VPS IPv6 до api.telegram.org может висеть до тайм-аута: только IPv4
_getaddrinfo = socket.getaddrinfo
socket.getaddrinfo = lambda host, port, family=0, *a, **k: _getaddrinfo(host, port, socket.AF_INET, *a, **k)

TOKEN = os.environ['TELEGRAM_BOT_TOKEN'].strip()
OWNER = int(os.environ['EDITORHELPER_OWNER_TELEGRAM_ID'].strip())
API = os.environ.get('TELEGRAM_API_BASE', 'https://api.telegram.org').rstrip('/')
TITLE = 'Editor Helper · Motion'

# Имя значка → эмодзи-заменитель (виден без поддержки кастомных эмодзи и задаёт поиск)
PACK = [
    ('logo', '🧩'), ('download', '⬇️'), ('install', '📦'), ('update', '🔄'), ('settings', '⚙️'), ('support', '🎧'),
    ('success', '✅'), ('error', '❌'), ('warning', '⚠️'), ('security', '🛡'), ('user', '👤'), ('info', 'ℹ️'),
    ('loading', '⏳'), ('back', '⬅️'), ('message', '💬'), ('ticket', '🎫'), ('inbox', '📥'), ('faq', '❓'),
    ('devices', '💻'), ('key', '🔑'), ('clock', '🕒'), ('note', '📝'), ('users', '👥'), ('close', '✖️'),
    ('send', '📨'), ('sparkles', '✨'), ('search', '🔍'), ('list', '📋'), ('paperclip', '📎'), ('plugin', '🧱'),
    ('bug', '🐞'), ('ban', '🚫'), ('lock', '🔒'),
]

# Названия, которыми пользуется бот (telegram/theme.rs), → значок набора
ALIASES = {
    'new_ticket': 'message', 'my_tickets': 'inbox', 'auth': 'key', 'subscription': 'security', 'staff': 'support',
    'reopen': 'update', 'refresh': 'update', 'reply': 'send', 'mail': 'send', 'take': 'user', 'transfer': 'users',
    'status': 'list', 'audit': 'list', 'menu': 'logo', 'attachment': 'paperclip', 'other': 'message', 'cancel': 'close',
    'done': 'success',
}


def call(method, fields=None, files=None):
    url = f'{API}/bot{TOKEN}/{method}'
    if files:
        boundary = uuid.uuid4().hex
        body = b''
        for k, v in (fields or {}).items():
            body += f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode()
        for k, path in files.items():
            body += (f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"; filename="{os.path.basename(path)}"\r\n'
                     f'Content-Type: application/x-tgsticker\r\n\r\n').encode() + open(path, 'rb').read() + b'\r\n'
        body += f'--{boundary}--\r\n'.encode()
        req = urllib.request.Request(url, data=body, headers={'Content-Type': f'multipart/form-data; boundary={boundary}'})
    else:
        req = urllib.request.Request(url, data=urllib.parse.urlencode(fields or {}).encode())
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        return json.load(e)


def patient(method, fields, files=None, max_wait=900):
    """Вызов с ожиданием при «Too Many Requests»; дольше max_wait — вернуть ошибку."""
    while True:
        r = call(method, fields, files)
        wait = (r.get('parameters') or {}).get('retry_after')
        if r.get('ok') or not wait or wait > max_wait:
            return r
        print(f'  {method}: ждём {wait} с по требованию Telegram')
        time.sleep(wait + 1)


def sticker(name, emoji):
    return json.dumps({'sticker': 'attach://f', 'format': 'animated', 'emoji_list': [emoji], 'keywords': [name, 'editor helper']},
                      ensure_ascii=False)


def main():
    src, out = sys.argv[1], sys.argv[2]
    me = call('getMe')['result']
    set_name = f"editorhelper_icons_by_{me['username']}"
    path = lambda n: os.path.join(src, f'{n}.tgs')
    digest = lambda n: hashlib.sha256(open(path(n), 'rb').read()).hexdigest()
    saved = json.load(open(out, encoding='utf-8')) if os.path.exists(out) else {}
    hashes = saved.get('hashes', {})

    st = call('getStickerSet', {'name': set_name})
    if not st.get('ok'):
        print('набор не найден:', st.get('description'))
        sys.exit(1)
    animated = [s for s in st['result']['stickers'] if s.get('is_animated')]
    # Уже добавленные: заменить изменившиеся файлы
    for (n, e), s in zip(PACK, animated):
        if hashes.get(n) and hashes[n] != digest(n):
            r = patient('replaceStickerInSet', {'user_id': OWNER, 'name': set_name, 'old_sticker': s['file_id'], 'sticker': sticker(n, e)},
                        {'f': path(n)})
            print('replaceStickerInSet', n, r.get('ok'), r.get('description', ''))
        hashes[n] = digest(n)
    # Недостающие — по одному, с паузой
    for n, e in PACK[len(animated):]:
        r = patient('addStickerToSet', {'user_id': OWNER, 'name': set_name, 'sticker': sticker(n, e)}, {'f': path(n)})
        print('addStickerToSet', n, r.get('ok'), r.get('description', ''))
        if not r.get('ok'):
            json.dump(dict(saved, hashes=hashes), open(out, 'w', encoding='utf-8'), ensure_ascii=False, indent=2)
            print('остановлено, запустите позже — продолжится с этого значка')
            sys.exit(2)
        hashes[n] = digest(n)
        time.sleep(1.5)

    st = call('getStickerSet', {'name': set_name})['result']
    animated = [s for s in st['stickers'] if s.get('is_animated')]
    if len(animated) != len(PACK):
        print(f'в наборе {len(animated)} анимированных из {len(PACK)}')
        sys.exit(3)
    # Все анимированные на месте — старые статичные значки больше не нужны
    for s in st['stickers']:
        if not s.get('is_animated') and not s.get('is_video'):
            r = patient('deleteStickerFromSet', {'sticker': s['file_id']})
            if not r.get('ok'):
                print('deleteStickerFromSet:', r.get('description'))
            time.sleep(0.5)
    if st.get('title') != TITLE:
        patient('setStickerSetTitle', {'name': set_name, 'title': TITLE})
    st = call('getStickerSet', {'name': set_name})['result']
    animated = [s for s in st['stickers'] if s.get('is_animated')]
    ids = {n: {'id': s['custom_emoji_id'], 'emoji': s.get('emoji') or e} for (n, e), s in zip(PACK, animated)}
    check = call('getCustomEmojiStickers', {'custom_emoji_ids': json.dumps([v['id'] for v in ids.values()])})
    got = {s['custom_emoji_id']: s for s in check.get('result', [])}
    missing = [n for n, v in ids.items() if v['id'] not in got]
    not_animated = [n for n, v in ids.items() if v['id'] in got and not got[v['id']].get('is_animated')]
    not_adaptive = [n for n, v in ids.items() if v['id'] in got and not got[v['id']].get('needs_repainting')]
    icons = dict(ids)
    for alias, target in ALIASES.items():
        icons[alias] = ids[target]
    result = {'set': set_name, 'title': st['title'], 'format': 'animated', 'count': len(st['stickers']), 'icons': icons,
              'aliases': ALIASES, 'hashes': hashes}
    json.dump(result, open(out, 'w', encoding='utf-8'), ensure_ascii=False, indent=2)
    print(f'набор {set_name}: всего {len(st["stickers"])}, анимированных {len(animated)}; getCustomEmojiStickers нашёл {len(got)}; '
          f'не найдено {missing}; не анимированы {not_animated}; не адаптивны {not_adaptive}')


if __name__ == '__main__':
    main()
