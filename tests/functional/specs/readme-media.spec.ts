import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { expect, test } from '@playwright/test';
import { ALIAS, provisionAwsTenant } from '../support/aws-tenant.js';
import { seedOwner, signIn } from '../support/seed.js';
import { openSection, selectOrganization } from '../support/shell.js';

// The README's pictures, taken from the real console: a tenant set up
// through the admin UI as in connect-aws, some traffic from an application,
// then the Playground (recorded) and the usage dashboard. Model answers come
// from the suite's stand-in Bedrock (fakes/aws.mjs), so no model is billed.
//
// Runs only when README_MEDIA names the directory for the raw captures;
// tests/functional/readme-media.sh runs it and turns them into the files
// under apps/docs/public/images/.

const out = process.env.README_MEDIA;
const size = { width: 1366, height: 860 };
const PROMPTS = [
  'Summarize ticket #4521 in one line',
  'Draft a reply to a refund request',
  'Classify this message: "my invoice is wrong"',
  'Translate to French: your order has shipped',
  'Extract the order number from: order A-1093 arrived damaged',
  'Summarize ticket #4522 in one line',
];

test.describe('README media', () => {
  test.skip(!out, 'README_MEDIA is not set');

  test('the console, recorded', async ({ browser }) => {
    test.setTimeout(240_000);
    mkdirSync(out!, { recursive: true });
    const baseURL = process.env.GATEWAY_URL ?? 'http://localhost:18180';
    const owner = await seedOwner('readme', 'Acme Support');

    let secret = '';
    await test.step('set up the tenant through the console', async () => {
      const context = await browser.newContext({ baseURL, viewport: size });
      await signIn(context, owner, baseURL);
      secret = await provisionAwsTenant(await context.newPage(), owner, 'support-bot');
      await context.close();
    });

    await test.step('an application calls the gateway', async () => {
      for (const content of PROMPTS) {
        const response = await fetch(`${baseURL}/api/inference/v1/chat/completions`, {
          method: 'POST',
          headers: {
            authorization: `Bearer ${secret}`,
            'idempotency-key': crypto.randomUUID(),
            'content-type': 'application/json',
          },
          body: JSON.stringify({ model: ALIAS, messages: [{ role: 'user', content }] }),
        });
        expect(response.status).toBe(200);
      }
    });

    // The recording starts with the page; marks note when the part worth
    // keeping starts and ends, for readme-media.sh to cut.
    const context = await browser.newContext({ baseURL, viewport: size, recordVideo: { dir: out!, size } });
    await signIn(context, owner, baseURL);
    const page = await context.newPage();
    const opened = Date.now();
    await page.goto('/admin/overview');
    await selectOrganization(page, owner.organizationName);
    await openSection(page, 'Playground');
    const message = page.getByRole('textbox', { name: 'Message' });
    await expect(message).toBeVisible();
    // Folded settings keep the whole Playground on one screen.
    for (const section of ['API key', 'System prompt', 'Parameters']) {
      const toggle = page.getByRole('button', { name: section, exact: true });
      if ((await toggle.getAttribute('aria-expanded')) === 'true') await toggle.click();
    }
    await page.evaluate(() => window.scrollTo(0, 0));
    await page.waitForTimeout(800);
    const start = Date.now() - opened;

    await test.step('chat in the Playground', async () => {
      await message.click();
      await message.pressSequentially('Draft a two-line reply to a customer asking about a late order', { delay: 35 });
      await page.waitForTimeout(400);
      await page.getByRole('button', { name: 'Send', exact: true }).click();
      await expect(page.locator('.playground-reply').last()).toContainText('heard:', { timeout: 20_000 });
      await page.waitForTimeout(2500);
    });

    await test.step('get the same request as code', async () => {
      await page.getByRole('button', { name: 'Continue in code' }).click();
      await expect(page.getByRole('dialog', { name: `Call ${ALIAS} in code` })).toBeVisible();
      await page.waitForTimeout(3000);
    });
    const end = Date.now() - opened;

    await test.step('the usage dashboard', async () => {
      await page.keyboard.press('Escape');
      await openSection(page, 'Usage', 'Dashboard');
      await expect(page.getByText('Spend · USD')).toBeVisible();
      await page.waitForTimeout(1500);
      // Tall enough for the totals and the chart, not the request list.
      await page.setViewportSize({ width: size.width, height: 1290 });
      await page.waitForTimeout(500);
      await page.screenshot({ path: join(out!, 'usage.png') });
    });

    const video = page.video();
    await context.close();
    writeFileSync(join(out!, 'recording.json'), JSON.stringify({ video: await video?.path(), start, end }));
  });
});
