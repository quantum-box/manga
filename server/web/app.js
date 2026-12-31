const root = document.querySelector('#reader');
function text(tag, value, className) {
  const el = document.createElement(tag); el.textContent = value;
  if (className) el.className = className;
  return el;
}
function link(label, href) {
  const el = text('a', label); el.href = href; return el;
}
function seriesURL(series) { return '/?series=' + encodeURIComponent(series.id); }
function episodeURL(id) { return '/?episode=' + encodeURIComponent(id); }
const historyKey = 'manga.readChapters.v1';
let readChapters = new Set();
function restoreReadChapters() {
  try {
    const saved = JSON.parse(localStorage.getItem(historyKey) || '[]');
    if (Array.isArray(saved)) readChapters = new Set(saved.filter(key => typeof key === 'string'));
  } catch {} // Reading still works when local storage is unavailable.
}
function chapterKey(series, number) { return series.id + ':' + number; }
function isRead(series, number) { return readChapters.has(chapterKey(series, number)); }
function setRead(series, number, read) {
  restoreReadChapters();
  const key = chapterKey(series, number);
  if (read) readChapters.add(key); else readChapters.delete(key);
  try { localStorage.setItem(historyKey, JSON.stringify([...readChapters])); } catch {}
}
function priceLabel(access) { return access.priceYen + '円（税込）'; }
function notifyReader(state, episodeID) {
  try { window.webkit?.messageHandlers?.mangaReader?.postMessage({state, episodeID}); } catch {}
}
function showLoadError(error) {
  root.replaceChildren(text('p', error.message));
  notifyReader('failed', new URL(location.href).searchParams.get('episode'));
}
async function json(url) {
  const response = await fetch(url);
  if (!response.ok) throw new Error('読み込めませんでした。時間をおいて再読み込みしてください。');
  return response.json();
}
// Signing in is optional: reading free episodes works whatever this answers.
async function currentReader(inApp) {
  if (inApp) return {signInAvailable: false, signedIn: false};
  try { return await json('/api/me'); } catch { return {signInAvailable: false, signedIn: false}; }
}
function signInURL() { return '/sign-in?return=' + encodeURIComponent(location.pathname + location.search); }
function showAccount(reader) {
  if (!reader.signInAvailable) return;
  document.querySelector('#account').replaceChildren(reader.signedIn ? link('マイページ', '/?mypage') : link('ログイン', signInURL()));
}
function showMyPage(reader) {
  document.title = 'マイページ · Manga';
  root.append(text('h1', 'マイページ'));
  if (!reader.signedIn) {
    root.append(text('p', reader.signInAvailable ? 'ログインすると表示できます。' : 'ログインは準備中です。'));
    if (reader.signInAvailable) { const nav = document.createElement('nav'); nav.append(link('ログインする', signInURL())); root.append(nav); }
    return;
  }
  const nav = document.createElement('nav');
  nav.append(link('アカウントの管理・退会', '/account'), link('シリーズ一覧', '/'));
  const form = document.createElement('form'); form.method = 'post'; form.action = '/sign-out';
  const button = text('button', 'ログアウト', 'plain'); form.append(button);
  root.append(nav, form);
}
async function load() {
  restoreReadChapters();
  const params = new URL(location.href).searchParams;
  const id = params.get('episode');
  // The iOS app embeds this reader; paid episodes are sold on the Web only.
  const inApp = Boolean(window.webkit?.messageHandlers?.mangaReader);
  const [reader, catalog, ep] = await Promise.all([currentReader(inApp), json(inApp ? '/api/v1/catalog' : '/api/v2/catalog'), id ? json('/api/episodes/' + encodeURIComponent(id)) : Promise.resolve(null)]);
  root.replaceChildren();
  showAccount(reader);
  if (params.has('mypage')) return showMyPage(reader);
  if (!id) {
    const seriesID = params.get('series');
    if (!seriesID) {
      document.title = 'シリーズ一覧 · Manga';
      root.append(text('h1', 'シリーズ一覧'));
      if (params.get('sign-in') === 'failed') root.append(text('p', 'ログインできませんでした。もう一度お試しください。'));
      if (!catalog.length) root.append(text('p', '公開されたシリーズはまだありません。'));
      const nav = document.createElement('nav'); nav.className = 'series-list';
      catalog.forEach(series => {
        const a = link('', seriesURL(series)); a.className = 'series-card';
        a.append(text('strong', series.title));
        const count = new Set(series.episodes.map(ep => ep.number)).size;
        a.append(text('span', count + '話'));
        nav.append(a);
      });
      root.append(nav); return;
    }
    const series = catalog.find(series => series.id === seriesID);
    if (!series) throw new Error('シリーズが見つかりません。');
    document.title = series.title + ' · Manga';
    root.append(text('h1', series.title));
    const chapters = new Map();
    series.episodes.forEach(ep => {
      if (!chapters.has(ep.number)) chapters.set(ep.number, []);
      chapters.get(ep.number).push(ep);
    });
    const ordered = [...chapters].sort((a, b) => a[0] - b[0]);
    const unread = ordered.find(([number]) => !isRead(series, number));
    if (unread && ordered.some(([number]) => isRead(series, number))) {
      root.append(link('続きから読む · 第' + unread[0] + '話', episodeURL(unread[1][0].id)));
    }
    const nav = document.createElement('nav'); nav.className = 'chapter-list';
    [...chapters].sort((a, b) => a[0] - b[0]).forEach(([number, editions]) => {
      const section = document.createElement('section');
      section.append(text('h2', '第' + number + '話'));
      section.append(text('span', isRead(series, number) ? '既読' : '未読', 'read-status'));
      const toggle = text('button', isRead(series, number) ? '未読に戻す' : '既読にする');
      toggle.type = 'button';
      toggle.addEventListener('click', () => { setRead(series, number, !isRead(series, number)); load().catch(showLoadError); });
      section.append(toggle);
      const preferred = editions[0];
      section.append(link(preferred.title, episodeURL(preferred.id)));
      if (preferred.access) section.append(text('span', priceLabel(preferred.access), 'price'));
      if (editions.length > 1) {
        const details = document.createElement('details');
        details.append(text('summary', 'ほかの版（' + (editions.length - 1) + '）'));
        editions.slice(1).forEach(ep => details.append(link(ep.title, episodeURL(ep.id))));
        section.append(details);
      }
      nav.append(section);
    });
    nav.append(link('シリーズ一覧に戻る', '/')); root.append(nav); return;
  }
  const series = catalog.find(series => series.episodes.some(ep => ep.id === id));
  document.title = (series?.title || ep.title) + ' · Manga';
  if (series) {
    const nav = document.createElement('nav'); nav.append(link('‹ ' + series.title + ' · 話一覧', seriesURL(series))); root.append(nav);
  }
  root.append(text('h1', series?.title || ep.title));
  const chapter = series?.episodes.find(chapter => chapter.id === id);
  if (chapter) root.append(text('p', '第' + chapter.number + '話　' + chapter.title));
  else if (ep.subtitle) root.append(text('p', ep.subtitle));
  ep.blocks.forEach((block, index) => {
    if (block.type === 'image') {
      const img = document.createElement('img');
      img.src = '/images/' + encodeURIComponent(id) + '/' + encodeURIComponent(block.src);
      img.alt = block.alt; img.loading = index < 2 ? 'eager' : 'lazy'; img.decoding = 'async';
      root.append(img);
    } else if (block.type === 'spacer') {
      const spacer = text('div', '', 'spacer ' + (block.size === 'long' ? 'long' : ''));
      // Adopted artwork can specify its pause at a 390px phone width.
      const phone = /^phone-(\d+)$/.exec(block.size);
      if (phone && Number(phone[1]) <= 2000) {
        spacer.style.height = (Number(phone[1]) / 3.9) + 'cqw';
        spacer.style.background = '#fff';
      }
      root.append(spacer);
    }
    else root.append(text('p', block.type === 'speech' ? block.speaker + '「' + block.text + '」' : block.text, block.type));
  });
  const locked = Boolean(ep.access && !ep.access.purchased);
  if (locked) {
    const paywall = document.createElement('section'); paywall.className = 'paywall';
    paywall.append(text('h2', '試し読みはここまで'), text('p', '続きは' + priceLabel(ep.access) + 'で読めます。'),
      text('p', '購入は準備中です。'));
    root.append(paywall);
  }
  // Record only once the first page actually loads; failed readers remain unread.
  if (series && chapter) {
    const firstImage = root.querySelector('img');
    const mark = () => { if (!locked) setRead(series, chapter.number, true); notifyReader('ready', id); };
    if (!firstImage || (firstImage.complete && firstImage.naturalWidth > 0)) mark();
    else {
      firstImage.addEventListener('load', mark, {once: true});
      firstImage.addEventListener('error', () => notifyReader('failed', id), {once: true});
      if (firstImage.complete && firstImage.naturalWidth === 0) notifyReader('failed', id);
    }
  }
  const nav = document.createElement('nav');
  if (series) {
    const current = series.episodes.find(ep => ep.id === id);
    const next = series.episodes.find(ep => ep.number === current.number + 1);
    if (next) nav.append(link('次の話 · 第' + next.number + '話', episodeURL(next.id)));
    nav.append(link('このシリーズの話一覧に戻る', seriesURL(series)));
  }
  nav.append(link('シリーズ一覧に戻る', '/')); root.append(nav);
}
load().catch(showLoadError);

addEventListener("pageshow", event => { if (event.persisted) load().catch(showLoadError); });
