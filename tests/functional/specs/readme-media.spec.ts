import { mkdirSync, writeFileSync } from 'node:fs';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test } from '@playwright/test';
import { ALIAS, provisionAwsTenant } from '../support/aws-tenant.js';
import { seedOwner, signIn } from '../support/seed.js';
import { openSection, selectOrganization } from '../support/shell.js';

// The README's pictures, taken from the real console: a tenant set up
// through the admin UI as in connect-aws, with an organization budget and
// one for its app's service account, some traffic from that app, then a
// recorded tour of the budgets, the usage dashboard and one request's trace,
// and a still of the dashboard. Model answers come from the suite's
// stand-in Bedrock (fakes/aws.mjs), so no model is billed.
//
// Runs only when README_MEDIA names the directory for the raw captures;
// tests/functional/readme-media.sh runs it and turns them into the files
// under apps/docs/public/images/.

const out = process.env.README_MEDIA;
// The usage still keeps the console's 1366-pixel width; the tour is
// recorded at 1280x800, one frame pixel per CSS pixel.
const size = { width: 1366, height: 860 };
const tour = { width: 1280, height: 800 };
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

  test('a tour of the console, recorded', async ({ browser }) => {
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

    await test.step("a budget for the app's service account", async () => {
      const context = await browser.newContext({ baseURL, viewport: size });
      await signIn(context, owner, baseURL);
      const page = await context.newPage();
      await page.goto('/admin/overview');
      await selectOrganization(page, owner.organizationName);
      await openSection(page, 'Policies', 'Budgets');
      await page.getByRole('button', { name: 'Add budget' }).click();
      const dialog = page.getByRole('dialog', { name: 'Add budget' });
      await dialog.getByLabel('Applies to').selectOption('service-account');
      await dialog.getByLabel('Service account').selectOption({ label: 'support-bot' });
      await dialog.getByLabel('Limit').fill('0.05');
      await dialog.getByRole('button', { name: 'Save' }).click();
      await expect(page.getByRole('table', { name: 'Budgets' })).toContainText('support-bot');
      await context.close();
    });

    await test.step('the app calls the gateway', async () => {
      for (const content of [...PROMPTS, ...PROMPTS]) {
        const response = await fetch(`${baseURL}/api/inference/v1/chat/completions`, {
          method: 'POST',
          headers: {
            authorization: `Bearer ${secret}`,
            'idempotency-key': crypto.randomUUID(),
            'content-type': 'application/json',
          },
          // A small cap keeps each reservation inside the app's budget.
          body: JSON.stringify({ model: ALIAS, max_tokens: 256, messages: [{ role: 'user', content }] }),
        });
        expect(response.status).toBe(200);
      }
    });

    // The tour is recorded as Chromium's own frames (a CDP screencast), not
    // re-encoded video, so text stays sharp: each frame is a PNG named for
    // when it was painted, and readme-media.sh times the clip
    // by those names. Frames come only when the page changes.
    const context = await browser.newContext({ baseURL, viewport: tour });
    await signIn(context, owner, baseURL);
    const page = await context.newPage();
    await page.goto('/admin/overview');
    await selectOrganization(page, owner.organizationName);
    await openSection(page, 'Policies', 'Budgets');
    await expect(page.getByRole('table', { name: 'Budgets' })).toContainText('support-bot');
    await page.waitForTimeout(800);

    const frames = join(out!, 'frames');
    mkdirSync(frames, { recursive: true });
    const cdp = await context.newCDPSession(page);
    const written: Promise<void>[] = [];
    cdp.on('Page.screencastFrame', frame => {
      const at = Math.round((frame.metadata.timestamp ?? Date.now() / 1000) * 1000);
      written.push(writeFile(join(frames, `${at}.png`), Buffer.from(frame.data, 'base64')));
      void cdp.send('Page.screencastFrameAck', { sessionId: frame.sessionId }).catch(() => undefined);
    });
    await cdp.send('Page.startScreencast', {
      format: 'png',
      maxWidth: tour.width,
      maxHeight: tour.height,
    });
    // A repaint, so the screencast's first frame is the budgets page.
    await page.mouse.move(tour.width - 5, 60);
    const start = Date.now();

    await test.step('budgets: what each one allows and has used', async () => {
      await page.waitForTimeout(5000);
    });

    await test.step('the usage dashboard: totals, then spend by service account', async () => {
      await openSection(page, 'Usage', 'Dashboard');
      await expect(page.getByText('Spend · USD')).toBeVisible();
      await page.waitForTimeout(4500);
      await page.getByLabel('Show', { exact: true }).selectOption('cost');
      await page.getByLabel('Split by').selectOption('service_account');
      await page.waitForTimeout(1000);
      // The wheel scrolls what is under the pointer: the main pane, not the
      // sidebar.
      await page.mouse.move(800, 500);
      await page.mouse.wheel(0, 560);
      await page.waitForTimeout(1500);
      // Today's bar, with its tooltip: the spend by service account.
      const hit = page.locator('rect.chart-hit').last();
      await hit.scrollIntoViewIfNeeded();
      const today = await hit.boundingBox();
      expect(today, "today's bar in the spend chart").not.toBeNull();
      await page.mouse.move(today!.x + today!.width / 2, today!.y + today!.height * 0.6, { steps: 12 });
      await expect(page.locator('.chart-tooltip')).toContainText('support-bot');
      await page.waitForTimeout(4500);
    });

    await test.step('the traces: the list, one row, then the request', async () => {
      await openSection(page, 'Usage', 'Traces');
      await expect(page.getByRole('table', { name: 'Traces' })).toContainText('settled');
      await page.waitForTimeout(3500);
      await page.getByRole('button', { name: /^Expand/ }).first().click();
      await page.waitForTimeout(1000);
      await page.getByRole('link', { name: 'Open this request' }).first().click();
      await expect(page.getByRole('heading', { name: 'Request', exact: true })).toBeVisible();
      await page.waitForTimeout(6000);
      await page.mouse.move(800, 500);
      await page.mouse.wheel(0, 300);
      await page.waitForTimeout(3500);
    });
    const end = Date.now();
    await cdp.send('Page.stopScreencast');
    await Promise.all(written);
    // The clip's ends in milliseconds since the epoch, the clock the frame
    // names use too.
    writeFileSync(join(out!, 'recording.json'), JSON.stringify({ frames, start, end }));

    await test.step('a still of the usage dashboard', async () => {
      const still = await browser.newContext({ baseURL, viewport: size });
      await signIn(still, owner, baseURL);
      const page = await still.newPage();
      await page.goto('/admin/overview');
      await selectOrganization(page, owner.organizationName);
      await openSection(page, 'Usage', 'Dashboard');
      await expect(page.getByText('Spend · USD')).toBeVisible();
      await page.waitForTimeout(1500);
      // Tall enough for the totals and the chart, not the request list.
      await page.setViewportSize({ width: size.width, height: 1290 });
      await page.waitForTimeout(500);
      await page.screenshot({ path: join(out!, 'usage.png') });
      await still.close();
    });
    await context.close();
  });
});
