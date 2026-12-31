// Runs the built Worker locally against the fake TACHYON.
const {spawn, execFileSync} = require('node:child_process');
const {mkdtempSync, rmSync} = require('node:fs');
const {tmpdir} = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const zlib = require('node:zlib');

const cwd = path.join(__dirname, '..');
const config = process.env.WRANGLER_CONFIG || 'wrangler.local.toml';
exports.origin = 'http://localhost:8792';
exports.adminToken = crypto.randomBytes(32).toString('hex');

let failed = 0;
exports.ok = (name, passed, detail) => {
  if (!passed) failed++;
  console.log(passed ? 'ok  ' : 'FAIL', name, passed ? '' : detail ?? '');
};

exports.serve = async vars => {
  const store = mkdtempSync(path.join(tmpdir(), 'manga-test-'));
  const env = {...process.env, WRANGLER_SEND_METRICS: 'false', CI: '1'};
  execFileSync('npx', ['--yes', 'wrangler', 'd1', 'migrations', 'apply', 'DB', '--local', '--config', config, '--persist-to', store], {cwd, env, stdio: 'pipe'});
  const all = {ADMIN_TOKEN: exports.adminToken, APP_ORIGIN: exports.origin, ...vars};
  const child = spawn('npx', ['--yes', 'wrangler', 'dev', '--config', config, '--port', '8792', '--persist-to', store,
    ...Object.entries(all).flatMap(([k, v]) => ['--var', `${k}:${v}`])], {cwd, env, detached: true});
  let log = ''; child.stdout.on('data', d => log += d); child.stderr.on('data', d => log += d);
  for (let i = 0; ; i++) {
    try { if ((await fetch(exports.origin + '/health')).ok) break; } catch {}
    if (i > 240) throw new Error(log);
    await new Promise(done => setTimeout(done, 500));
  }
  return {
    log: () => log,
    sql: query => JSON.parse(execFileSync('npx', ['--yes', 'wrangler', 'd1', 'execute', 'DB', '--local', '--json', '--config', config, '--persist-to', store, '--command', query], {cwd, env, stdio: ['ignore', 'pipe', 'ignore']}))[0].results,
    stop: () => { process.kill(-child.pid); rmSync(store, {recursive: true, force: true}); process.exitCode = failed ? 1 : 0; },
  };
};

exports.admin = (method, route, body, type = 'application/json') => fetch(exports.origin + route, {
  method, body, headers: {authorization: 'Bearer ' + exports.adminToken, ...(body && {'content-type': type})},
});

exports.png = rgb => {
  const chunk = (type, data) => {
    const size = Buffer.alloc(4); size.writeUInt32BE(data.length);
    const crc = Buffer.alloc(4); crc.writeUInt32BE(zlib.crc32(Buffer.concat([Buffer.from(type), data])));
    return Buffer.concat([size, Buffer.from(type), data, crc]);
  };
  const head = Buffer.alloc(13); head.writeUInt32BE(390, 0); head.writeUInt32BE(300, 4); head[8] = 8; head[9] = 2;
  const row = Buffer.concat([Buffer.from([0]), ...Array(390).fill(Buffer.from(rgb))]);
  return Buffer.concat([Buffer.from('89504e470d0a1a0a', 'hex'), chunk('IHDR', head),
    chunk('IDAT', zlib.deflateSync(Buffer.concat(Array(300).fill(row)))), chunk('IEND', Buffer.alloc(0))]);
};
