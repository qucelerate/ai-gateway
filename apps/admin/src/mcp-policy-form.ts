import type { McpCallLimit, McpPolicy, McpPolicyInput } from './api';
import { parseMoney, toMajor } from './money';

// The MCP server policy dialog's form (D-044): who may use the server, which
// tools, each service account's call limits, and the price of a call.

/** One tool's own limits and price, as typed. */
export type McpToolRow = { tool: string; callsPerMinute: string; maxConcurrent: string; price: string };

export type McpPolicyForm = {
  /** Only the service accounts and teams chosen; open to every `mcp` key otherwise. */
  restricted: boolean;
  serviceAccountIds: string[];
  teamIds: string[];
  /** Every approved tool, or only `tools`. */
  allTools: boolean;
  tools: string[];
  defaultCallsPerMinute: string;
  defaultMaxConcurrent: string;
  /** Calls cost what `rows` price them; free otherwise. */
  priced: boolean;
  currency: string;
  rows: McpToolRow[];
};

export const MAX_LIMIT = 1_000_000;
export const MAX_PRICE = 1_000_000_000_000;
export const MAX_IDS = 200;

const text = (value: number | undefined) => (value === undefined ? '' : String(value));

/** `map[key]` when it is the map's own: a tool may be named `__proto__`. */
function own<T>(map: Record<string, T> | undefined | null, key: string): T | undefined {
  return map && Object.prototype.hasOwnProperty.call(map, key) ? map[key] : undefined;
}

/** The form for `policy` (null: none yet), with a row for each of
 * `toolNames` (the approved tools) and for any tool the policy names. */
export function policyForm(policy: McpPolicy | null, toolNames: string[]): McpPolicyForm {
  const limits = policy?.limits ?? {};
  const prices = policy?.prices ?? null;
  const access = policy?.access ?? null;
  const names = [...toolNames];
  for (const name of [...Object.keys(limits.tools ?? {}), ...Object.keys(prices?.tools ?? {}), ...(access?.tools ?? [])]) {
    if (!names.includes(name)) names.push(name);
  }
  const currency = prices?.currency ?? 'USD';
  return {
    restricted: access !== null,
    serviceAccountIds: access?.service_account_ids ?? [],
    teamIds: access?.team_ids ?? [],
    allTools: access?.tools == null,
    tools: access?.tools ?? [],
    defaultCallsPerMinute: text(limits.default?.calls_per_minute),
    defaultMaxConcurrent: text(limits.default?.max_concurrent),
    priced: prices !== null,
    currency,
    rows: names.map(tool => {
      const limit = own(limits.tools, tool);
      const price = own(prices?.tools, tool);
      return {
        tool,
        callsPerMinute: text(limit?.calls_per_minute),
        maxConcurrent: text(limit?.max_concurrent),
        price: price === undefined ? '' : toMajor(price, currency),
      };
    }),
  };
}

/** A typed limit: absent when blank, else a whole number from 1 to 1,000,000. */
function limitOf(value: string, what: string): number | undefined | string {
  const trimmed = value.trim();
  if (!trimmed) return undefined;
  if (!/^\d+$/.test(trimmed) || Number(trimmed) < 1 || Number(trimmed) > MAX_LIMIT) {
    return `${what} must be a whole number from 1 to ${MAX_LIMIT.toLocaleString()}.`;
  }
  return Number(trimmed);
}

/** The limits typed in a pair of fields, or why they are not valid. */
function callLimit(callsPerMinute: string, maxConcurrent: string, label: string): McpCallLimit | undefined | string {
  const perMinute = limitOf(callsPerMinute, `${label}: calls per minute`);
  if (typeof perMinute === 'string') return perMinute;
  const concurrent = limitOf(maxConcurrent, `${label}: calls at once`);
  if (typeof concurrent === 'string') return concurrent;
  if (perMinute === undefined && concurrent === undefined) return undefined;
  return {
    ...(perMinute === undefined ? {} : { calls_per_minute: perMinute }),
    ...(concurrent === undefined ? {} : { max_concurrent: concurrent }),
  };
}

/** The `PUT .../policy` body for `form`, or why it cannot be saved. */
export function policyInput(form: McpPolicyForm): { input: McpPolicyInput } | { error: string } {
  if (form.restricted) {
    if (form.serviceAccountIds.length > MAX_IDS || form.teamIds.length > MAX_IDS) return { error: `Choose at most ${MAX_IDS} service accounts and ${MAX_IDS} teams.` };
    if (!form.allTools && form.tools.length === 0) return { error: 'Choose at least one tool, or allow every approved tool.' };
  }
  const fallback = callLimit(form.defaultCallsPerMinute, form.defaultMaxConcurrent, 'Every tool');
  if (typeof fallback === 'string') return { error: fallback };
  // Built from entries, so every tool name (`__proto__` too) is an own key.
  const limitEntries: [string, McpCallLimit][] = [];
  for (const row of form.rows) {
    const limit = callLimit(row.callsPerMinute, row.maxConcurrent, row.tool);
    if (typeof limit === 'string') return { error: limit };
    if (limit) limitEntries.push([row.tool, limit]);
  }
  const toolLimits: Record<string, McpCallLimit> = Object.fromEntries(limitEntries);
  const currency = form.currency.trim().toUpperCase();
  const priceEntries: [string, number][] = [];
  if (form.priced) {
    if (!/^[A-Z]{3}$/.test(currency)) return { error: 'Enter the currency as a three-letter code, such as USD.' };
    for (const row of form.rows) {
      if (!row.price.trim()) continue;
      const amount = parseMoney(row.price, currency);
      if (amount === null || amount > MAX_PRICE) return { error: `${row.tool}: enter the price of one call as an amount in ${currency}, such as 0.01.` };
      priceEntries.push([row.tool, amount]);
    }
  }
  const toolPrices: Record<string, number> = Object.fromEntries(priceEntries);
  return {
    input: {
      access: form.restricted
        ? { service_account_ids: form.serviceAccountIds, team_ids: form.teamIds, tools: form.allTools ? null : form.tools }
        : null,
      limits: {
        ...(fallback ? { default: fallback } : {}),
        ...(limitEntries.length ? { tools: toolLimits } : {}),
      },
      prices: form.priced ? { currency, tools: toolPrices } : null,
    },
  };
}
