"""Поддельный GitHub Releases для стенда отката: только localhost.

  python -I fake_github.py <порт> <папка>

В папке: releases-<repo>.json (список релизов в формате GitHub API, ссылки на файлы
вида http://127.0.0.1:<порт>/asset/<имя>) и assets/<имя>. Файл-флаг <папка>/corrupt
включает порчу отдаваемых установщиков (проверка «повреждённый пакет»), <папка>/fail —
обрыв соединения посреди файла (проверка «сбой во время скачивания»).
"""
import http.server
import json
import os
import sys

PORT = int(sys.argv[1])
ROOT = os.path.abspath(sys.argv[2])


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        sys.stdout.write("%s %s\n" % (self.command, self.path))
        sys.stdout.flush()

    def send_bytes(self, data, ctype="application/octet-stream"):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        parts = self.path.split("?")[0].strip("/").split("/")
        if len(parts) == 4 and parts[0] == "repos" and parts[3] == "releases":
            path = os.path.join(ROOT, "releases-%s.json" % parts[2])
            data = open(path, "rb").read() if os.path.isfile(path) else b"[]"
            return self.send_bytes(data, "application/json")
        # Как у GitHub: последний опубликованный стабильный (не черновик и не prerelease)
        if len(parts) == 5 and parts[0] == "repos" and parts[3] == "releases" and parts[4] == "latest":
            path = os.path.join(ROOT, "releases-%s.json" % parts[2])
            releases = json.load(open(path, encoding="utf-8")) if os.path.isfile(path) else []
            stable = [r for r in releases if not r.get("draft") and not r.get("prerelease")]
            if not stable:
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            return self.send_bytes(json.dumps(stable[0]).encode(), "application/json")
        if len(parts) == 2 and parts[0] == "asset":
            name = os.path.basename(parts[1])
            path = os.path.join(ROOT, "assets", name)
            if not os.path.isfile(path):
                self.send_response(404)
                self.end_headers()
                return
            data = open(path, "rb").read()
            if name.endswith(".exe") and os.path.exists(os.path.join(ROOT, "fail")):
                # Обрыв: заявляем полный размер, отдаём половину и закрываем соединение
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data[: len(data) // 2])
                self.wfile.flush()
                self.close_connection = True
                return
            if name.endswith(".exe") and os.path.exists(os.path.join(ROOT, "corrupt")):
                data = bytearray(data)
                data[len(data) // 2] ^= 0xFF
                data = bytes(data)
            return self.send_bytes(data)
        self.send_response(404)
        self.end_headers()


http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
