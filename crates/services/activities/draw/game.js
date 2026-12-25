import { RoomApp } from './activities.js';
const T = {
 en: ['{0} is drawing','You draw this','{0} is choosing a word','Choose a word','Type your guess','{0} found it','The word was','Waiting for one more player','Until then you can draw as you like.','Everybody is here?','Start','The result','Play again','Round {0} of {1}','Undo','Clear the paper','The game server does not answer. Trying again…','One draws, the others guess. You may guess in any language.'],
 ar: ['الرسم على {0}','ارسم هذه الكلمة','اختيار الكلمة على {0}','اختر كلمة','اكتب تخمينك','إجابة صحيحة: {0}','كانت الكلمة','في انتظار لاعب آخر','يمكنك الرسم كما تشاء حتى ذلك الحين.','هل الجميع هنا؟','ابدأ','النتيجة','العب مجددًا','الجولة {0} من {1}','تراجع','امسح الورقة','خادم اللعبة لا يستجيب. نحاول مجددًا…','واحد يرسم والبقية يخمّنون. يمكنك التخمين بأي لغة.'],
 de: ['{0} zeichnet','Zeichne das','{0} wählt ein Wort','Wähle ein Wort','Dein Tipp','{0} hat es erraten','Das Wort war','Es fehlt noch jemand','Bis dahin kannst du frei zeichnen.','Sind alle da?','Los','Das Ergebnis','Noch einmal','Runde {0} von {1}','Rückgängig','Papier leeren','Der Spielserver antwortet nicht. Neuer Versuch…','Eine Person zeichnet, die anderen raten. Raten geht in jeder Sprache.'],
 fr: ['{0} dessine','Dessine ce mot','{0} choisit un mot','Choisis un mot','Ta réponse','{0} a trouvé','Le mot était','Il manque encore quelqu’un','En attendant, dessine ce que tu veux.','Tout le monde est là ?','Commencer','Le résultat','Rejouer','Manche {0} sur {1}','Annuler','Effacer la feuille','Le serveur du jeu ne répond pas. Nouvel essai…','Une personne dessine, les autres devinent, dans la langue de leur choix.'],
 es: ['{0} dibuja','Dibuja esto','{0} elige una palabra','Elige una palabra','Tu respuesta','{0} lo ha adivinado','La palabra era','Falta alguien más','Mientras tanto, dibuja lo que quieras.','¿Estamos todos?','Empezar','El resultado','Jugar otra vez','Ronda {0} de {1}','Deshacer','Borrar el papel','El servidor del juego no responde. Probando otra vez…','Una persona dibuja y las demás adivinan, en cualquier idioma.'],
 ru: ['Рисует {0}','Нарисуйте это','{0} выбирает слово','Выберите слово','Ваш ответ','{0}: угадано','Это было слово','Ждём ещё одного игрока','А пока рисуйте что хотите.','Все на месте?','Начать','Итог','Сыграть ещё','Раунд {0} из {1}','Отменить','Очистить лист','Сервер игры не отвечает. Пробуем снова…','Один рисует, остальные угадывают. Отвечать можно на любом языке.'],
 'zh-Hans': ['{0} 正在画','请画这个','{0} 正在选词','选一个词','输入你的答案','{0} 猜对了','答案是','还差一位玩家','在此之前可以随便画。','人都到齐了吗？','开始','结果','再玩一次','第 {0} 轮，共 {1} 轮','撤销','清空画纸','游戏服务器没有响应，正在重试…','一人画，其他人猜，可以用任何语言回答。'],
};
const [DRAWS, DRAW, CHOOSES, CHOOSE, GUESS, FOUND, WAS, WAIT, FREE, HERE, START, RESULT, AGAIN, ROUND, UNDO, WIPE, DOWN, HOW] = Array(18).keys();
const $ = id => document.getElementById(id), INK = ['#1c1d26','#8a8d9c','#ffffff','#d8344f','#f0803c','#f5c83b','#4cae5c','#2a8f8f','#3b82e0','#6a4bc4','#e07ab0','#8a5a3a'], WIDE = [5, 11, 22, 44];
const app = new RoomApp('draw');
await app.ready();
let lang = T[app.language] ? app.language : 'en', st = null, ws, colour = 0, width = 1, stroke = null, sid = 1, ink = [], last = '', down = false, end = 0;
const t = (k, ...a) => T[lang][k].replace(/\{(\d)\}/g, (_, i) => a[i]);
const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
const c = $('c'), g = c.getContext('2d');
g.lineCap = g.lineJoin = 'round';
function line(s) {
  g.strokeStyle = g.fillStyle = INK[s.c] ?? INK[0]; g.lineWidth = WIDE[s.w] ?? 11;
  const p = s.p.map((v, i) => v / 10000 * (i % 2 ? c.height : c.width));
  g.beginPath();
  if (p.length === 2) { g.arc(p[0], p[1], g.lineWidth / 2, 0, 7); g.fill(); return; }
  g.moveTo(p[0], p[1]); for (let i = 2; i < p.length; i += 2) g.lineTo(p[i], p[i + 1]); g.stroke();
}
const again = () => { g.clearRect(0, 0, c.width, c.height); ink.forEach(line); };
const send = v => { if (ws?.readyState === 1) ws.send(JSON.stringify(v)); };
const mayDraw = () => st && ((st.mine && st.phase === 'draw') || (st.phase === 'lobby' && st.people.length === 1));
const at = e => { const r = c.getBoundingClientRect(); return [(e.clientX - r.left) / r.width, (e.clientY - r.top) / r.height].map(v => Math.round(Math.min(1, Math.max(0, v)) * 10000)); };
let queue = [], due = 0;
function flush() { due = 0; if (queue.length >= 2) send({ t: 'ink', s: sid, c: colour, w: width, p: queue }); queue = queue.slice(-2); }
c.onpointerdown = e => { if (!mayDraw() || e.button) return; c.setPointerCapture(e.pointerId); sid++; const p = at(e); stroke = { s: sid, c: colour, w: width, p }; ink.push(stroke); line(stroke); queue = [...p]; flush(); };
c.onpointermove = e => { if (!stroke) return; const l = e.getCoalescedEvents?.(); for (const x of l?.length ? l : [e]) { const p = at(x), n = stroke.p.length; if (Math.hypot(p[0] - stroke.p[n - 2], p[1] - stroke.p[n - 1]) < 15) continue; line({ ...stroke, p: [stroke.p[n - 2], stroke.p[n - 1], ...p] }); stroke.p.push(...p); queue.push(...p); if (queue.length > 200) flush(); } if (!due) due = setTimeout(flush, 50); };
c.onpointerup = c.onpointercancel = () => { if (stroke) { clearTimeout(due); if (queue.length > 2) flush(); stroke = null; } };
INK.forEach((v, i) => { const b = el('button'); b.style.backgroundColor = v; b.onclick = () => { colour = i; tools(); }; $('colours').append(b); });
WIDE.forEach((v, i) => { const b = el('button'), d = el('i'); d.style.cssText = `width:${5 + i * 5}px;height:${5 + i * 5}px`; b.append(d); b.onclick = () => { width = i; tools(); }; $('widths').append(b); });
$('undo').onclick = () => send({ t: 'undo' }); $('wipe').onclick = () => send({ t: 'wipe' });
function tools() { [...$('colours').children].forEach((b, i) => { b.classList.toggle('on', i === colour); b.setAttribute('aria-label', INK[i]); }); [...$('widths').children].forEach((b, i) => { b.classList.toggle('on', i === width); b.setAttribute('aria-label', String(i + 1)); }); }
tools();
const nameOf = p => { const n = el('span', 'n'); n.append(el('bdi', '', p.name)); return n; };
const name = id => st?.people.find(p => p.id === id)?.name ?? '';
function talk(who, text, ok) { const p = el('p', ok ? 'ok' : ''); if (who) { const b = el('b'); b.append(el('bdi', '', who), ' '); p.append(b); } p.append(el('bdi', '', text)); $('talk').append(p); while ($('talk').children.length > 40) $('talk').firstChild.remove(); }
$('ask').onsubmit = e => { e.preventDefault(); const v = $('guess').value.trim(); if (v) send({ t: 'guess', text: v }); $('guess').value = ''; };
function card(title, text, extra) { const o = $('over'); o.replaceChildren(el('h1', '', title)); if (text) o.append(el('p', '', text)); if (extra) o.append(extra); o.hidden = false; }
function button(label, f, main) { const b = el('button', main ? 'main' : '', label); b.onclick = f; return b; }
function show() {
  document.documentElement.lang = lang; document.documentElement.dir = lang === 'ar' ? 'rtl' : 'ltr';
  $('guess').placeholder = t(GUESS); $('undo').title = t(UNDO); $('wipe').title = t(WIPE); $('undo').ariaLabel = t(UNDO); $('wipe').ariaLabel = t(WIPE);
  if (!st || down) { if (down) card(t(DOWN)); return; }
  const who = name(st.drawer);
  $('people').replaceChildren(...[...st.people].sort((a, b) => b.score - a.score).map(p => { const li = el('li', p.id === st.me ? 'me' : ''); li.append(el('span', 'dot' + (p.id === st.drawer ? ' draws' : p.found ? ' found' : '')), nameOf(p), el('span', 's', p.score)); return li; }));
  $('turn').textContent = st.round && st.phase !== 'end' ? t(ROUND, st.round, st.rounds) : '';
  const w = $('word'); w.replaceChildren();
  if (st.phase === 'draw') { if (st.mine) w.append(t(DRAW) + ' ', el('bdi', '', st.word)); else if (st.word) w.append(st.word); else w.append(el('span', 'hint', st.hint.map(n => '_'.repeat(n)).join('  '))); }
  c.classList.toggle('mine', mayDraw()); $('tools').hidden = !mayDraw(); $('ask').hidden = st.phase !== 'draw' || st.mine || !!st.people.find(p => p.id === st.me)?.found;
  const o = $('over'); o.hidden = true;
  if (st.phase === 'lobby' && st.people.length > 1) card(t(HERE), t(HOW), button(t(START), () => send({ t: 'start' }), true));
  else if (st.phase === 'lobby') w.append(t(WAIT));
  else if (st.phase === 'choose' && st.mine) { const r = el('div', 'row'); st.offer.forEach((x, i) => r.append(button(x, () => send({ t: 'choose', ix: i })))); card(t(CHOOSE), '', r); }
  else if (st.phase === 'choose') card(t(CHOOSES, who));
  else if (st.phase === 'reveal') card(st.word, t(WAS));
  else if (st.phase === 'end') { const d = el('div'), ol = el('ol'); [...st.people].sort((a, b) => b.score - a.score).forEach(p => { const li = el('li'); li.append(el('bdi', '', p.name), el('span', '', p.score)); ol.append(li); }); d.style.cssText = 'display:grid;gap:18px;justify-items:center'; d.append(ol, button(t(AGAIN), () => send({ t: 'start' }), true)); card(t(RESULT), '', d); }
  if (st.phase === 'draw' && last !== 'draw' && !st.mine) $('guess').focus({ preventScroll: true });
  if (st.phase === 'draw' && !st.mine) $('turn').textContent += ' · ' + t(DRAWS, who);
  last = st.phase;
}
setInterval(() => { const s = Math.max(0, Math.ceil((end - Date.now()) / 1000)), on = st && ['draw', 'choose'].includes(st.phase) && !down; $('clock').textContent = on ? s : ''; $('clock').classList.toggle('late', s <= 10); }, 250);
function connect() {
  ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/play`);
  ws.onopen = () => { down = false; send({ t: 'lang', lang }); };
  ws.onclose = () => { down = true; show(); setTimeout(connect, 2000); };
  ws.onmessage = e => {
    const m = JSON.parse(e.data);
    if (m.t === 'state') { st = m; end = Date.now() + m.left; show(); }
    else if (m.t === 'ink') { ink.push(m); line(m); }
    else if (m.t === 'all') { ink = m.ink; sid = ink.reduce((n, i) => Math.max(n, i.s), sid); again(); }
    else if (m.t === 'undo') { ink = ink.filter(i => i.s !== m.s); again(); }
    else if (m.t === 'clear') { ink = []; again(); }
    else if (m.t === 'say') talk(name(m.id), m.text);
    else if (m.t === 'found') talk('', t(FOUND, name(m.id)), true);
  };
}
app.on('language', l => { if (T[l]) { lang = l; send({ t: 'lang', lang }); show(); } });
connect(); show();
