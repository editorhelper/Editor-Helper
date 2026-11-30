"""Создаёт набор кастомных эмодзи Editor Helper через Bot API и сохраняет их ID.

  TELEGRAM_BOT_TOKEN=... EDITORHELPER_OWNER_TELEGRAM_ID=... python3 create_set.py <папка со значками> <выход.json>

Токен берётся только из окружения и никуда не выводится. Набор создаётся от имени
владельца бота (user_id — его Telegram ID, он должен был запускать бота), адаптивным
(needs_repainting): значки перекрашиваются в цвет текста. Повторный запуск набор не
пересоздаёт, а только перечитывает ID. Значки, которых в наборе ещё нет, добавляются.
"""
import json
import os
import sys
import urllib.parse
import urllib.request
import uuid

TOKEN = os.environ['TELEGRAM_BOT_TOKEN'].strip()
OWNER = int(os.environ['EDITORHELPER_OWNER_TELEGRAM_ID'].strip())
API = os.environ.get('TELEGRAM_API_BASE', 'https://api.telegram.org').rstrip('/')
TITLE = 'Editor Helper · Icons'


def call(method, fields=None, files=None):
    url = f'{API}/bot{TOKEN}/{method}'
    if files:
        boundary = uuid.uuid4().hex
        body = b''
        for k, v in (fields or {}).items():
            body += f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode()
        for k, path in files.items():
            data = open(path, 'rb').read()
            body += f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"; filename="{os.path.basename(path)}"\r\nContent-Type: image/png\r\n\r\n'.encode() + data + b'\r\n'
        body += f'--{boundary}--\r\n'.encode()
        req = urllib.request.Request(url, data=body, headers={'Content-Type': f'multipart/form-data; boundary={boundary}'})
    else:
        req = urllib.request.Request(url, data=urllib.parse.urlencode(fields or {}).encode())
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        return json.load(e)


def main():
    src, out = sys.argv[1], sys.argv[2]
    manifest = json.load(open(os.path.join(src, 'manifest.json'), encoding='utf-8'))
    me = call('getMe')['result']
    name = f"editorhelper_icons_by_{me['username']}"
    existing = call('getStickerSet', {'name': name})
    if not existing.get('ok'):
        stickers, files = [], {}
        for i, e in enumerate(manifest):
            key = f'f{i}'
            files[key] = os.path.join(src, e['file'])
            stickers.append({'sticker': f'attach://{key}', 'format': 'static', 'emoji_list': [e['emoji']], 'keywords': [e['name'].replace('_', ' ')]})
        r = call('createNewStickerSet', {
            'user_id': OWNER, 'name': name, 'title': TITLE, 'sticker_type': 'custom_emoji',
            'needs_repainting': 'true', 'stickers': json.dumps(stickers, ensure_ascii=False),
        }, files)
        print('createNewStickerSet:', r.get('ok'), r.get('description', ''))
        if not r.get('ok'):
            sys.exit(1)
        existing = call('getStickerSet', {'name': name})
    have = existing['result']['stickers']
    # Новые значки (появились в манифесте позже) — дописываем в конец набора
    for e in manifest[len(have):]:
        r = call('addStickerToSet', {'user_id': OWNER, 'name': name,
                                     'sticker': json.dumps({'sticker': 'attach://f', 'format': 'static', 'emoji_list': [e['emoji']], 'keywords': [e['name'].replace('_', ' ')]})},
                 {'f': os.path.join(src, e['file'])})
        print('addStickerToSet', e['name'], r.get('ok'), r.get('description', ''))
    st = call('getStickerSet', {'name': name})['result']
    ids = {}
    for e, s in zip(manifest, st['stickers']):
        ids[e['name']] = {'id': s['custom_emoji_id'], 'emoji': s.get('emoji') or e['emoji']}
    # Проверка: Telegram знает каждый ID как кастомный эмодзи
    check = call('getCustomEmojiStickers', {'custom_emoji_ids': json.dumps([v['id'] for v in ids.values()])})
    known = {s['custom_emoji_id'] for s in check.get('result', [])}
    missing = [k for k, v in ids.items() if v['id'] not in known]
    result = {'set': name, 'title': st['title'], 'needs_repainting': st.get('needs_repainting'), 'icons': ids}
    json.dump(result, open(out, 'w', encoding='utf-8'), ensure_ascii=False, indent=2)
    print(f"набор {name}: {len(ids)} значков, адаптивный: {st.get('needs_repainting')}, проверено getCustomEmojiStickers: {len(known)}, не найдено: {missing}")


if __name__ == '__main__':
    main()
