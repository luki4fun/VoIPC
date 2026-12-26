// The website's server setup page: one schema, three places that show it.
//
//   node tools/voipc.mjs site-config           write them
//   node tools/voipc.mjs site-config --check   fail if any is stale, or the generator's checks fail
//
// website/config/schema.json is the source. From it this writes:
// - the "Every key" reference in docs/OPERATING.md §13,
// - the reference and the embedded copy of the schema in website/config.html,
// - the generator's output for a set of answers, as fixtures the relay's own test
//   loads (crates/voipc-server/src/site_config_tests.rs): every one must parse and
//   pass `validate()`, so a key the page writes and the relay refuses fails CI.
// It also runs the generator's own checks: each rule fires, every secret is
// <generate>, values are escaped, and each setup.sh passes `sh -n` and `bash -n`.
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { spawnSync } from 'node:child_process';
import vm from 'node:vm';
import assert from 'node:assert/strict';
import { fail, ok, ROOT } from '../lib.mjs';

const CONFIG = join(ROOT, 'website', 'config');
const FIXTURES = join(ROOT, 'crates', 'voipc-server', 'tests', 'fixtures', 'site-config');
const OPERATING = join(ROOT, 'docs', 'OPERATING.md');
const PAGE = join(ROOT, 'website', 'config.html');
const DOCS = 'https://github.com/luki4fun/voipc/blob/main/docs/';

/** generate.js as the page loads it: a classic script, here with a `module` to hand its API to. */
export function loadGenerator() {
  // In this realm, so its arrays and objects compare as ours do
  const m = { exports: {} };
  vm.compileFunction(readFileSync(join(CONFIG, 'generate.js'), 'utf8'), ['module'], { filename: 'generate.js' })(m);
  return m.exports;
}

export function loadSchema() {
  return JSON.parse(readFileSync(join(CONFIG, 'schema.json'), 'utf8'));
}

// ── Fixtures: answer sets that between them write every key ─────────

function answers(G, change) {
  const a = G.start();
  a.address = 'voice.example.org';
  change(a);
  return a;
}

function fixtureSets(G) {
  return {
    'quick-systemd-letsencrypt': answers(G, () => {}),
    'quick-docker-selfsigned': answers(G, (a) => {
      Object.assign(a, { address: '203.0.113.7', target: 'docker', cert: 'selfsigned', preset: 'gaming' });
      a.values['accounts.mode'] = 'optional';
      a.values.server_name = 'Friday crew';
    }),
    'quick-folder': answers(G, (a) => {
      Object.assign(a, { address: 'localhost', target: 'folder', cert: 'selfsigned', preset: 'none' });
      a.values.admin_token = null;
    }),
    'ipv6-selfsigned': answers(G, (a) => {
      Object.assign(a, { address: '2001:db8::7', cert: 'selfsigned' });
    }),
    'own-cert-accounts-required': answers(G, (a) => {
      Object.assign(a, { cert: 'own', ownCert: '/etc/ssl/voipc/fullchain.pem', ownKey: '/etc/ssl/voipc/privkey.pem', providers: ['discord', 'google'] });
      Object.assign(a.values, {
        'accounts.mode': 'required',
        'accounts.registration': 'open',
        'accounts.public_url': 'https://voice.example.org:9987',
        'accounts.cloud': false,
        'accounts.retention_days': 1,
        'accounts.modlog_days': 1,
        'accounts.quota_mb': 1,
        'accounts.kept_window': 1,
        'accounts.kept_seats': 0,
        'accounts.key_file': '/var/lib/voipc/voipc-accounts.key',
        'accounts.db_connections': 64,
        'accounts.password_sign_ins_per_15min': 1,
        'accounts.signups_per_hour': 1,
        'accounts.unclaimed_days': 0,
        'accounts.archive_days': 3650,
      });
    }),
    'postgres-group-key-off': answers(G, (a) => {
      Object.assign(a.values, {
        'accounts.mode': 'optional',
        // A quote and a backslash in a password: the file has to carry them escaped
        'accounts.database': 'postgres://voipc:pa"ss\\word@db.example.org/voipc?sslmode=verify-full',
        group_key: false,
        max_users: 20000,
      });
    }),
    roleplay: answers(G, (a) => {
      a.preset = 'roleplay';
      Object.assign(a.values, { server_name: 'Los Santos RP', new_member_wait_mins: 10080, proximity_enabled: true });
    }),
    family: answers(G, (a) => {
      a.preset = 'family';
      Object.assign(a.values, {
        server_name: 'The Millers',
        server_description: 'Sunday calls, and the "grown-ups" corner',
        max_channel_name_len: 64,
        empty_channel_timeout_secs: 0,
        proximity_enabled: false,
      });
    }),
    'edges-big-shares': answers(G, (a) => {
      a.edges = ['fra1', 'ams-2'];
      Object.assign(a.values, {
        'media.share_viewers': 1000,
        'media.video_egress_mbit': 8000,
        'media.voice_room': 0,
        'pool.local_first': 1000,
        max_connections_per_ip: 256,
        live_lobby: 0,
      });
    }),
    'files-and-emotes-at-limits': answers(G, (a) => {
      Object.assign(a.values, {
        'files.max_size_mb': 65,
        'files.max_total_mb': 65,
        'files.upload_mb_per_hour': 65,
        'files.download_mb_per_hour': 65,
        'files.cache_mins': 60,
        'files.max_age_hours': 1,
        'files.animation_side': 2560,
        'files.animation_mb': 512,
        'files.dir': 'data/files',
        'emotes.max_emote_kb': 1024,
        'emotes.max_sticker_kb': 1024,
        'emotes.max_total_mb': 1024,
        'emotes.dir': 'data/emotes',
      });
    }),
    'files-off-tcp-fallback': answers(G, (a) => {
      Object.assign(a.values, {
        'files.enabled': false,
        'emotes.enabled': false,
        // Read only while on, so not written while off
        'files.max_size_mb': 99,
        tcp_fallback: true,
        host: '0.0.0.0',
        tcp_port: 443,
        udp_port: 443,
        max_users: 1,
        max_connections_per_ip: 2,
      });
    }),
    'self-update': answers(G, (a) => {
      Object.assign(a.values, { 'update.enabled': true, 'update.delay_minutes': 60, 'update.release_candidates': true });
    }),
    'every-key': answers(G, (a) => {
      a.everyKey = true;
      a.values['accounts.mode'] = 'optional';
    }),
    'every-key-accounts-off': answers(G, (a) => {
      a.everyKey = true;
      a.target = 'docker';
    }),
  };
}

function fixtureFiles(G, schema) {
  const out = new Map();
  for (const [name, a] of Object.entries(fixtureSets(G))) {
    const r = G.build(schema, a, { version: 'VERSION' });
    if (r.errors.length) fail(`site-config: fixture ${name} has errors: ${JSON.stringify(r.errors)}`);
    for (const f of r.files) {
      if (f.id === 'toml') out.set(`${name}.server.toml`, f.text);
      if (f.id === 'settings') out.set(`${name}.server_settings.json`, f.text);
    }
  }
  return out;
}

// ── The reference, as Markdown and as HTML ───────────────────────────

function tableOf(key) {
  const dot = key.lastIndexOf('.');
  return dot < 0 ? { table: '', leaf: key } : { table: key.slice(0, dot), leaf: key.slice(dot + 1) };
}

function shownKey(d) {
  if (d.file === 'settings') return d.key;
  const { table, leaf } = tableOf(d.key);
  return table ? `[${table}] ${leaf}` : leaf;
}

function shownDefault(d) {
  if (d.required) return 'required';
  if (d.type === 'edges') return 'none';
  if (d.default === null) return 'unset';
  if (d.default === '') return '""';
  return d.file === 'settings' ? JSON.stringify(d.default) : typeof d.default === 'string' ? JSON.stringify(d.default) : String(d.default);
}

/** Defaults that are words, not values to type. */
const WORDS = new Set(['required', 'unset', 'none']);

const WHEN = { accounts: 'with accounts on', files: 'while [files] is on', emotes: 'while [emotes] is on', edges: 'while edges are set' };

/** What the relay takes, in words; empty where anything of the type goes. */
function allowed(d) {
  const parts = [];
  if (d.values) parts.push(d.values.join(', '));
  if (d.min !== undefined && d.max !== undefined) parts.push(`${d.min} to ${d.max}`);
  else if (d.min !== undefined && d.min > 0) parts.push(`at least ${d.min}`);
  else if (d.max !== undefined) parts.push(`at most ${d.max}`);
  if (d.atLeast) parts.push(`at least ${d.atLeast.split('.').pop()}`);
  if (d.atMost) parts.push(`at most ${d.atMost.replace('.', ' ')}`);
  if (d.minLength) parts.push(`${d.minLength} characters or more`);
  if (d.type === 'edges') parts.push(`names 1 to ${d.nameMaxLength} of a-z, 0-9, -; secrets ${d.secretMinLength}+ characters`);
  if (d.nonEmpty) parts.push('not empty');
  if (d.type === 'url') parts.push('https://host[:port], no path');
  if (d.when && parts.length) parts.push(WHEN[d.when]);
  return parts.join('; ');
}

function docLink(doc) {
  const [file, anchor] = doc.split('#');
  return { file, anchor };
}

function mdCell(s) {
  return s.replace(/\|/g, '\\|');
}

export function renderMarkdown(schema) {
  const lines = [];
  for (const [file, title] of [
    ['toml', '`server.toml`'],
    ['settings', '`server_settings.json`'],
  ]) {
    lines.push(`**${title}**`, '', '| Key | Default | Takes | What it does |', '|---|---|---|---|');
    for (const d of schema.keys.filter((k) => k.file === file)) {
      const { file: doc, anchor } = docLink(d.doc);
      const href = doc === 'OPERATING.md' ? `#${anchor}` : `${doc}${anchor ? '#' + anchor : ''}`;
      const since = d.since ? ` (${d.since})` : '';
      const text = [d.help, d.ref].filter(Boolean).join(' ');
      const def = shownDefault(d);
      const shown = WORDS.has(def) ? def : `\`${def}\``;
      const old = d.deprecated ? ' (gone)' : '';
      lines.push(`| \`${shownKey(d)}\`${since}${old} | ${shown} | ${mdCell(allowed(d))} | ${mdCell(text)} [more](${href}) |`);
    }
    lines.push('');
  }
  return lines.join('\n');
}

function esc(s) {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
}

/** Text with `code` spans, as HTML. */
function richText(s) {
  return s
    .split('`')
    .map((part, i) => (i % 2 ? `<code>${esc(part)}</code>` : esc(part)))
    .join('');
}

export function renderHtml(schema) {
  const out = [];
  for (const g of schema.groups) {
    const keys = schema.keys.filter((k) => k.group === g.id);
    const file = g.file === 'settings' ? 'server_settings.json' : 'server.toml';
    out.push(`<tbody id="ref-group-${g.id}">`);
    out.push(`<tr class="ref-head"><th scope="rowgroup" colspan="3">${esc(g.title)} <span>${file}</span></th></tr>`);
    for (const d of keys) {
      const { file: doc, anchor } = docLink(d.doc);
      const href = `${DOCS}${doc}${anchor ? '#' + anchor : ''}`;
      const take = allowed(d);
      const text = [d.help, d.ref].filter(Boolean).join(' ');
      out.push(
        `<tr id="ref-${d.key}"${d.deprecated ? ' class="old"' : ''}>` +
          `<th scope="row"><code>${esc(shownKey(d))}</code>${d.since ? ` <span class="since">${esc(d.since)}</span>` : ''}</th>` +
          `<td class="def">${WORDS.has(shownDefault(d)) ? esc(shownDefault(d)) : `<code>${esc(shownDefault(d))}</code>`}${take ? `<span>${esc(take)}</span>` : ''}</td>` +
          `<td>${richText(text)} <a href="${esc(href)}">${esc(doc)}</a></td></tr>`
      );
    }
    out.push('</tbody>');
  }
  return out.join('\n');
}

export function embeddedSchema(schema) {
  // `<` as \u003c: nothing in it can close the script element
  return `<script type="application/json" id="config-schema">${JSON.stringify(schema).replace(/</g, '\\u003c')}</script>`;
}

// ── Marked blocks in other files ─────────────────────────────────────

function replaceBlock(text, name, body, file) {
  const start = `<!-- ${name}:start -->`;
  const end = `<!-- ${name}:end -->`;
  const i = text.indexOf(start);
  const j = text.indexOf(end);
  if (i < 0 || j < i) fail(`site-config: ${file} has no ${start} … ${end} block`);
  return text.slice(0, i + start.length) + '\n' + body + '\n' + text.slice(j);
}

function targets(schema) {
  const md = renderMarkdown(schema);
  const list = [
    {
      file: OPERATING,
      make: (t) => replaceBlock(t, 'config-reference', md, 'docs/OPERATING.md'),
    },
  ];
  list.push({
    file: PAGE,
    make: (t) =>
      replaceBlock(replaceBlock(t, 'config-reference', renderHtml(schema), 'website/config.html'), 'config-schema', embeddedSchema(schema), 'website/config.html'),
  });
  return list;
}

// ── The generator's own checks ───────────────────────────────────────

function selfTest(G, schema) {
  const build = (change) => {
    const a = G.start();
    a.address = 'voice.example.org';
    change(a);
    return G.build(schema, a, { version: 'VERSION' });
  };
  const errorKeys = (r) => r.errors.map((e) => e.key);
  const warnKeys = (r) => r.warnings.map((e) => e.key);

  // Quick's defaults, with an address, are a working relay
  assert.deepEqual(build(() => {}).errors, []);
  // An empty address is the one thing Quick cannot guess
  assert.deepEqual(errorKeys(build((a) => (a.address = ''))), ['address']);

  // What the relay refuses, the page refuses
  const refused = [
    ['https:// in the address', (a) => (a.address = 'https://voice.example.org'), 'address'],
    ['a port in the address', (a) => (a.address = 'voice.example.org:9987'), 'address'],
    ["Let's Encrypt for an IP", (a) => (a.address = '203.0.113.7'), 'cert'],
    ["Let's Encrypt in a folder", (a) => (a.target = 'folder'), 'cert'],
    ['a quote in a certificate path', (a) => Object.assign(a, { cert: 'own', ownCert: "/a'b", ownKey: '/k' }), 'ownCert'],
    ['a relative path for Docker', (a) => Object.assign(a, { target: 'docker', cert: 'own', ownCert: 'cert.pem', ownKey: '/k' }), 'ownCert'],
    ['files.max_size_mb 66', (a) => (a.values['files.max_size_mb'] = 66), 'files.max_size_mb'],
    ['files.max_total_mb under max_size_mb', (a) => (a.values['files.max_total_mb'] = 9), 'files.max_total_mb'],
    ['files.max_age_hours under cache_mins', (a) => Object.assign(a.values, { 'files.cache_mins': 61, 'files.max_age_hours': 1 }), 'files.max_age_hours'],
    ['emotes inside files', (a) => (a.values['emotes.dir'] = 'files/emotes'), 'emotes.dir'],
    ['files inside emotes', (a) => (a.values['files.dir'] = './emotes/x'), 'emotes.dir'],
    ['max_connections_per_ip 1', (a) => (a.values.max_connections_per_ip = 1), 'max_connections_per_ip'],
    ['max_users 0', (a) => (a.values.max_users = 0), 'max_users'],
    ['a public_url with a path', (a) => Object.assign(a.values, { 'accounts.mode': 'optional', 'accounts.public_url': 'https://v.example.org/' }), 'accounts.public_url'],
    ['accounts quota 0', (a) => Object.assign(a.values, { 'accounts.mode': 'optional', 'accounts.quota_mb': 0 }), 'accounts.quota_mb'],
    ['self-update in Docker', (a) => Object.assign(a, { target: 'docker' }) && (a.values['update.enabled'] = true), 'update.enabled'],
    ['an edge called FRA', (a) => (a.edges = ['FRA']), 'pool.edges'],
    ['two edges of one name', (a) => (a.edges = ['e1', 'e1']), 'pool.edges'],
    ['local_first over share_viewers', (a) => Object.assign(a, { edges: ['e1'] }) && (a.values['pool.local_first'] = 101), 'pool.local_first'],
    ['roleplay with no game token', (a) => Object.assign(a, { preset: 'roleplay' }) && (a.values.game_token = null), 'game_token'],
    ['a typed admin token', (a) => (a.values.admin_token = 'hunter2hunter2hunter2'), 'admin_token'],
    ['<generate> in a name', (a) => (a.values.server_name = 'x <generate>'), 'server_name'],
    ['a line break in a name', (a) => (a.values.server_name = 'a\nb'), 'server_name'],
    ['new_member_wait_mins over a week', (a) => (a.values.new_member_wait_mins = 10081), 'new_member_wait_mins'],
    ['max_channel_name_len 65', (a) => (a.values.max_channel_name_len = 65), 'max_channel_name_len'],
  ];
  for (const [what, change, key] of refused) {
    assert.ok(errorKeys(build(change)).includes(key), `refused: ${what} (errors ${JSON.stringify(build(change).errors)})`);
  }
  // Read only while on: a key of a table that is off never stops the page
  assert.deepEqual(build((a) => Object.assign(a.values, { 'files.enabled': false, 'files.max_size_mb': 99 })).errors, []);
  assert.deepEqual(build((a) => Object.assign(a.values, { 'accounts.quota_mb': 0 })).errors, []);

  const warned = [
    ['ports that differ', (a) => (a.values.udp_port = 9988), 'udp_port'],
    ['SQLite past 10,000', (a) => Object.assign(a.values, { 'accounts.mode': 'optional', max_users: 10001 }), 'accounts.database'],
    ['public_url on self-signed', (a) => Object.assign(a, { cert: 'selfsigned' }) && Object.assign(a.values, { 'accounts.mode': 'optional', 'accounts.public_url': 'https://v.example.org:9987' }), 'accounts.public_url'],
    ['a long server name', (a) => (a.values.server_name = 'x'.repeat(33)), 'server_name'],
    ['a server name like an address', (a) => (a.values.server_name = 'join voice.example.org'), 'server_name'],
  ];
  for (const [what, change, key] of warned) {
    const r = build(change);
    assert.ok(warnKeys(r).includes(key), `warned: ${what}`);
    assert.deepEqual(r.errors, [], `only warned: ${what}`);
  }

  // Secrets: every slot holds <generate>, and nothing that looks made up
  const r = build((a) => Object.assign(a, { preset: 'roleplay', edges: ['e1', 'e2'] }));
  const toml = r.files.find((f) => f.id === 'toml').text;
  const settings = r.files.find((f) => f.id === 'settings').text;
  assert.match(toml, /^admin_token = "<generate>"$/m);
  assert.match(toml, /^e1 = "<generate>"$/m);
  assert.match(toml, /^e2 = "<generate>"$/m);
  assert.equal(JSON.parse(settings).game_token, '<generate>');
  for (const f of r.files) assert.doesNotMatch(f.text, /[0-9a-f]{32}/, `${f.name} holds no secret`);

  // Escaping: what goes in comes out, in TOML and in JSON
  const tricky = 'Quote " back\\slash é 🎧';
  const esc = build((a) => Object.assign(a.values, { server_name: tricky, 'accounts.mode': 'optional', 'accounts.database': `sqlite://${tricky}.db` }));
  assert.equal(JSON.parse(esc.files.find((f) => f.id === 'settings').text).server_name, tricky);
  assert.match(esc.files.find((f) => f.id === 'toml').text, /^database = "sqlite:\/\/Quote \\" back\\\\slash é 🎧\.db"$/m);

  // Docker: on the server's network, whose firewall then has to let the ports in; a port under
  // 1024 is published instead, as the image's user may not open it
  const docker = (port) =>
    build((a) => Object.assign(a, { target: 'docker' }) && Object.assign(a.values, { tcp_port: port, udp_port: port })).files.find((f) => f.id === 'script').text;
  const [own, published] = [docker(9987), docker(443)];
  assert.match(own, /^ {2}--network host \\$/m);
  assert.doesNotMatch(own, /^ {2}-p /m);
  assert.match(own, /^ {2}ufw allow 9987\/udp$/m);
  assert.match(published, /^ {2}-p 443:443\/tcp -p 443:443\/udp \\$/m);
  assert.doesNotMatch(published, /--network host|ufw allow 443/);
  // `health` asks over TCP, and says so
  for (const target of ['systemd', 'docker']) {
    const script = build((a) => Object.assign(a, { target }) && (a.values.udp_port = 9988)).files.find((f) => f.id === 'script').text;
    const said = [...script.matchAll(/^ {2}echo "(.*)"$/gm)].map((m) => m[1]).join(' ');
    assert.match(said, /This checked TCP only\..* UDP port 9988 is closed at your provider\./);
    // A run that stopped halfway leaves the file this guard looks for
    assert.match(said, /exists\. If an earlier run of this script stopped before its end, delete that file/);
  }

  // Fedora and RHEL relatives. SELinux lets systemd start no file with a state directory's label,
  // and a container read nothing without one of its own
  const scriptFor = (change) => build(change).files.find((f) => f.id === 'script').text;
  const updating = scriptFor((a) => (a.values['update.enabled'] = true));
  assert.match(updating, /ln -sf .*\n(?:# .*\n)*if \[ "\$\(getenforce [^\n]*\n(?: .*\n)*fi\n/);
  assert.match(updating, /files='\/var\/lib\/voipc\/bin\(\/\.\*\)\?'\n +semanage fcontext -a -t bin_t "\$files"/);
  assert.match(updating, /restorecon -R \/var\/lib\/voipc\/bin/);
  assert.match(updating, /chcon -R -t bin_t \/var\/lib\/voipc\/bin/);
  assert.doesNotMatch(scriptFor(() => {}), /semanage|chcon/);
  const mounts = scriptFor((a) => Object.assign(a, { target: 'docker', preset: 'gaming' })).match(/-v \/\S+/g);
  assert.deepEqual(mounts, ['-v /srv/voipc:/data:Z', '-v /srv/voipc:/data:Z']);
  // Their certbot leaves its renewal timer off
  for (const target of ['systemd', 'docker']) {
    const timer = /certbot certonly [^]*certbot-renew\.timer [^]*systemctl enable --now "\$t"/;
    assert.match(scriptFor((a) => Object.assign(a, { target })), timer, target);
    assert.doesNotMatch(scriptFor((a) => Object.assign(a, { target, cert: 'selfsigned' })), /renew\.timer/, target);
  }
  // Nothing says it is done: the relay may not have answered
  for (const target of ['systemd', 'docker', 'folder']) {
    const script = scriptFor((a) => Object.assign(a, { target, cert: 'selfsigned' }));
    assert.doesNotMatch(script, /\bDone\b/, target);
    assert.match(script, /^People join at https:/m, target);
    if (target !== 'folder') assert.match(script, /does not answer yet: .*\n {2}echo "What follows holds once it does\."\nfi/, target);
  }

  // Every setup.sh, for every way of running it and every certificate, parses as sh and bash,
  // and no file in it can end its heredoc early
  const shells = ['sh', 'bash', 'dash'].filter((s) => spawnSync('sh', ['-c', `command -v ${s}`]).status === 0);
  // Opt-in until a run of it here has been seen green: CI's runners have it, this machine did not
  const shellcheck = process.env.VOIPC_SHELLCHECK === '1' && spawnSync('sh', ['-c', 'command -v shellcheck']).status === 0;
  let scripts = 0;
  for (const target of ['systemd', 'docker', 'folder']) {
    for (const cert of ['letsencrypt', 'selfsigned', 'own']) {
      if (target === 'folder' && cert === 'letsencrypt') continue;
      for (const extra of [false, true]) {
        const s = build((a) => {
          Object.assign(a, { target, cert, ownCert: '/etc/ssl/c.pem', ownKey: '/etc/ssl/k.pem' });
          if (extra) {
            a.preset = 'roleplay';
            a.providers = ['discord'];
            a.edges = ['e1'];
            Object.assign(a.values, { 'accounts.mode': 'optional', 'update.enabled': target !== 'docker' });
          }
        });
        assert.deepEqual(s.errors, [], `${target}/${cert}/${extra}`);
        const script = s.files.find((f) => f.id === 'script').text;
        for (const f of s.files) {
          if (f.id !== 'script') assert.ok(!/^VOIPC_EOF$/m.test(f.text), `${f.name} ends no heredoc`);
          // The console shows 74 columns unwrapped at 1440 px; only a path from the answers may run past
          for (const line of f.text.split('\n')) {
            const path = [s.values.cert_path, s.values.key_path].some((p) => line.includes(p));
            assert.ok(line.length <= 74 || path, `${f.name} (${target}, ${cert}, ${extra}) has a line of ${line.length}: ${line}`);
          }
        }
        for (const sh of shells) {
          const p = spawnSync(sh, ['-n'], { input: script });
          assert.equal(p.status, 0, `${sh} -n setup.sh (${target}, ${cert}, ${extra}): ${p.stderr}`);
        }
        if (shellcheck) {
          const p = spawnSync('shellcheck', ['-s', 'sh', '-S', 'warning', '-'], { input: script });
          assert.equal(p.status, 0, `shellcheck setup.sh (${target}, ${cert}, ${extra}):\n${p.stdout}`);
        }
        scripts++;
      }
    }
  }
  return { scripts, shells: shells.join(', ') + (shellcheck ? ', shellcheck' : '') };
}

// ── The task ─────────────────────────────────────────────────────────

export default function siteConfig(_task, args) {
  const check = args.includes('--check');
  const G = loadGenerator();
  const schema = loadSchema();
  const t = selfTest(G, schema);
  ok(`generator checks pass (${t.scripts} setup scripts through ${t.shells})`);

  const stale = [];
  const want = fixtureFiles(G, schema);
  const have = existsSync(FIXTURES) ? readdirSync(FIXTURES) : [];
  for (const [name, text] of want) {
    const file = join(FIXTURES, name);
    if (!existsSync(file) || readFileSync(file, 'utf8') !== text) {
      stale.push(`crates/voipc-server/tests/fixtures/site-config/${name}`);
      if (!check) {
        mkdirSync(FIXTURES, { recursive: true });
        writeFileSync(file, text);
      }
    }
  }
  for (const name of have) {
    if (!want.has(name)) {
      stale.push(`crates/voipc-server/tests/fixtures/site-config/${name} (no longer made)`);
      if (!check) rmSync(join(FIXTURES, name));
    }
  }
  for (const { file, make } of targets(schema)) {
    const before = readFileSync(file, 'utf8');
    const after = make(before);
    if (after !== before) {
      stale.push(file.slice(ROOT.length + 1));
      if (!check) writeFileSync(file, after);
    }
  }

  if (check && stale.length) {
    fail(`site-config: stale, run \`npm run site:config\`:\n  ${stale.join('\n  ')}`);
  }
  ok(check ? `site config in step with website/config/schema.json (${want.size} fixtures)` : stale.length ? `wrote ${stale.join(', ')}` : 'nothing to write');
}
