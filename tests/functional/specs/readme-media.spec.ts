import { mkdirSync, writeFileSync } from 'node:fs';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test } from '@playwright/test';
import { ALIAS, provisionAwsTenant } from '../support/aws-tenant.js';
import { seedOwner, signIn } from '../support/seed.js';
import { openSection, selectOrganization } from '../support/shell.js';

// The README's recording, taken from the real console: a tenant set up
// through the admin UI as in connect-aws, with an organization budget, one
// for its app's service account and tracing with content on, ten thousand
// requests from that app (a support assistant drafting replies to tickets),
// then a tour of the budgets, the usage dashboard and the traces, ending on
// one request's prompt and response. Model answers come from the suite's
// stand-in Bedrock (fakes/aws.mjs), which answers this app's tickets and
// counts their tokens from the text, so the spend is what such traffic
// costs at the prices set, and no model is billed.
//
// Runs only when README_MEDIA names the directory for the raw captures;
// tests/functional/readme-media.sh runs it and turns them into the files
// under apps/docs/public/images/.

const out = process.env.README_MEDIA;
// Setup runs at the console's usual 1366-pixel width; the tour is recorded
// at 1280x800, one frame pixel per CSS pixel.
const size = { width: 1366, height: 860 };
const tour = { width: 1280, height: 800 };

// The app's requests: its system prompt, whose opening fakes/aws.mjs
// recognizes (its SUPPORT_APP), then one ticket each.
const SUPPORT_APP = 'You are the support assistant for Acme Outfitters';
const SYSTEM = `${SUPPORT_APP}, an online outdoor-gear store. Draft a reply to the customer's ticket for a human agent to check and send.

Policies:
- Refunds: duplicate or wrong charges are refunded at once; refunds reach the card in 3 to 5 business days.
- Returns: free within 30 days with the prepaid label; items must be unused, except when they arrived damaged.
- Damaged items: send a replacement by express shipping at no cost and attach a return label.
- Address changes: possible until the order is packed; after that, the customer contacts the carrier.
- Cancellations: possible until the order ships; refund in full to the original payment method.
- Late parcels: if tracking shows no movement for 5 business days, send a replacement.

Style: greet the customer by first name, answer in at most four sentences, say what you did rather than what you will do, and sign off as "Acme Support". Never promise anything the policies don't allow; if the ticket needs a person, say it has been passed to the right team.`;
const NAMES = ['Dana', 'Sam', 'Priya', 'Luis', 'Mei', 'Tom', 'Aisha', 'Jonas', 'Elena', 'Kofi', 'Hana', 'Marco'];
const TICKETS = [
  ['Charged twice', 'Hi, I ordered the Ridgeline 2 tent last week and my card shows two identical charges of $289.00 for order A-{n}. Can you refund one of them?'],
  ['Change delivery address', "I just placed order A-{n} for trail runners but used my old address. Can you send it to 14 Harbor Lane, Portland, OR 97201 instead? It hasn't shipped yet."],
  ['Arrived damaged', 'My Summit 45L backpack (order A-{n}) arrived today with a torn hip-belt buckle and a cracked frame sheet. The box was crushed. What can you do?'],
  ['Where is my order?', "Order A-{n} was supposed to arrive on Monday and it still hasn't arrived. The tracking page hasn't updated in two days. I need it for a trip this weekend."],
  ['Cancel my order', "Please cancel order A-{n}, the insulated jacket. I found one locally and don't need it any more. Thanks."],
  ['Wrong size', 'The hiking boots from order A-{n} are a size too small. Can I exchange them for a 10.5? I have only tried them on indoors.'],
];
const REQUESTS = 10_000;

test.describe('README media', () => {
  test.skip(!out, 'README_MEDIA is not set');

  test('a tour of the console, recorded', async ({ browser }) => {
    test.setTimeout(600_000);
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

    await test.step("a budget for the app's service account, and tracing", async () => {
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
      await dialog.getByLabel('Limit').fill('10.00');
      await dialog.getByRole('button', { name: 'Save' }).click();
      await expect(page.getByRole('table', { name: 'Budgets' })).toContainText('support-bot');
      // Trace every request, keeping its prompt and response.
      await openSection(page, 'Policies', 'Tracing');
      await page.getByLabel('Trace', { exact: true }).selectOption('organization');
      await page.getByRole('checkbox', { name: 'Keep prompt and response content' }).check({ force: true });
      await page.getByRole('button', { name: 'Save policy' }).click();
      await expect(page.getByText('Tracing policy saved.')).toBeVisible();
      await context.close();
    });

    await test.step('the app answers ten thousand tickets', async () => {
      const call = async (k: number) => {
        const [subject, body] = TICKETS[k % TICKETS.length];
        const ticket = `Ticket #${7000 + k} from ${NAMES[k % NAMES.length]}\nSubject: ${subject}\n\n${body.replace('{n}', String(1000 + k))}`;
        const response = await fetch(`${baseURL}/api/inference/v1/chat/completions`, {
          method: 'POST',
          headers: {
            authorization: `Bearer ${secret}`,
            'idempotency-key': crypto.randomUUID(),
            'content-type': 'application/json',
          },
          body: JSON.stringify({
            model: ALIAS,
            max_tokens: 400,
            messages: [{ role: 'system', content: SYSTEM }, { role: 'user', content: ticket }],
          }),
        });
        expect(response.status, await response.text()).toBe(200);
      };
      // Sixteen at a time, as a busy app's workers would send them.
      let next = 0;
      await Promise.all(Array.from({ length: 16 }, async () => {
        while (next < REQUESTS) await call(next++);
      }));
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
      // Its prompt and response, read back from the trace store.
      const content = page.getByRole('region', { name: 'Content' });
      await expect(content.getByRole('region', { name: 'Response' })).toContainText('Acme Support');
      await page.waitForTimeout(5000);
      await page.mouse.move(800, 500);
      await page.mouse.wheel(0, 420);
      await page.waitForTimeout(4500);
      await page.mouse.wheel(0, 420);
      await page.waitForTimeout(5000);
    });
    const end = Date.now();
    await cdp.send('Page.stopScreencast');
    await Promise.all(written);
    // The clip's ends in milliseconds since the epoch, the clock the frame
    // names use too.
    writeFileSync(join(out!, 'recording.json'), JSON.stringify({ frames, start, end }));

    await context.close();
  });
});
