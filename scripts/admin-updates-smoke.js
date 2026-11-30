// Дымовая проверка раздела «Управление обновлениями» веб-админки без браузера:
// скрипт страницы выполняется в node с упрощённым DOM, на ответе в формате
// /admin/api/updates. Проверяется, что отрисовка не падает, данные из ответа выводятся
// как текст (не как разметка) и кнопки включаются по состоянию.
//   node scripts/admin-updates-smoke.js
'use strict';
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const html = fs.readFileSync(path.join(__dirname, '..', 'Editor Helper Server', 'EditorHelper.Server', 'wwwroot', 'index.html'), 'utf8');
const script = html.match(/<script>([\s\S]*)<\/script>/)[1];

class El {
  constructor(tag) { this.tag = tag; this.children = []; this._text = ''; this.className = ''; this.disabled = false; this.style = {}; this.value = ''; this.classList = { add() {}, remove() {}, contains() { return false; } }; }
  set textContent(v) { this._text = String(v); this.children = []; }
  get textContent() { return this._text + this.children.map(c => c.textContent).join(' '); }
  set innerHTML(v) { if (v !== '') throw new Error('innerHTML с разметкой в разделе обновлений: ' + v); this.children = []; this._text = ''; }
  get innerHTML() { return this.textContent; }
  appendChild(c) { this.children.push(c); return c; }
  append(...cs) { cs.forEach(c => this.children.push(c)); }
  addEventListener() {}
  focus() {}
  scrollIntoView() {}
  querySelectorAll() { return []; }
  querySelector() { return new El('div'); }
  setAttribute() {}
  toggle() {}
}
const ids = {};
const document = {
  getElementById: id => (ids[id] = ids[id] || new El('div')),
  createElement: tag => new El(tag),
  querySelectorAll: () => [],
  addEventListener() {},
};
const store = () => { const m = {}; return { getItem: k => m[k] || null, setItem: (k, v) => { m[k] = String(v); }, removeItem: k => { delete m[k]; } }; };
const posted = [];
const ctx = {
  document, console, setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, clearInterval() {},
  sessionStorage: store(), localStorage: store(), location: { hash: '' },
  crypto: { getRandomValues: a => a }, btoa: s => Buffer.from(s, 'binary').toString('base64'),
  confirm: () => true, prompt: () => '0.6.0-beta.11', FormData: class {}, URLSearchParams,
  fetch: async (url, opts) => { posted.push([url, opts && opts.method, opts && opts.body]); return { ok: true, status: 200, text: async () => (url.endsWith('/updates') ? JSON.stringify(sample) : '[]') }; },
};
ctx.window = ctx;
const evil = '<img src=x onerror=alert(1)>';
const sample = {
  seq: 7, keyConfigured: true, keyTrusted: true, rollbackFloor: '0.6.0-beta.10', history: [{ at: '2026-11-23T10:00:00Z', actor: 1, channel: 'beta', action: 'rollback.prepare', details: evil }],
  channels: {
    stable: { state: {}, releases: [], releasesAvailable: true, offered: null, stats: {}, errors: [] },
    beta: {
      state: { paused: false, blocked: [{ version: '0.6.0-beta.12', reason: 'r' }], stableVersion: '0.6.0-beta.11',
        prepared: { id: 'rb-beta-7', targetVersion: '0.6.0-beta.11', affected: ['0.6.0-beta.12'], reason: evil } },
      releases: [
        { tag: 'v0.6.0-beta.12', version: '0.6.0-beta.12', prerelease: true, publishedAt: '2026-11-23T08:00:00Z', installable: true, blocked: true, stable: false },
        { tag: 'v0.6.0-beta.11', version: '0.6.0-beta.11', prerelease: true, publishedAt: '2026-11-22T20:00:00Z', installable: true, blocked: false, stable: true },
      ],
      releasesAvailable: true, offered: 'v0.6.0-beta.11',
      stats: { 'rb-beta-7': { users: 3, succeeded: 2, failed: 1, inProgress: 0, refused: 0 } },
      errors: [{ at: '2026-11-23T09:00:00Z', userId: 5, kind: 'rollback', fromVersion: '0.6.0-beta.12', toVersion: '0.6.0-beta.11', error: evil }],
    },
  },
};

vm.createContext(ctx);
vm.runInContext(script, ctx);
(async () => {
  // Как в настоящем <select>: выбран первый вариант
  document.getElementById('updChannel').value = 'beta';
  await vm.runInContext('loadUpdates()', ctx);
  const fail = [];
  const check = (name, ok) => { console.log((ok ? '  ok   ' : '  FAIL ') + name); if (!ok) fail.push(name); };
  if (ids.updMsg && ids.updMsg.textContent) console.log('  сообщение страницы: ' + ids.updMsg.textContent);
  const rows = (ids.updReleases || { children: [] }).children;
  check('две строки релизов', rows.length === 2);
  check('проблемная версия отмечена', rows[0].textContent.includes('проблемная'));
  check('раздаётся beta.11, она же стабильная', rows[1].textContent.includes('раздаётся') && rows[1].textContent.includes('стабильная'));
  check('сводка показывает раздачу и номер политики', ids.updSummary.textContent.includes('v0.6.0-beta.11') && ids.updSummary.textContent.includes('7'));
  check('подготовленный откат описан', ids.updRollback.textContent.includes('rb-beta-7'));
  check('«Откатить для всех» доступна при подготовленном откате', ids.updAll.disabled === false);
  check('статистика выведена', ids.updStats.textContent.includes('успешно 2'));
  check('ошибка клиента выведена текстом (без разметки)', ids.updErrors.children[0].textContent.includes(evil));
  check('история выведена', ids.updHistory.children.length === 1);
  // Подтверждение отката для всех отправляет версию, введённую в prompt
  await ids.updAll.onclick();
  const all = posted.find(p => p[0].endsWith('/updates/beta/rollback/all'));
  check('«Откатить для всех» отправляет введённую версию', all && JSON.parse(all[2]).confirm === '0.6.0-beta.11');
  // Без ключа на сервере кнопки отката выключены
  vm.runInContext('upd.keyTrusted = false; renderUpdates()', ctx);
  check('без доверенного ключа откат недоступен', ids.updAll.disabled === true && ids.updTest.disabled === true);
  console.log(fail.length ? `RESULT: FAIL (${fail.length})` : 'RESULT: PASS');
  process.exit(fail.length ? 1 : 0);
})().catch(e => { console.error('RESULT: FAIL', e); process.exit(1); });
