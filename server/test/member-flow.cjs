// Sign-in, refresh, outage, sign-out and withdrawal, through a real browser.
const {chromium} = require('playwright');
const fake = require('./fake-tachyon.cjs');
const {origin, ok, serve, admin} = require('./harness.cjs');

(async () => {
  const tachyon = await fake.start(8793);
  const server = await serve({MEMBER_ISSUER: tachyon.issuer, MEMBER_CLIENT_ID: 'manga', MEMBER_CLIENT_SECRET: 'fake-client-secret'});
  const browser = await chromium.launch();
  try {
    const context = await browser.newContext({viewport: {width: 390, height: 844}});
    const page = await context.newPage(); page.setDefaultTimeout(15000);
    const errors = []; page.on('pageerror', e => errors.push(e.message));
    const me = () => page.evaluate(() => fetch('/api/me').then(r => r.json()));

    await page.goto(origin + '/?series=none&x=1');
    await page.getByRole('link', {name: 'ログイン'}).click();
    await page.waitForURL(origin + '/?series=none&x=1');
    ok('returns to the page where sign-in started', (await me()).signedIn);
    const cookies = await context.cookies();
    ok('the browser holds one opaque HttpOnly cookie', cookies.length === 1 && cookies[0].httpOnly && cookies[0].secure, cookies);
    const [row] = server.sql('SELECT * FROM sessions');
    ok('the cookie value is not stored', row.member_id === 'eu_reader1' && !JSON.stringify(row).includes(cookies[0].value));

    const forged = await context.newPage();
    await forged.goto(`${origin}/callback?code=x&state=y&iss=${encodeURIComponent(tachyon.issuer)}`);
    ok('refuses an answer this browser did not ask for', forged.url().includes('sign-in=failed'));
    await forged.goto(origin + '/sign-in?return=' + encodeURIComponent('//evil.example'));
    ok('never returns to another site', forged.url() === origin + '/', forged.url());
    ok('one session per browser', server.sql('SELECT * FROM sessions').length === 1);

    server.sql('UPDATE sessions SET access_expires_at = 0 + ' + (Date.now() - 1000));
    const before = tachyon.state.refreshes;
    const states = await page.evaluate(() => Promise.all(Array(6).fill(0).map(() => fetch('/api/me').then(r => r.json()))));
    ok('parallel requests spend a refresh token once', states.every(s => s.signedIn) && tachyon.state.refreshes === before + 1 && !tachyon.state.reused, tachyon.state);

    server.sql('UPDATE sessions SET access_expires_at = ' + (Date.now() - 1000));
    tachyon.state.down = true;
    ok('an outage keeps the reader signed in', (await me()).signedIn);
    server.sql(`UPDATE sessions SET refresh_locked_until = 0, access_expires_at = ${Date.now() - 25 * 3600e3}`);
    ok('but not for more than a day', !(await me()).signedIn);
    ok('an outage erases nobody', (await admin('POST', '/admin/members/erase-withdrawn')).status === 503 && server.sql('SELECT * FROM sessions').length === 1);
    tachyon.state.down = false;
    server.sql('UPDATE sessions SET refresh_locked_until = 0');
    ok('and works again afterwards', (await me()).signedIn);

    const cross = await fetch(origin + '/sign-out', {method: 'POST', headers: {origin: 'https://evil.example', cookie: cookies.map(c => c.name + '=' + c.value).join()}});
    ok('another site cannot sign a reader out', cross.status === 403);
    await page.goto(origin + '/?mypage');
    await page.getByRole('button', {name: 'ログアウト'}).click();
    await page.getByRole('link', {name: 'ログイン'}).waitFor();
    ok('signs out here and at TACHYON', !server.sql('SELECT * FROM sessions').length && tachyon.state.revoked >= 1);

    await page.goto(origin + '/sign-in');
    tachyon.state.withdrawn = ['eu_reader1'];
    await page.goto(origin + '/account');
    ok('leaving erases the member at once', !server.sql('SELECT * FROM sessions').length);
    tachyon.state.withdrawn = [];
    await page.goto(origin + '/sign-in');
    tachyon.state.withdrawn = ['eu_reader1'];
    const erased = await (await admin('POST', '/admin/members/erase-withdrawn')).json();
    ok('the daily call erases members who left elsewhere', erased.erased === 1 && !server.sql('SELECT * FROM sessions').length, erased);
    ok('the daily call needs the admin token', (await fetch(origin + '/admin/members/erase-withdrawn', {method: 'POST'})).status === 401);
    ok('no script errors', !errors.length, errors);
  } catch (error) { console.error(error, server.log().slice(-(process.env.LOG || 1500))); ok('ran to the end', false); }
  finally { await browser.close(); server.stop(); tachyon.close(); }
})();
