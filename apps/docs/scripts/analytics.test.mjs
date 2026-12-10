// node --test scripts/analytics.test.mjs
import assert from 'node:assert/strict';
import { test } from 'node:test';
import vm from 'node:vm';
import { ANALYTICS_HOST, ANALYTICS_SCRIPT, CONSENT_KEY, GTM_CONTAINER, analyticsHost, storedConsent } from '../.vitepress/theme/analytics.mjs';

// Runs the <head> script against a fake page on `host`, with `stored` as
// the localStorage value of the consent key.
function run(host, stored = null) {
  const appended = [];
  const window = {};
  const context = {
    window,
    location: { hostname: host },
    localStorage: { getItem: (key) => (key === CONSENT_KEY ? stored : null) },
    document: {
      createElement: () => ({}),
      head: { appendChild: (el) => appended.push(el) },
    },
  };
  context.gtag = (...args) => window.gtag(...args);
  vm.runInNewContext(ANALYTICS_SCRIPT, context);
  const commands = (window.dataLayer ?? []).map((entry) => (entry.length === undefined ? entry : Array.from(entry)));
  return { window, appended, commands };
}

test('copies of the docs on any other host measure nothing', () => {
  for (const host of ['localhost', '127.0.0.1', 'docs.example.com', `evil-${ANALYTICS_HOST}`, `${ANALYTICS_HOST}.example.com`]) {
    const { window, appended } = run(host);
    assert.equal(window.dataLayer, undefined, host);
    assert.equal(appended.length, 0, host);
    assert.equal(analyticsHost(host), false, host);
  }
});

test('on the public site, consent is denied before Tag Manager loads', () => {
  const { window, appended, commands } = run(ANALYTICS_HOST);
  assert.equal(typeof window.gtag, 'function');
  const [first] = commands;
  assert.deepEqual(first.slice(0, 2), ['consent', 'default']);
  for (const key of ['ad_storage', 'ad_user_data', 'ad_personalization', 'analytics_storage']) {
    assert.equal(first[2][key], 'denied', key);
  }
  assert.ok(!commands.some((c) => c[0] === 'consent' && c[1] === 'update'), 'no update without a stored choice');
  assert.equal(commands.at(-1).event, 'gtm.js');
  assert.equal(appended.length, 1);
  assert.equal(appended[0].src, `https://www.googletagmanager.com/gtm.js?id=${GTM_CONTAINER}`);
  assert.equal(appended[0].async, true);
});

test('a stored acceptance is applied before Tag Manager loads; a rejection or junk is not', () => {
  const accepted = run(ANALYTICS_HOST, JSON.stringify({ granted: true, timestamp: 1 })).commands;
  const update = accepted.findIndex((c) => c[0] === 'consent' && c[1] === 'update');
  assert.ok(update > 0);
  assert.equal(accepted[update][2].analytics_storage, 'granted');
  assert.ok(update < accepted.findIndex((c) => c.event === 'gtm.js'));
  for (const stored of [JSON.stringify({ granted: false }), '{not json', '"yes"']) {
    const commands = run(ANALYTICS_HOST, stored).commands;
    assert.ok(!commands.some((c) => c[0] === 'consent' && c[1] === 'update'), stored);
  }
});

test('the stored choice reads the website format', () => {
  const storage = (value) => ({ getItem: () => value });
  assert.equal(storedConsent(storage(JSON.stringify({ granted: true, timestamp: 1 }))), true);
  assert.equal(storedConsent(storage(JSON.stringify({ granted: false, timestamp: 1 }))), false);
  assert.equal(storedConsent(storage(null)), null);
  assert.equal(storedConsent(storage('{bad')), null);
  assert.equal(storedConsent(storage(JSON.stringify({ granted: 'yes' }))), null);
});
