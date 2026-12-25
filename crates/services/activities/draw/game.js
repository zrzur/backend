import { RoomApp } from './activities.js';
const T = {
 en: ['{0} is drawing','Draw:','{0} is choosing a word','Choose a word','Type your guess','{0} found it','The word was','Waiting for one more player','Until then you can draw as you like.','Everybody is here?','Start','The result','Play again','Round {0} of {1}','Undo','Clear the paper','The game server does not answer. Trying again…','One draws, the others guess. You may guess in any language.','You guessed it','Guessed: {0} of {1}'],
 ar: ['الرسم على {0}','ارسم:','اختيار الكلمة على {0}','اختر كلمة','اكتب تخمينك','إجابة صحيحة: {0}','كانت الكلمة','في انتظار لاعب آخر','يمكنك الرسم كما تشاء حتى ذلك الحين.','هل الجميع هنا؟','ابدأ','النتيجة','العب مجددًا','الجولة {0} من {1}','تراجع','امسح الورقة','خادم اللعبة لا يستجيب. نحاول مجددًا…','واحد يرسم والبقية يخمّنون. يمكنك التخمين بأي لغة.','إجابتك صحيحة','خمّن الكلمة: {0} من {1}'],
 de: ['{0} zeichnet','Zeichne:','{0} wählt ein Wort','Wähle ein Wort','Dein Tipp','{0} hat es erraten','Das Wort war','Es fehlt noch jemand','Bis dahin kannst du frei zeichnen.','Sind alle da?','Los','Das Ergebnis','Noch einmal','Runde {0} von {1}','Rückgängig','Papier leeren','Der Spielserver antwortet nicht. Neuer Versuch…','Eine Person zeichnet, die anderen raten. Raten geht in jeder Sprache.','Du hast es erraten','Erraten: {0} von {1}'],
 fr: ['{0} dessine','Dessine :','{0} choisit un mot','Choisis un mot','Ta réponse','{0} a trouvé','Le mot était','Il manque encore quelqu’un','En attendant, dessine ce que tu veux.','Tout le monde est là ?','Commencer','Le résultat','Rejouer','Manche {0} sur {1}','Annuler','Effacer la feuille','Le serveur du jeu ne répond pas. Nouvel essai…','Une personne dessine, les autres devinent, dans la langue de leur choix.','Tu as trouvé','Trouvé : {0} sur {1}'],
 es: ['{0} dibuja','Dibuja:','{0} elige una palabra','Elige una palabra','Tu respuesta','{0} lo ha adivinado','La palabra era','Falta alguien más','Mientras tanto, dibuja lo que quieras.','¿Estamos todos?','Empezar','El resultado','Jugar otra vez','Ronda {0} de {1}','Deshacer','Borrar el papel','El servidor del juego no responde. Probando otra vez…','Una persona dibuja y las demás adivinan, en cualquier idioma.','Lo has adivinado','Adivinado: {0} de {1}'],
 ru: ['Рисует {0}','Нарисуйте:','{0} выбирает слово','Выберите слово','Ваш ответ','{0}: угадано','Это было слово','Ждём ещё одного игрока','А пока рисуйте что хотите.','Все на месте?','Начать','Итог','Сыграть ещё','Раунд {0} из {1}','Отменить','Очистить лист','Сервер игры не отвечает. Пробуем снова…','Один рисует, остальные угадывают. Отвечать можно на любом языке.','Вы угадали','Угадали: {0} из {1}'],
 'zh-Hans': ['{0} 正在画','请画：','{0} 正在选词','选一个词','输入你的答案','{0} 猜对了','答案是','还差一位玩家','在此之前可以随便画。','人都到齐了吗？','开始','结果','再玩一次','第 {0} 轮，共 {1} 轮','撤销','清空画纸','游戏服务器没有响应，正在重试…','一人画，其他人猜，可以用任何语言回答。','你猜对了','猜对：{0}/{1}'],
};
const [DRAWS, DRAW, CHOOSES, CHOOSE, GUESS, FOUND, WAS, WAIT, FREE, HERE, START, RESULT, AGAIN, ROUND, UNDO, WIPE, DOWN, HOW, YOU, COUNT] = Array(20).keys();
const $ = id => document.getElementById(id), INK = ['#1c1d26','#8a8d9c','#ffffff','#d8344f','#f0803c','#f5c83b','#4cae5c','#2a8f8f','#3b82e0','#6a4bc4','#e07ab0','#8a5a3a'], WIDE = [5, 11, 22, 44], LONG = { choose: 12, draw: 80, reveal: 6 }, KEEP = 60;
const app = new RoomApp('draw');
await app.ready();
let lang = T[app.language] ? app.language : 'en', st = null, ws, colour = 0, width = 1, stroke = null, sid = 1, ink = [], last = '', down = false, end = 0;
const t = (k, ...a) => T[lang][k].replace(/\{(\d)\}/g, (_, i) => a[i]);
const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
const c = $('c'), g = c.getContext('2d');
function line(s) {
  g.strokeStyle = g.fillStyle = INK[s.c] ?? INK[0]; g.lineWidth = (WIDE[s.w] ?? 11) * c.width / 1200;
  const p = s.p.map((v, i) => v / 10000 * (i % 2 ? c.height : c.width));
  g.beginPath();
  if (p.length === 2) { g.arc(p[0], p[1], g.lineWidth / 2, 0, 7); g.fill(); return; }
  g.moveTo(p[0], p[1]); for (let i = 2; i < p.length; i += 2) g.lineTo(p[i], p[i + 1]); g.stroke();
}
const again = () => { g.clearRect(0, 0, c.width, c.height); ink.forEach(line); free(); };
/** As sharp as the board is large */
function fit() { const w = Math.min(2400, Math.max(320, Math.round(c.clientWidth * devicePixelRatio / 8) * 8)); if (w !== c.width) { c.width = w; c.height = w * 5 / 8; } g.lineCap = g.lineJoin = 'round'; again(); }
/** Alone: a word on the empty paper, until there is a stroke */
const free = () => { $('free').hidden = down || !!ink.length || st?.phase !== 'lobby' || st.people.length !== 1; };
const send = v => { if (ws?.readyState === 1) ws.send(JSON.stringify(v)); };
const mayDraw = () => st && ((st.mine && st.phase === 'draw') || (st.phase === 'lobby' && st.people.length === 1));
const at = e => { const r = c.getBoundingClientRect(); return [(e.clientX - r.left) / r.width, (e.clientY - r.top) / r.height].map(v => Math.round(Math.min(1, Math.max(0, v)) * 10000)); };
let queue = [], due = 0;
function flush() { due = 0; if (queue.length >= 2) send({ t: 'ink', s: sid, c: colour, w: width, p: queue }); queue = queue.slice(-2); }
c.onpointerdown = e => { if (!mayDraw() || e.button) return; c.setPointerCapture(e.pointerId); sid++; const p = at(e); stroke = { s: sid, c: colour, w: width, p }; ink.push(stroke); line(stroke); free(); queue = [...p]; flush(); };
c.onpointermove = e => { if (!stroke) return; const l = e.getCoalescedEvents?.(); for (const x of l?.length ? l : [e]) { const p = at(x), n = stroke.p.length; if (Math.hypot(p[0] - stroke.p[n - 2], p[1] - stroke.p[n - 1]) < 15) continue; line({ ...stroke, p: [stroke.p[n - 2], stroke.p[n - 1], ...p] }); stroke.p.push(...p); queue.push(...p); if (queue.length > 200) flush(); } if (!due) due = setTimeout(flush, 50); };
c.onpointerup = c.onpointercancel = () => { if (stroke) { clearTimeout(due); if (queue.length > 2) flush(); stroke = null; } };
INK.forEach((v, i) => { const b = el('button'); b.style.backgroundColor = v; b.onclick = () => { colour = i; tools(); }; $('colours').append(b); });
WIDE.forEach((v, i) => { const b = el('button'), d = el('i'); d.style.cssText = `width:${5 + i * 5}px;height:${5 + i * 5}px`; b.append(d); b.onclick = () => { width = i; tools(); }; $('widths').append(b); });
$('undo').onclick = () => send({ t: 'undo' }); $('wipe').onclick = () => send({ t: 'wipe' });
function tools() { [...$('colours').children].forEach((b, i) => { b.classList.toggle('on', i === colour); b.setAttribute('aria-label', INK[i]); }); [...$('widths').children].forEach((b, i) => { b.classList.toggle('on', i === width); b.setAttribute('aria-label', String(i + 1)); }); }
tools();
const name = id => st?.people.find(p => p.id === id)?.name ?? '';

// Guesses: at most ten steps a second, however many there are
let said = [], asked = 0, waits = 0;
const soon = () => { asked ||= requestAnimationFrame(paint); };
function talk(who, text, ok) { said.push([who, text, ok]); if (said.length > KEEP) said.shift(); waits ||= setTimeout(() => { waits = 0; talked(); }, 100); }
function talked() {
  const box = $('talk'), low = box.scrollHeight - box.scrollTop - box.clientHeight < 24;
  box.append(...said.map(([who, text, ok]) => { const p = el('p', ok ? 'ok' : ''); if (who) { const b = el('b'); b.append(el('bdi', '', who), ' '); p.append(b); } p.append(el('bdi', '', text)); return p; }));
  said = [];
  while (box.children.length > KEEP) box.firstChild.remove();
  // somebody who reads further up stays there
  if (low) box.scrollTop = box.scrollHeight;
}

// People: a row stays the same element; the order changes between rounds only, so no row jumps while one reads
const rows = new Map();
// `before`: the points of each when this turn began
let order = '', before = new Map();
function people() {
  const here = new Set(st.people.map(p => p.id));
  for (const [id, r] of rows) if (!here.has(id)) { r.li.remove(); rows.delete(id); }
  const count = rows.size;
  for (const p of st.people) {
    let r = rows.get(p.id);
    if (!r) { const li = el('li'), m = el('span', 'mark'), n = el('span', 'n'), plus = el('span', 'plus'), s = el('span', 's'); m.append($('pencil').content.cloneNode(true)); li.append(m, n, plus, s); rows.set(p.id, r = { li, n, plus, s, was: {} }); before.set(p.id, before.get(p.id) ?? p.score); }
    const now = { cls: (p.id === st.me ? 'me ' : '') + (p.id === st.drawer ? 'draws' : p.found ? 'found' : ''), name: p.name, score: p.score, plus: p.score - before.get(p.id) };
    if (now.cls !== r.was.cls) r.li.className = now.cls;
    if (now.name !== r.was.name) { r.n.textContent = now.name; r.n.title = now.name; }
    if (now.score !== r.was.score) r.s.textContent = now.score;
    if (now.plus !== r.was.plus) r.plus.textContent = now.plus > 0 ? '+' + now.plus : '';
    r.was = now;
  }
  const turn = `${st.round} ${st.drawer} ${st.phase === 'end' || st.phase === 'lobby'}`;
  if (turn !== order || rows.size !== count) { order = turn; $('people').append(...ranked().map(p => rows.get(p.id).li)); }
}
const ranked = () => [...st.people].sort((a, b) => b.score - a.score);

$('ask').onsubmit = e => { e.preventDefault(); const v = $('guess').value.trim(); if (v) send({ t: 'guess', text: v }); $('guess').value = ''; };
function card(title, text, extra, cls) { const o = $('over'); o.className = 'over ' + (cls ?? ''); o.replaceChildren(); if (cls) o.append(el('p', '', text)); if (title) { const h = el('h1'); h.append(el('bdi', '', title)); o.append(h); } if (text && !cls) o.append(el('p', '', text)); if (extra) o.append(extra); o.hidden = false; }
function button(label, f, main) { const b = el('button', main ? 'main' : '', label); b.onclick = f; return b; }
function slots(hint) { const d = el('div', 'slots'); hint.forEach(n => { const w = el('span'); for (let i = 0; i < n; i++) w.append(el('i')); d.append(w); }); d.role = 'img'; d.ariaLabel = hint.join(' + '); return d; }
function result() {
  const d = el('div'), ol = el('ol', 'ranks'), all = ranked();
  all.forEach((p, i) => { if (i > 4 && p.id !== st.me) return; const li = el('li', p.id === st.me ? 'me' : ''); li.append(el('span', 'r', 1 + all.findIndex(q => q.score === p.score)), el('span', 'n', p.name), el('span', 's', p.score)); ol.append(li); });
  d.style.cssText = 'display:grid;gap:inherit;justify-items:center'; d.append(ol, button(t(AGAIN), () => send({ t: 'start' }), true)); return d;
}
/** What only changes with the state: which card, whose turn, the clock */
let shown = '';
function show() {
  document.documentElement.lang = lang; document.documentElement.dir = lang === 'ar' ? 'rtl' : 'ltr';
  $('guess').placeholder = t(GUESS); $('guess').ariaLabel = t(GUESS); for (const [id, k] of [['undo', UNDO], ['wipe', WIPE]]) { $(id).title = t(k); $(id).ariaLabel = t(k); }
  if (!st || down) { shown = ''; if (down) { stroke = null; card(t(DOWN)); } clock(); return; }
  const { phase, mine } = st, me = st.people.find(p => p.id === st.me), found = phase === 'draw' && !mine && me?.found, alone = phase === 'lobby' && st.people.length === 1;
  people();
  const guessed = t(COUNT, st.people.filter(p => p.found).length, st.people.length - (st.people.some(p => p.id === st.drawer) ? 1 : 0));
  c.classList.toggle('mine', mayDraw()); $('tools').hidden = !mayDraw(); $('ask').hidden = phase !== 'draw' || mine || found;
  if (stroke && !mayDraw()) stroke = null;
  const note = $('note'), says = found ? `${t(YOU)} +${me.score - (before.get(me.id) ?? me.score)}` : phase === 'reveal' ? guessed : phase === 'choose' ? t(HOW) : '';
  if (note.textContent !== says) note.textContent = says; note.classList.toggle('good', !!found);
  // the rest is only built anew when it is another one: a guess of somebody else changes nothing here
  const key = JSON.stringify([lang, phase, mine, st.drawer, name(st.drawer), st.round, st.word, st.hint, st.offer, alone, phase === 'end' && st.people]);
  if (key !== shown) {
    shown = key;
    const who = name(st.drawer), w = $('word'), on = !['lobby', 'end'].includes(phase);
    $('round').textContent = on ? t(ROUND, st.round, st.rounds) : ''; $('turn').textContent = phase === 'draw' && !mine ? t(DRAWS, who) : '';
    w.replaceChildren(); w.className = 'word' + (found ? ' good' : '');
    if (phase === 'draw') { if (mine) w.append(el('small', '', t(DRAW)), ' ', el('bdi', '', st.word)); else if (st.word) w.append(el('bdi', '', st.word)); else w.append(slots(st.hint)); }
    $('over').hidden = true;
    if (alone) $('free').replaceChildren(el('b', '', t(WAIT)), el('span', '', t(FREE)));
    else if (phase === 'lobby') card(t(HERE), t(HOW), button(t(START), () => send({ t: 'start' }), true));
    else if (phase === 'choose' && mine) { const r = el('div', 'row'); st.offer.forEach((x, i) => r.append(button(x, () => send({ t: 'choose', ix: i })))); card(t(CHOOSE), '', r); }
    else if (phase === 'choose') card(t(CHOOSES, who));
    else if (phase === 'reveal') card(st.word, t(WAS), null, 'word-was');
    else if (phase === 'end') card(t(RESULT), '', result());
  }
  free();
  if (phase === 'draw' && last !== 'draw' && !mine && !found) $('guess').focus({ preventScroll: true });
  last = phase; clock();
}
let run = null, runs = 0;
function clock() {
  const all = !st || down ? 0 : LONG[st.phase] ?? 0, left = end - Date.now(), s = Math.max(0, Math.ceil(left / 1000)), box = $('clock').parentNode, bar = $('time').parentNode;
  if ($('clock').textContent !== String(s)) $('clock').textContent = s;
  for (const e of [box, bar]) { e.classList.toggle('off', !all); e.classList.toggle('late', st?.phase === 'draw' && s <= 10); }
  // the bar runs by itself; it is only set again when the end is another one
  if (!all || Math.abs(end - runs) > 700) { run?.cancel(); run = null; runs = 0; }
  if (all && !run && left > 0) { runs = end; run = $('time').animate([{ transform: `scaleX(${Math.min(1, left / 1000 / all)})` }, { transform: 'scaleX(0)' }], { duration: left, fill: 'forwards' }); }
}
setInterval(() => { if (st && LONG[st.phase]) clock(); }, 250);
let fresh = false;
function paint() { asked = 0; if (fresh) { fresh = false; show(); } }
const renew = () => { fresh = true; soon(); };
function connect() {
  ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/play`);
  ws.onopen = () => { down = false; send({ t: 'lang', lang }); };
  ws.onclose = () => { down = true; renew(); setTimeout(connect, 2000); };
  ws.onmessage = e => {
    const m = JSON.parse(e.data);
    if (m.t === 'state') { if (m.phase === 'lobby' || m.phase === 'choose') before = new Map(m.people.map(p => [p.id, p.score])); st = m; end = Date.now() + m.left; renew(); }
    else if (m.t === 'ink') { ink.push(m); line(m); }
    else if (m.t === 'all') { ink = m.ink; sid = ink.reduce((n, i) => Math.max(n, i.s), sid); again(); }
    else if (m.t === 'undo') { ink = ink.filter(i => i.s !== m.s); again(); }
    else if (m.t === 'clear') { ink = []; again(); }
    else if (m.t === 'say') talk(name(m.id), m.text);
    else if (m.t === 'found') talk('', t(FOUND, name(m.id)), true);
  };
}
app.on('language', l => { if (T[l]) { lang = l; send({ t: 'lang', lang }); renew(); } });
new ResizeObserver(fit).observe(c);
connect(); show();
