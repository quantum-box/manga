// Buying, closed tabs, webhooks and refunds, through a real browser.
// Stripe's script is replaced by a stand-in: no payment data is involved.
const crypto = require('node:crypto');
const {chromium} = require('playwright');
const fake = require('./fake-tachyon.cjs');
const {origin, ok, serve, admin, png} = require('./harness.cjs');

const secret = 'whsec_fake';
const stripeScript = `window.Stripe = () => ({
  elements: ({clientSecret}) => ({clientSecret, create: () => {
    const on = {};
    return {on: (name, run) => { on[name] = run; }, mount: el => {
      el.textContent = 'カード入力欄';
      window.fieldsReady = () => on.ready();
      window.fieldsFailed = () => on.loaderror();
      if (!window.holdFields) on.ready();
    }};
  }}),
  confirmPayment: async ({elements}) => window.fakePay(elements.clientSecret),
});`;
const event = (type, object, {key = secret, age = 0, tenant = 'tn_test'} = {}) => {
  const body = JSON.stringify({type, data: {object}}), t = Math.floor(Date.now() / 1000) - age;
  const v1 = crypto.createHmac('sha256', key).update(`${t}.${body}`).digest('hex');
  return fetch(`${origin}/v1/webhooks/tachyon/stripe/${tenant}`, {method: 'POST', body, headers: {'stripe-signature': `t=${t},v1=${v1}`}}).then(r => r.status);
};

(async () => {
  const tachyon = await fake.start(8793), {state} = tachyon;
  const server = await serve({
    MEMBER_ISSUER: tachyon.issuer, MEMBER_CLIENT_ID: 'manga', MEMBER_CLIENT_SECRET: 'fake-client-secret',
    TACHYON_API_URL: tachyon.base, TACHYON_TENANT_ID: 'tn_test', TACHYON_PAYMENT_API_KEY: 'fake-payment-key', PAYMENT_WEBHOOK_SECRET: secret,
  });
  const browser = await chromium.launch();
  try {
    const publish = async (id, number) => {
      for (const [name, rgb] of [['a.png', [60, 90, 60]], ['b.png', [90, 60, 60]]])
        ok(`stores ${id}/${name}`, (await admin('PUT', `/admin/images/${id}/${name}`, png(rgb), 'image/png')).ok);
      const episode = {title: '塔の農夫は、英雄を食わせる', subtitle: `テスト話${number}`, cover: 'a.png', previewBlocks: 1, blocks: ['a.png', 'b.png'].map(src => ({type: 'image', src, alt: src}))};
      const response = await admin('PUT', `/admin/paid-episodes/${id}`, JSON.stringify(episode));
      ok(`publishes ${id}`, response.ok, response.ok ? '' : await response.text());
    };
    const ids = [21, 22, 23].map(n => `tower-farm-kitchen-episode-${n}-rtest`);
    for (const [i, id] of ids.entries()) await publish(id, 21 + i);

    const context = await browser.newContext({viewport: {width: 390, height: 844}});
    await context.route('https://js.stripe.com/**', route => route.fulfill({contentType: 'text/javascript', body: stripeScript}));
    let outcome = 'succeeded';
    await context.exposeFunction('fakePay', clientSecret => {
      if (outcome === 'declined') return {error: {message: 'カードが拒否されました'}};
      state.payments.get(clientSecret.split('_secret_')[0]).status = outcome;
      return {};
    });
    const page = await context.newPage(); page.setDefaultTimeout(6000);
    const errors = []; page.on('pageerror', e => errors.push(e.message));
    const url = id => `${origin}/?episode=${id}`;
    const image = (id, name) => page.evaluate(path => fetch(path).then(r => r.status), `/images/${id}/${name}`);
    const buy = id => page.evaluate(episode => fetch('/api/purchases', {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({episode})}).then(async r => ({status: r.status, ...(r.ok ? await r.json() : {})})), id);
    const orders = () => server.sql('SELECT * FROM orders ORDER BY created_at');

    await page.goto(url(ids[0]));
    ok('a visitor cannot start a purchase', (await buy(ids[0])).status === 401);
    await page.getByRole('link', {name: 'ログインして続きを読む'}).click();
    await page.waitForURL(url(ids[0]));
    const button = page.getByRole('button', {name: '60円（税込）で続きを読む'});
    await button.waitFor();
    ok('locked before paying', await image(ids[0], 'a.png') === 200 && await image(ids[0], 'b.png') === 404);
    if (process.env.SHOTS) await page.screenshot({path: process.env.SHOTS + '/paywall.png', fullPage: true});

    await page.evaluate(() => { window.holdFields = true; });
    await button.click();
    const pay = page.getByRole('button', {name: '60円（税込）を支払う'});
    await pay.waitFor();
    ok('cannot pay before the card fields are ready', await pay.isDisabled());
    await page.evaluate(() => window.fieldsFailed());
    await page.getByText('支払いを始められませんでした').waitFor();
    await button.click(); await pay.waitFor();
    await page.evaluate(() => window.fieldsReady());
    ok('can pay once they are, also after a failed start', await pay.isEnabled());
    outcome = 'declined'; await pay.click();
    await page.getByText('カードが拒否されました').waitFor();
    ok('a declined card unlocks nothing', await image(ids[0], 'b.png') === 404);
    const many = await Promise.all(Array(6).fill(0).map(() => buy(ids[0])));
    ok('repeated and parallel purchases share one payment', orders().length === 1 && state.payments.size === 1 && many.every(m => m.payment.clientSecret === many[0].payment.clientSecret), orders());
    outcome = 'succeeded'; await pay.click();
    await page.locator('.paywall').waitFor({state: 'detached'});
    ok('paying opens the rest', await image(ids[0], 'b.png') === 200 && orders()[0].status === 'paid' && !orders()[0].payment_form, orders());
    ok('a bought episode is not sold twice', (await buy(ids[0])).purchased && orders().length === 1);
    await page.goto(origin + '/?mypage');
    await page.locator('.purchases a').waitFor();
    ok('my page lists it', await page.locator('.purchases a').count() === 1, await page.locator('body').innerText());
    if (process.env.SHOTS) await page.screenshot({path: process.env.SHOTS + '/mypage.png', fullPage: true});

    await buy(ids[1]);
    const second = orders()[1], payment = state.payments.get(second.payment_intent_id);
    const object = {id: second.payment_intent_id, status: 'succeeded', amount: 60, currency: 'jpy', metadata: {order_id: second.id}};
    ok('refuses a wrong signature', await event('payment_intent.succeeded', object, {key: 'other'}) === 400);
    ok('refuses an old event', await event('payment_intent.succeeded', object, {age: 400}) === 400);
    ok('refuses another tenant', await event('payment_intent.succeeded', object, {tenant: 'tn_other'}) === 400);
    await event('payment_intent.succeeded', {...object, amount: 1});
    await event('payment_intent.succeeded', {...object, metadata: {order_id: orders()[0].id}});
    ok('refuses a wrong amount or order', orders()[1].status === 'pending', orders());
    payment.status = 'succeeded'; payment.amount = 1;
    await page.goto(url(ids[1])); await page.locator('.paywall').waitFor();
    ok('also when TACHYON is asked', orders()[1].status === 'pending');
    payment.amount = 60;
    await page.goto(url(ids[1])); await page.locator('.reader img, img').nth(1).waitFor({state: 'attached'});
    ok('a payment finished in a closed tab opens on the next visit', orders()[1].status === 'paid' && await image(ids[1], 'b.png') === 200, orders());

    await buy(ids[2]);
    const third = orders()[2], paid = {id: third.payment_intent_id, status: 'succeeded', amount: 60, currency: 'jpy', metadata: {order_id: third.id}};
    ok('the event alone is enough, and may repeat', await event('payment_intent.succeeded', paid) === 200 && await event('payment_intent.succeeded', paid) === 200 && orders()[2].status === 'paid');
    ok('unknown payments are accepted and ignored', await event('payment_intent.succeeded', {...paid, id: 'pi_other'}) === 200);
    const refund = refunded => event('charge.refunded', {id: 'ch_1', payment_intent: paid.id, amount: 60, currency: 'jpy', refunded, metadata: {}});
    await refund(false);
    ok('a partial refund keeps the episode', await image(ids[2], 'b.png') === 200);
    await refund(true); await event('payment_intent.succeeded', paid);
    ok('a full refund locks it for good', orders()[2].status === 'refunded' && await image(ids[2], 'b.png') === 404, orders());
    ok('it can be bought again', (await buy(ids[2])).payment && orders().length === 4);

    const later = orders()[3];
    state.payments.get(later.payment_intent_id).status = 'canceled';
    const again = await buy(ids[2]);
    ok('a canceled payment starts over', again.payment && orders()[3].status === 'canceled' && orders().length === 5, again);

    const cross = await fetch(origin + '/api/purchases', {method: 'POST', headers: {origin: 'https://evil.example'}, body: '{}'});
    ok('another site cannot start a purchase', cross.status === 403);
    state.down = true;
    await page.goto(url(ids[2])); await page.locator('.paywall').waitFor();
    ok('an outage keeps the preview and bought episodes', await image(ids[0], 'b.png') === 200);
    state.down = false;

    const other = await browser.newContext(), stranger = await other.newPage();
    state.member = 'eu_reader2'; await stranger.goto(origin + '/sign-in');
    ok('another member does not get the episode', await stranger.evaluate(path => fetch(path).then(r => r.status), `/images/${ids[0]}/b.png`) === 404);
    state.withdrawn = ['eu_reader1'];
    await admin('POST', '/admin/members/erase-withdrawn');
    ok('leaving keeps the sale without the member', orders().length === 5 && orders().every(o => o.member_id === 'withdrawn:' + o.id && !o.payment_form), orders());
    ok('no script errors', !errors.length, errors);
  } catch (error) { for (const p of browser.contexts().flatMap(c => c.pages())) console.error(p.url(), await p.locator('body').innerText()); console.error(error, server.log().slice(-(process.env.LOG || 1500))); ok('ran to the end', false); }
  finally { await browser.close(); server.stop(); tachyon.close(); }
})();
