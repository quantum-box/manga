// A stand-in for the TACHYON APIs this server calls. Local tests only.
const http = require('node:http');
const crypto = require('node:crypto');

const b64 = value => Buffer.from(typeof value === 'string' ? value : JSON.stringify(value)).toString('base64url');

exports.start = async port => {
  const {privateKey, publicKey} = crypto.generateKeyPairSync('rsa', {modulusLength: 2048});
  const base = `http://localhost:${port}`;
  const issuer = `${base}/end-users/eud_test`;
  const state = {
    member: 'eu_reader1', accessSeconds: 600, down: false, codes: new Map(), refresh: new Map(),
    payments: new Map(), withdrawn: [], revoked: 0, refreshes: 0, reused: 0, problems: [],
  };
  const token = member => {
    const now = Math.floor(Date.now() / 1000);
    const body = b64({alg: 'RS256', typ: 'at+jwt', kid: 'k1'}) + '.' +
      b64({iss: issuer, aud: 'manga', client_id: 'manga', sub: member, exp: now + state.accessSeconds});
    const refresh_token = crypto.randomUUID();
    state.refresh.set(refresh_token, member);
    return {access_token: body + '.' + crypto.sign('sha256', Buffer.from(body), privateKey).toString('base64url'), refresh_token};
  };
  const server = http.createServer(async (req, res) => {
    let body = ''; for await (const part of req) body += part;
    const url = new URL(req.url, base);
    const send = (status, value, headers = {}) => { res.writeHead(status, {'content-type': 'application/json', ...headers}); res.end(JSON.stringify(value)); };
    if (state.down) return send(503, {});
    const path = url.pathname.replace('/end-users/eud_test', '');
    if (path === '/oauth2/authorize') {
      const q = url.searchParams, code = crypto.randomUUID();
      state.codes.set(code, {challenge: q.get('code_challenge'), redirect: q.get('redirect_uri'), member: state.member});
      const back = new URL(q.get('redirect_uri'));
      back.search = new URLSearchParams({code, state: q.get('state'), iss: issuer});
      return send(303, {}, {location: back.href});
    }
    if (path === '/account') return send(303, {}, {location: url.searchParams.get('redirect_uri') + '?account=done'});
    if (path === '/oauth2/jwks') return send(200, {keys: [{kid: 'k1', ...publicKey.export({format: 'jwk'})}]});
    if (path === '/oauth2/token' || path === '/oauth2/revoke' || path === '/members/status') {
      const form = new URLSearchParams(body);
      if (form.get('client_secret') !== 'fake-client-secret') return send(401, {error: 'invalid_client'});
      if (path === '/members/status') {
        const asked = form.get('members').split(' ');
        return send(200, {withdrawn: asked.filter(id => state.withdrawn.includes(id)), unknown: []});
      }
      if (path === '/oauth2/revoke') { state.revoked++; state.refresh.delete(form.get('token')); return send(200, {}); }
      if (form.get('grant_type') === 'authorization_code') {
        const code = state.codes.get(form.get('code')); state.codes.delete(form.get('code'));
        const challenge = crypto.createHash('sha256').update(form.get('code_verifier') || '').digest('base64url');
        if (!code || code.challenge !== challenge || code.redirect !== form.get('redirect_uri')) return send(400, {error: 'invalid_grant'});
        return send(200, token(code.member));
      }
      const member = state.refresh.get(form.get('refresh_token'));
      if (!member || state.withdrawn.includes(member)) { state.reused++; return send(400, {error: 'invalid_grant'}); }
      state.refresh.delete(form.get('refresh_token')); state.refreshes++;
      return send(200, token(member));
    }
    if (path === '/v1/graphql' || path === '/v1/payment/stripe/payment-intents/confirm') {
      if (req.headers.authorization !== 'Bearer fake-payment-key' || req.headers['x-operator-id'] !== 'tn_test') return send(401, {});
      const asked = JSON.parse(body);
      if (path === '/v1/graphql') {
        const input = asked.variables.input;
        let id = [...state.payments.keys()].find(key => state.payments.get(key).key === input.idempotencyKey);
        if (!id) {
          id = 'pi_' + crypto.randomUUID();
          state.payments.set(id, {key: input.idempotencyKey, status: 'requires_payment_method', amount: input.amountMinorUnits,
            currency: input.currency.toLowerCase(), metadata: Object.fromEntries(input.metadata.map(m => [m.key, m.value]))});
        }
        return send(200, {data: {createPublicPaymentIntent: {clientSecret: id + '_secret_x', publishableKey: 'pk_test_fake', paymentIntentId: id, stripeAccount: null}}});
      }
      const payment = state.payments.get(asked.paymentIntentId);
      if (!payment || asked.tenantId !== 'tn_test') return send(404, {});
      return send(200, {paymentIntentId: asked.paymentIntentId, status: payment.status, amountMinorUnits: payment.amount, currency: payment.currency, metadata: payment.metadata});
    }
    send(404, {});
  });
  await new Promise(done => server.listen(port, done));
  return {state, issuer, base, close: () => server.close()};
};
